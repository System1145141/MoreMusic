//! Windows WASAPI exclusive-mode backend.
//!
//! Every COM/WASAPI call in the crate lives in this module. All COM objects are created,
//! used and dropped on the dedicated render thread; the safe `open_inner` only hands the
//! thread's metadata and an event-backed control handle back to the caller.

use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, HANDLE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, DEVICE_STATE_ACTIVE,
    IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceCollection, IMMDeviceEnumerator,
    MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};
use windows::core::HRESULT;

use crate::{
    EXCLUSIVE_CHANNELS, ExclusiveError, ExclusiveErrorKind, ExclusiveRequest, PcmFormat,
    StreamInfo, buffer_duration_hns, classify_hresult, encode_f32_to_pcm, format_candidates,
    select_device_index,
};

/// How long the caller waits for the render thread to finish opening the device.
const OPEN_READY_TIMEOUT: Duration = Duration::from_secs(5);
/// How long `pause`/`resume` wait for the render thread's acknowledgement.
const CONTROL_ACK_TIMEOUT: Duration = Duration::from_secs(2);
/// Maximum wait slice so the stop flag is observed even when no event arrives.
const WAIT_SLICE_MS: u32 = 200;
/// Upper bound for the preallocated stereo f32 scratch block.
const MAX_SCRATCH_FRAMES: usize = 4_096;

type ErrorCallback = Arc<dyn Fn(String) + Send + Sync>;

/// Kernel event handle wrapper that may be shared with the render thread.
///
/// A Win32 event handle is safe to signal from any thread; the wrapper only exists because
/// `HANDLE` wraps a raw pointer and does not implement `Send`/`Sync` itself.
#[derive(Clone, Copy)]
struct EventHandle(HANDLE);

// SAFETY: `HANDLE` is an opaque kernel object handle; `SetEvent` is thread-safe and the handle
// is closed only after the render thread has been joined.
unsafe impl Send for EventHandle {}
// SAFETY: see above.
unsafe impl Sync for EventHandle {}

impl EventHandle {
    fn new() -> windows::core::Result<Self> {
        let handle = unsafe { CreateEventW(None, false, false, None) }?;
        Ok(Self(handle))
    }

    fn signal(&self) {
        let _ = unsafe { SetEvent(self.0) };
    }

    fn close(self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// COM MTA guard: calls `CoUninitialize` only when initialization succeeded.
struct ComGuard;

impl ComGuard {
    fn init() -> windows::core::Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        Ok(Self)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

enum Command {
    SetRunning(bool),
}

/// Control-side handle to the exclusive render thread.
pub(crate) struct StreamInner {
    cmd_tx: Mutex<Sender<Command>>,
    ack_rx: Mutex<Receiver<Result<bool, String>>>,
    cmd_event: EventHandle,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl StreamInner {
    fn request(&self, running: bool) -> bool {
        let sent = match self.cmd_tx.lock() {
            Ok(tx) => tx.send(Command::SetRunning(running)).is_ok(),
            Err(poisoned) => poisoned
                .into_inner()
                .send(Command::SetRunning(running))
                .is_ok(),
        };
        if !sent {
            return false;
        }
        self.cmd_event.signal();
        let reply = match self.ack_rx.lock() {
            Ok(rx) => rx.recv_timeout(CONTROL_ACK_TIMEOUT),
            Err(poisoned) => poisoned.into_inner().recv_timeout(CONTROL_ACK_TIMEOUT),
        };
        matches!(reply, Ok(Ok(true)))
    }

    pub(crate) fn pause(&self) -> bool {
        self.request(false)
    }

    pub(crate) fn resume(&self) -> bool {
        self.request(true)
    }

    pub(crate) fn is_exclusive(&self) -> bool {
        true
    }
}

impl Drop for StreamInner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.cmd_event.signal();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        self.cmd_event.close();
    }
}

/// Open the exclusive stream: spawn the render thread and wait for its negotiation result.
pub(crate) fn open_inner<F, E>(
    req: ExclusiveRequest,
    fill: F,
    on_error: E,
) -> Result<(StreamInfo, StreamInner), ExclusiveError>
where
    F: FnMut(&mut [f32]) + Send + 'static,
    E: Fn(String) + Send + Sync + 'static,
{
    let cmd_event = EventHandle::new().map_err(|err| {
        ExclusiveError::other(format!("创建独占音频控制事件失败：{}", raw_error(&err)))
    })?;
    let (cmd_tx, cmd_rx) = mpsc::channel::<Command>();
    let (ack_tx, ack_rx) = mpsc::channel::<Result<bool, String>>();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<StreamInfo, ExclusiveError>>();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let on_error: ErrorCallback = Arc::new(on_error);
    let thread = match thread::Builder::new()
        .name("moremusic-wasapi-exclusive".to_string())
        .spawn(move || {
            render_thread_main(
                cmd_rx,
                ack_tx,
                cmd_event,
                thread_stop,
                ready_tx,
                req,
                fill,
                on_error,
            );
        }) {
        Ok(handle) => handle,
        Err(err) => {
            cmd_event.close();
            return Err(ExclusiveError::other(format!(
                "创建独占音频渲染线程失败：{err}"
            )));
        }
    };
    let ready = match ready_rx.recv_timeout(OPEN_READY_TIMEOUT) {
        Ok(ready) => ready,
        Err(RecvTimeoutError::Timeout) => Err(ExclusiveError::other("打开独占音频流超时")),
        Err(RecvTimeoutError::Disconnected) => {
            Err(ExclusiveError::other("独占音频渲染线程意外退出"))
        }
    };
    drop(ready_rx);
    match ready {
        Ok(info) => Ok((
            info,
            StreamInner {
                cmd_tx: Mutex::new(cmd_tx),
                ack_rx: Mutex::new(ack_rx),
                cmd_event,
                stop,
                thread: Some(thread),
            },
        )),
        Err(err) => {
            stop.store(true, Ordering::SeqCst);
            cmd_event.signal();
            let _ = thread.join();
            cmd_event.close();
            Err(err)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_thread_main<F>(
    cmd_rx: Receiver<Command>,
    ack_tx: Sender<Result<bool, String>>,
    cmd_event: EventHandle,
    stop: Arc<AtomicBool>,
    ready_tx: Sender<Result<StreamInfo, ExclusiveError>>,
    req: ExclusiveRequest,
    fill: F,
    on_error: ErrorCallback,
) where
    F: FnMut(&mut [f32]) + Send + 'static,
{
    let _com = match ComGuard::init() {
        Ok(guard) => guard,
        Err(err) => {
            let _ = ready_tx.send(Err(ExclusiveError::other(format!(
                "COM 初始化失败：{}",
                raw_error(&err)
            ))));
            return;
        }
    };
    let audio_event = match EventHandle::new() {
        Ok(handle) => handle,
        Err(err) => {
            let _ = ready_tx.send(Err(ExclusiveError::other(format!(
                "创建独占音频渲染事件失败：{}",
                raw_error(&err)
            ))));
            return;
        }
    };
    let opened = match open_device(&req, audio_event.0) {
        Ok(opened) => opened,
        Err(err) => {
            audio_event.close();
            let _ = ready_tx.send(Err(err));
            return;
        }
    };
    let Opened {
        client,
        render_client,
        format,
        buffer_frames,
        device_name,
    } = opened;
    let info = StreamInfo {
        device_name,
        sample_rate: format.sample_rate,
        channels: EXCLUSIVE_CHANNELS,
        bits_per_sample: format.bits_per_sample,
        buffer_frames,
    };
    if ready_tx.send(Ok(info)).is_err() {
        cleanup_client(&client);
        drop(render_client);
        drop(client);
        audio_event.close();
        return;
    }
    let mut fill = fill;
    run_render_loop(
        &client,
        &render_client,
        audio_event,
        cmd_event,
        &cmd_rx,
        &ack_tx,
        &stop,
        &mut fill,
        format,
        buffer_frames,
        on_error.as_ref(),
    );
    cleanup_client(&client);
    drop(render_client);
    drop(client);
    audio_event.close();
}

struct Opened {
    client: IAudioClient,
    render_client: IAudioRenderClient,
    format: PcmFormat,
    buffer_frames: u32,
    device_name: String,
}

fn open_device(req: &ExclusiveRequest, audio_event: HANDLE) -> Result<Opened, ExclusiveError> {
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(|err| {
            ExclusiveError::other(format!("创建 WASAPI 设备枚举器失败：{}", raw_error(&err)))
        })?;
    let (device, device_name) = select_device(&enumerator, req.device_name.as_deref())?;
    let mix_rate = device_mix_rate(&device);
    let candidates = format_candidates(req.sample_rate, mix_rate);
    let duration = buffer_duration_hns(req.buffer_ms);
    let mut last_error: Option<ExclusiveError> = None;

    for candidate in &candidates {
        let client: IAudioClient = match unsafe { device.Activate(CLSCTX_ALL, None) } {
            Ok(client) => client,
            Err(err) => {
                let kind = classify_hresult(err.code().0 as u32);
                return Err(ExclusiveError::new(
                    kind,
                    format!("激活音频输出设备“{device_name}”失败：{}", raw_error(&err)),
                ));
            }
        };
        let wfx = waveformatex(candidate);
        let supported =
            unsafe { client.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, &wfx, None) };
        if supported.0 != 0 {
            let kind = classify_hresult(supported.0 as u32);
            let detail = if supported.0 == 1 {
                format!(
                    "{} Hz/{} bit：设备仅支持共享模式下的该格式",
                    candidate.sample_rate, candidate.bits_per_sample
                )
            } else {
                format!(
                    "{} Hz/{} bit：{}",
                    candidate.sample_rate,
                    candidate.bits_per_sample,
                    raw_hresult(supported)
                )
            };
            match kind {
                ExclusiveErrorKind::Busy => {
                    return Err(ExclusiveError::new(
                        ExclusiveErrorKind::Busy,
                        format!("音频输出设备“{device_name}”被其他程序独占占用（{detail}）"),
                    ));
                }
                ExclusiveErrorKind::DeviceNotFound => {
                    return Err(ExclusiveError::new(
                        ExclusiveErrorKind::DeviceNotFound,
                        format!("音频输出设备“{device_name}”不可用（{detail}）"),
                    ));
                }
                _ => {
                    last_error = Some(ExclusiveError::new(
                        ExclusiveErrorKind::UnsupportedFormat,
                        format!("设备不支持独占格式：{detail}"),
                    ));
                }
            }
            continue;
        }
        match unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_EXCLUSIVE,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                duration,
                0,
                &wfx,
                None,
            )
        } {
            Ok(()) => {
                let buffer_frames = match unsafe { client.GetBufferSize() } {
                    Ok(frames) if frames > 0 => frames,
                    Ok(_) => return Err(ExclusiveError::other("独占音频缓冲大小为 0")),
                    Err(err) => {
                        return Err(ExclusiveError::other(format!(
                            "查询独占音频缓冲大小失败：{}",
                            raw_error(&err)
                        )));
                    }
                };
                let render_client: IAudioRenderClient = match unsafe { client.GetService() } {
                    Ok(service) => service,
                    Err(err) => {
                        return Err(ExclusiveError::other(format!(
                            "获取独占音频渲染接口失败：{}",
                            raw_error(&err)
                        )));
                    }
                };
                if let Err(err) = unsafe { client.SetEventHandle(audio_event) } {
                    let kind = classify_hresult(err.code().0 as u32);
                    return Err(ExclusiveError::new(
                        kind,
                        format!(
                            "设置独占音频事件失败（{} Hz/{} bit）：{}",
                            candidate.sample_rate,
                            candidate.bits_per_sample,
                            raw_error(&err)
                        ),
                    ));
                }
                return Ok(Opened {
                    client,
                    render_client,
                    format: *candidate,
                    buffer_frames,
                    device_name,
                });
            }
            Err(err) => {
                let kind = classify_hresult(err.code().0 as u32);
                let detail = format!(
                    "{} Hz/{} bit：{}",
                    candidate.sample_rate,
                    candidate.bits_per_sample,
                    raw_error(&err)
                );
                match kind {
                    ExclusiveErrorKind::Busy => {
                        return Err(ExclusiveError::new(
                            kind,
                            format!("音频输出设备“{device_name}”被其他程序独占占用（{detail}）"),
                        ));
                    }
                    ExclusiveErrorKind::DeviceNotFound => {
                        return Err(ExclusiveError::new(
                            kind,
                            format!("音频输出设备“{device_name}”不可用（{detail}）"),
                        ));
                    }
                    ExclusiveErrorKind::UnsupportedFormat => {
                        last_error = Some(ExclusiveError::new(
                            kind,
                            format!("设备不支持独占格式：{detail}"),
                        ));
                    }
                    _ => {
                        last_error = Some(ExclusiveError::new(
                            ExclusiveErrorKind::Other,
                            format!("初始化独占音频流失败：{detail}"),
                        ));
                    }
                }
            }
        }
    }

    Err(last_error.unwrap_or_else(|| {
        ExclusiveError::new(
            ExclusiveErrorKind::UnsupportedFormat,
            format!(
                "设备不支持 2 声道 PCM 16/24/32-bit 独占格式（已尝试 {} 种组合）",
                candidates.len()
            ),
        )
    }))
}

fn select_device(
    enumerator: &IMMDeviceEnumerator,
    requested: Option<&str>,
) -> Result<(IMMDevice, String), ExclusiveError> {
    let requested = requested.map(str::trim).filter(|name| !name.is_empty());
    match requested {
        None => {
            let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.map_err(
                |err| {
                    let raw = err.code().0 as u32;
                    let kind = match classify_hresult(raw) {
                        ExclusiveErrorKind::DeviceNotFound => ExclusiveErrorKind::DeviceNotFound,
                        _ => ExclusiveErrorKind::Other,
                    };
                    let message = if kind == ExclusiveErrorKind::DeviceNotFound {
                        "系统中没有可用的音频输出设备".to_string()
                    } else {
                        format!("获取系统默认音频输出设备失败：{}", raw_error(&err))
                    };
                    ExclusiveError::new(kind, message)
                },
            )?;
            let name = friendly_name(&device);
            Ok((device, name))
        }
        Some(needle) => {
            let collection: IMMDeviceCollection =
                unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }.map_err(
                    |err| {
                        ExclusiveError::other(format!("枚举音频输出设备失败：{}", raw_error(&err)))
                    },
                )?;
            let count = unsafe { collection.GetCount() }.map_err(|err| {
                ExclusiveError::other(format!("读取音频输出设备数量失败：{}", raw_error(&err)))
            })?;
            let mut entries: Vec<(String, IMMDevice)> = Vec::with_capacity(count as usize);
            for index in 0..count {
                let Ok(device) = (unsafe { collection.Item(index) }) else {
                    continue;
                };
                let name = friendly_name(&device);
                entries.push((name, device));
            }
            let names: Vec<String> = entries.iter().map(|(name, _)| name.clone()).collect();
            let Some(index) = select_device_index(&names, needle) else {
                return Err(ExclusiveError::new(
                    ExclusiveErrorKind::DeviceNotFound,
                    format!("找不到音频输出设备“{needle}”"),
                ));
            };
            let (name, device) = entries.swap_remove(index);
            Ok((device, name))
        }
    }
}

fn friendly_name(device: &IMMDevice) -> String {
    let value = unsafe { device.OpenPropertyStore(STGM_READ) }
        .and_then(|store| unsafe { store.GetValue(&PKEY_Device_FriendlyName) });
    let name = value.map(|value| value.to_string()).unwrap_or_default();
    let trimmed = name.trim();
    if trimmed.is_empty() {
        "音频输出设备".to_string()
    } else {
        trimmed.to_string()
    }
}

fn device_mix_rate(device: &IMMDevice) -> u32 {
    let Ok(client) = (unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None) }) else {
        return 0;
    };
    let Ok(format_ptr) = (unsafe { client.GetMixFormat() }) else {
        return 0;
    };
    if format_ptr.is_null() {
        return 0;
    }
    let rate = unsafe { (*format_ptr).nSamplesPerSec };
    unsafe { CoTaskMemFree(Some(format_ptr.cast::<core::ffi::c_void>().cast_const())) };
    rate
}

fn waveformatex(format: &PcmFormat) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: EXCLUSIVE_CHANNELS,
        nSamplesPerSec: format.sample_rate,
        nAvgBytesPerSec: format.avg_bytes_per_sec(),
        nBlockAlign: format.block_align(),
        wBitsPerSample: format.bits_per_sample,
        cbSize: 0,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_render_loop(
    client: &IAudioClient,
    render: &IAudioRenderClient,
    audio_event: EventHandle,
    cmd_event: EventHandle,
    cmd_rx: &Receiver<Command>,
    ack_tx: &Sender<Result<bool, String>>,
    stop: &AtomicBool,
    fill: &mut dyn FnMut(&mut [f32]),
    format: PcmFormat,
    buffer_frames: u32,
    on_error: &dyn Fn(String),
) {
    let scratch_frames = (buffer_frames as usize).clamp(1, MAX_SCRATCH_FRAMES);
    let mut scratch = vec![0.0_f32; scratch_frames * 2];
    let handles = [audio_event.0, cmd_event.0];
    let mut running = false;
    let mut fatal: Option<String> = None;
    let mut exit = false;

    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        loop {
            match cmd_rx.try_recv() {
                Ok(Command::SetRunning(desired)) => {
                    let outcome = if desired {
                        start_stream(
                            client,
                            render,
                            fill,
                            &mut scratch,
                            format,
                            buffer_frames,
                            &mut running,
                        )
                    } else {
                        stop_stream(client, &mut running)
                    };
                    match outcome {
                        Ok(()) => {
                            let _ = ack_tx.send(Ok(true));
                        }
                        Err(message) => {
                            let _ = ack_tx.send(Err(message.clone()));
                            fatal = Some(message);
                            break;
                        }
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    exit = true;
                    break;
                }
            }
        }
        if exit || fatal.is_some() || stop.load(Ordering::SeqCst) {
            break;
        }

        let wait = unsafe { WaitForMultipleObjects(&handles, false, WAIT_SLICE_MS) };
        match wait {
            w if w == WAIT_OBJECT_0 => {
                if running
                    && let Err(message) =
                        fill_available(client, render, fill, &mut scratch, format, buffer_frames)
                {
                    fatal = Some(message);
                    break;
                }
            }
            w if w.0 == WAIT_OBJECT_0.0 + 1 => {
                // Control event: loop to drain commands.
            }
            w if w == WAIT_TIMEOUT => {
                // Periodic wakeup so the stop flag is observed even if no event arrives.
            }
            w if w == WAIT_FAILED => {
                let code = unsafe { GetLastError() }.0;
                fatal = Some(format!("独占音频流等待事件失败（Win32 错误 {code}）"));
                break;
            }
            other => {
                fatal = Some(format!("独占音频流等待事件返回未知结果（{}）", other.0));
                break;
            }
        }
    }
    if let Some(message) = fatal {
        on_error(message);
    }
}

fn start_stream(
    client: &IAudioClient,
    render: &IAudioRenderClient,
    fill: &mut dyn FnMut(&mut [f32]),
    scratch: &mut [f32],
    format: PcmFormat,
    buffer_frames: u32,
    running: &mut bool,
) -> Result<(), String> {
    if *running {
        return Ok(());
    }
    // Prime the endpoint buffer before Start so playback does not open with silence.
    fill_available(client, render, fill, scratch, format, buffer_frames)?;
    unsafe { client.Start() }.map_err(|err| stream_error("启动独占音频流失败", &err))?;
    *running = true;
    Ok(())
}

fn stop_stream(client: &IAudioClient, running: &mut bool) -> Result<(), String> {
    if !*running {
        return Ok(());
    }
    unsafe { client.Stop() }.map_err(|err| stream_error("暂停独占音频流失败", &err))?;
    *running = false;
    Ok(())
}

fn fill_available(
    client: &IAudioClient,
    render: &IAudioRenderClient,
    fill: &mut dyn FnMut(&mut [f32]),
    scratch: &mut [f32],
    format: PcmFormat,
    buffer_frames: u32,
) -> Result<(), String> {
    let padding = unsafe { client.GetCurrentPadding() }
        .map_err(|err| stream_error("查询独占缓冲占用失败", &err))?;
    let available = buffer_frames.saturating_sub(padding);
    if available == 0 {
        return Ok(());
    }
    let ptr = unsafe { render.GetBuffer(available) }
        .map_err(|err| stream_error("获取独占渲染缓冲失败", &err))?;
    let frame_bytes = usize::from(format.block_align());
    let byte_len = (available as usize).saturating_mul(frame_bytes);
    // SAFETY: GetBuffer returned a contiguous buffer for `available` frames; we write at most
    // `available * frame_bytes` bytes into it and release it exactly once below.
    let dst = unsafe { std::slice::from_raw_parts_mut(ptr, byte_len) };
    let mut written_frames = 0usize;
    let mut callback_failed = false;
    while written_frames < available as usize {
        let remaining = available as usize - written_frames;
        let block_frames = remaining.min(scratch.len() / 2).max(1);
        let block = &mut scratch[..block_frames * 2];
        block.fill(0.0);
        if std::panic::catch_unwind(AssertUnwindSafe(|| fill(&mut *block))).is_err() {
            block.fill(0.0);
            callback_failed = true;
        }
        let offset = written_frames * frame_bytes;
        let block_bytes = block_frames * frame_bytes;
        let dst_block = &mut dst[offset..offset + block_bytes];
        let samples = encode_f32_to_pcm(block, format.bits_per_sample, dst_block);
        let bytes_written = samples * usize::from(format.bits_per_sample) / 8;
        if bytes_written < block_bytes {
            dst_block[bytes_written..].fill(0);
        }
        written_frames += block_frames;
        if callback_failed {
            dst[written_frames * frame_bytes..].fill(0);
            break;
        }
    }
    let released = unsafe { render.ReleaseBuffer(available, 0) };
    if callback_failed {
        return Err("独占音频填充回调发生异常".to_string());
    }
    released.map_err(|err| stream_error("提交独占渲染缓冲失败", &err))
}

fn cleanup_client(client: &IAudioClient) {
    unsafe {
        let _ = client.Stop();
        let _ = client.Reset();
    }
}

fn stream_error(context: &str, err: &windows::core::Error) -> String {
    let hint = match classify_hresult(err.code().0 as u32) {
        ExclusiveErrorKind::Busy => "（设备被其他程序独占占用）",
        ExclusiveErrorKind::DeviceNotFound => "（设备可能已被移除）",
        ExclusiveErrorKind::UnsupportedFormat => "（设备不支持当前格式）",
        _ => "",
    };
    format!("{context}{hint}：{}", raw_error(err))
}

fn raw_error(err: &windows::core::Error) -> String {
    format!("{} (0x{:08X})", err.message(), err.code().0 as u32)
}

fn raw_hresult(hr: HRESULT) -> String {
    format!("{} (0x{:08X})", hr.message(), hr.0 as u32)
}
