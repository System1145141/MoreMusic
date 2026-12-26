//! Linux ALSA `hw` exclusive-mode backend (M6-09).
//!
//! Opens raw `hw:...` PCM devices (never `plughw:`/`default`/`sysdefault`, which apply software
//! mixing/conversion) with stereo PCM 32-bit, packed 24-bit (`S24_3LE`) or 16-bit formats. The
//! `PCM` handle and its `IO` object are created, used and dropped exclusively on the dedicated
//! `moremusic-alsa-exclusive` thread.
//!
//! The stream starts stopped. `resume` prepares and primes a period before starting playback;
//! `pause` drops/pauses buffered frames so resuming never bursts stale audio.

use std::collections::BTreeSet;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use alsa::Direction;
use alsa::device_name::HintIter;
use alsa::pcm::{Access, Format, HwParams, PCM, State};

use crate::{
    EXCLUSIVE_CHANNELS, ExclusiveError, ExclusiveErrorKind, ExclusiveRequest, HardwarePcmDevice,
    PcmFormat, StreamInfo, buffer_ms_clamped, encode_f32_to_pcm, format_candidates,
    select_device_index,
};

const OPEN_READY_TIMEOUT: Duration = Duration::from_secs(5);
const CONTROL_ACK_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_SCRATCH_FRAMES: usize = 16_384;

// Linux errno constants (positive values returned by `alsa::Error::errno()`).
const ERR_ENOENT: i32 = 2;
const ERR_EBUSY: i32 = 16;
const ERR_ENODEV: i32 = 19;
const ERR_EINVAL: i32 = 22;
const ERR_EINTR: i32 = 4;
const ERR_EPIPE: i32 = 32;
const ERR_ESTRPIPE: i32 = 86;

/// Returns `true` only for physical `hw:` PCM identifiers (not `plughw:`, `default`, etc.).
pub fn is_hardware_pcm_name(name: &str) -> bool {
    name.starts_with("hw:") && name.len() > 3
}

/// Extract an embedded `hw:...` token from a friendly label such as `"内置 [ALSA hw:1,0]"`.
/// Rejects occurrences that are part of another plugin name such as `plughw:...`.
pub fn extract_hw_token(text: &str) -> Option<String> {
    let mut search_from = 0;
    while let Some(rel) = text[search_from..].find("hw:") {
        let start = search_from + rel;
        search_from = start + 3;
        let prefix_ok = text[..start]
            .chars()
            .next_back()
            .map(|c| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(true);
        if !prefix_ok {
            continue;
        }
        let rest = &text[start..];
        let mut end = 3;
        for (offset, ch) in rest[3..].char_indices() {
            if ch.is_ascii_alphanumeric() || matches!(ch, ',' | '=' | '-' | '_' | '.') {
                end = 3 + offset + ch.len_utf8();
            } else {
                break;
            }
        }
        let token = &rest[..end];
        if is_hardware_pcm_name(token) {
            return Some(token.to_string());
        }
    }
    None
}

fn classify_alsa_errno(errno: i32) -> ExclusiveErrorKind {
    match errno {
        ERR_EBUSY => ExclusiveErrorKind::Busy,
        ERR_ENODEV | ERR_ENOENT => ExclusiveErrorKind::DeviceNotFound,
        ERR_EINVAL => ExclusiveErrorKind::UnsupportedFormat,
        _ => ExclusiveErrorKind::Other,
    }
}

fn map_alsa_error(context: &str, err: &alsa::Error) -> ExclusiveError {
    let kind = classify_alsa_errno(err.errno());
    let message = match kind {
        ExclusiveErrorKind::Busy => {
            format!(
                "{context}：音频输出设备被占用（PulseAudio/PipeWire 或其他程序正在使用，独占模式需要独占访问）"
            )
        }
        ExclusiveErrorKind::DeviceNotFound => {
            format!("{context}：找不到音频输出设备或设备已被移除（{err}）")
        }
        ExclusiveErrorKind::UnsupportedFormat => {
            format!("{context}：设备不支持所请求的独占格式（{err}）")
        }
        _ => format!("{context}：{err}"),
    };
    ExclusiveError::new(kind, message)
}

fn clean_description(desc: Option<String>, pcm_id: &str) -> String {
    if let Some(text) = desc
        && let Some(line) = text.lines().map(str::trim).find(|l| !l.is_empty())
    {
        return line.to_string();
    }
    pcm_id.to_string()
}

fn collect_hardware_pcms() -> Vec<HardwarePcmDevice> {
    let Ok(iter) = HintIter::new_str(None, "pcm") else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for hint in iter {
        let Some(name) = hint.name else { continue };
        if !is_hardware_pcm_name(&name) || hint.direction == Some(Direction::Capture) {
            continue;
        }
        if !seen.insert(name.clone()) {
            continue;
        }
        let desc = clean_description(hint.desc, &name);
        out.push(HardwarePcmDevice {
            pcm_id: name,
            description: desc,
        });
    }
    out
}

/// Enumerate physical ALSA `hw` output devices (used by `mm-audio` device lists).
pub(crate) fn list_hardware_pcms() -> Vec<HardwarePcmDevice> {
    collect_hardware_pcms()
}

fn resolve_target(requested: Option<&str>) -> Result<(String, String), ExclusiveError> {
    if let Some(text) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(token) = extract_hw_token(text) {
            let label = format!("{token}（ALSA 独占）");
            return Ok((token, label));
        }
        let devices = collect_hardware_pcms();
        let descs: Vec<String> = devices.iter().map(|d| d.description.clone()).collect();
        let ids: Vec<String> = devices.iter().map(|d| d.pcm_id.clone()).collect();
        if let Some(idx) =
            select_device_index(&descs, text).or_else(|| select_device_index(&ids, text))
        {
            let dev = &devices[idx];
            let label = format!("{} [ALSA {}]", dev.description, dev.pcm_id);
            return Ok((dev.pcm_id.clone(), label));
        }
        return Err(ExclusiveError::new(
            ExclusiveErrorKind::DeviceNotFound,
            format!("找不到与“{text}”匹配的物理 ALSA hw 输出设备"),
        ));
    }

    let devices = collect_hardware_pcms();
    if let Some(first) = devices.into_iter().next() {
        let label = format!("{} [ALSA {}]", first.description, first.pcm_id);
        Ok((first.pcm_id, label))
    } else {
        Err(ExclusiveError::new(
            ExclusiveErrorKind::DeviceNotFound,
            "未找到可用的物理 ALSA hw 输出设备（可能不存在声卡，或仅有虚拟混音设备）",
        ))
    }
}

struct OpenedPcm {
    pcm: PCM,
    format: PcmFormat,
    buffer_frames: u32,
    period_frames: usize,
    can_pause: bool,
}

fn alsa_format_for_bits(bits: u16) -> Format {
    match bits {
        32 => Format::s32(),
        24 => Format::s24_3(),
        _ => Format::s16(),
    }
}

fn open_and_negotiate(
    pcm_id: &str,
    req: &ExclusiveRequest,
) -> Result<(OpenedPcm, String), ExclusiveError> {
    // Install a thread-local ALSA error sink during candidate probing so rejected hw_params
    // attempts do not spam stderr of the host application.
    let _error_sink = alsa::Output::local_error_handler().ok();
    let pcm = PCM::new(pcm_id, Direction::Playback, false).map_err(|e| {
        // Opening a non-existent hw card/device id yields EINVAL on some ALSA configurations
        // (e.g. PipeWire plugin chains); before hw_params that means the device id is invalid.
        if classify_alsa_errno(e.errno()) == ExclusiveErrorKind::UnsupportedFormat {
            ExclusiveError::new(
                ExclusiveErrorKind::DeviceNotFound,
                format!("找不到或无法打开物理 ALSA 输出设备 {pcm_id}（{e}）"),
            )
        } else {
            map_alsa_error(&format!("打开 ALSA 设备 {pcm_id} 失败"), &e)
        }
    })?;
    let mix_rate = 48_000;
    let candidates = format_candidates(req.sample_rate, mix_rate);
    let mut last_error: Option<ExclusiveError> = None;

    for candidate in &candidates {
        let Ok(hwp) = HwParams::any(&pcm) else {
            continue;
        };
        if let Err(e) = hwp
            .set_access(Access::RWInterleaved)
            .and_then(|()| hwp.set_channels(u32::from(EXCLUSIVE_CHANNELS)))
            .and_then(|()| hwp.set_rate(candidate.sample_rate, alsa::ValueOr::Nearest))
            .and_then(|()| hwp.set_format(alsa_format_for_bits(candidate.bits_per_sample)))
        {
            if classify_alsa_errno(e.errno()) == ExclusiveErrorKind::Busy {
                return Err(map_alsa_error("设置 ALSA 硬件参数失败", &e));
            }
            last_error = Some(map_alsa_error("设置 ALSA 硬件参数失败", &e));
            continue;
        }
        let target_rate = hwp.get_rate().unwrap_or(candidate.sample_rate);
        let target_buf = (u64::from(target_rate) * u64::from(buffer_ms_clamped(req.buffer_ms))
            / 1_000)
            .clamp(256, 1_048_576) as i64;
        let _ = hwp.set_buffer_size_near(target_buf);
        let target_period = (target_buf / 4).clamp(64, 16_384);
        let _ = hwp.set_period_size_near(target_period, alsa::ValueOr::Nearest);

        match pcm.hw_params(&hwp) {
            Ok(()) => {
                let actual_bits = match hwp.get_format() {
                    Ok(f) if f == Format::s32() => 32,
                    Ok(f) if f == Format::s24_3() => 24,
                    Ok(f) if f == Format::s16() => 16,
                    _ => candidate.bits_per_sample,
                };
                let rate = hwp.get_rate().unwrap_or(target_rate);
                let buf_frames = hwp.get_buffer_size().unwrap_or(target_buf).max(1) as u32;
                let period_frames =
                    hwp.get_period_size()
                        .unwrap_or(target_period)
                        .clamp(64, MAX_SCRATCH_FRAMES as i64) as usize;
                let can_pause = hwp.can_pause();
                drop(hwp);

                if let Ok(swp) = pcm.sw_params_current() {
                    let _ = swp.set_start_threshold(period_frames as i64);
                    let _ = pcm.sw_params(&swp);
                }
                if let Err(e) = pcm.prepare() {
                    last_error = Some(map_alsa_error("准备 ALSA 音频流失败", &e));
                    continue;
                }
                return Ok((
                    OpenedPcm {
                        pcm,
                        format: PcmFormat {
                            sample_rate: rate,
                            bits_per_sample: actual_bits,
                        },
                        buffer_frames: buf_frames,
                        period_frames,
                        can_pause,
                    },
                    pcm_id.to_string(),
                ));
            }
            Err(e) => {
                let kind = classify_alsa_errno(e.errno());
                drop(hwp);
                if kind == ExclusiveErrorKind::Busy {
                    return Err(map_alsa_error("初始化 ALSA 独占设备失败", &e));
                }
                if kind == ExclusiveErrorKind::DeviceNotFound {
                    return Err(map_alsa_error("初始化 ALSA 独占设备失败", &e));
                }
                last_error = Some(map_alsa_error("初始化 ALSA 硬件参数失败", &e));
            }
        }
    }

    Err(last_error.unwrap_or_else(|| {
        ExclusiveError::new(
            ExclusiveErrorKind::UnsupportedFormat,
            format!("ALSA 设备 {pcm_id} 不支持 2 声道 16/24/32-bit 独占 PCM 格式"),
        )
    }))
}

enum Command {
    Resume,
    Pause,
    Stop,
}

struct Control {
    cmd_tx: Sender<Command>,
    ack_rx: Receiver<bool>,
}

/// Handle to the dedicated ALSA exclusive render thread.
pub(crate) struct StreamInner {
    control: Mutex<Control>,
    thread: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
}

impl StreamInner {
    fn request(&self, running: bool) -> bool {
        let guard = self.control.lock().unwrap_or_else(|p| p.into_inner());
        let cmd = if running {
            Command::Resume
        } else {
            Command::Pause
        };
        if guard.cmd_tx.send(cmd).is_err() {
            return false;
        }
        matches!(guard.ack_rx.recv_timeout(CONTROL_ACK_TIMEOUT), Ok(true))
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
        if let Ok(ctrl) = self.control.lock() {
            let _ = ctrl.cmd_tx.send(Command::Stop);
        }
        if let Some(handle) = self.thread.take() {
            let deadline = Instant::now() + Duration::from_secs(1);
            while !handle.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

pub(crate) fn open_inner<F, E>(
    req: ExclusiveRequest,
    fill: F,
    on_error: E,
) -> Result<(StreamInfo, StreamInner), ExclusiveError>
where
    F: FnMut(&mut [f32]) + Send + 'static,
    E: Fn(String) + Send + Sync + 'static,
{
    let (pcm_id, display_name) = resolve_target(req.device_name.as_deref())?;
    let (cmd_tx, cmd_rx) = mpsc::channel::<Command>();
    let (ack_tx, ack_rx) = mpsc::channel::<bool>();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<StreamInfo, ExclusiveError>>();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let display_for_info = display_name.clone();

    let handle = thread::Builder::new()
        .name("moremusic-alsa-exclusive".to_string())
        .spawn(move || {
            render_thread_main(
                &pcm_id,
                display_for_info,
                &req,
                cmd_rx,
                ack_tx,
                thread_stop,
                ready_tx,
                fill,
                on_error,
            );
        })
        .map_err(|e| ExclusiveError::other(format!("创建 ALSA 独占音频线程失败：{e}")))?;

    let ready = match ready_rx.recv_timeout(OPEN_READY_TIMEOUT) {
        Ok(r) => r,
        Err(RecvTimeoutError::Timeout) => Err(ExclusiveError::other("打开 ALSA 独占音频流超时")),
        Err(RecvTimeoutError::Disconnected) => {
            Err(ExclusiveError::other("ALSA 独占音频线程意外退出"))
        }
    };
    drop(ready_rx);

    match ready {
        Ok(info) => Ok((
            info,
            StreamInner {
                control: Mutex::new(Control { cmd_tx, ack_rx }),
                thread: Some(handle),
                stop,
            },
        )),
        Err(err) => {
            stop.store(true, Ordering::SeqCst);
            let _ = cmd_tx.send(Command::Stop);
            let _ = handle.join();
            Err(err)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_thread_main<F, E>(
    pcm_id: &str,
    display_name: String,
    req: &ExclusiveRequest,
    cmd_rx: Receiver<Command>,
    ack_tx: Sender<bool>,
    stop: Arc<AtomicBool>,
    ready_tx: Sender<Result<StreamInfo, ExclusiveError>>,
    mut fill: F,
    on_error: E,
) where
    F: FnMut(&mut [f32]) + Send + 'static,
    E: Fn(String) + Send + Sync + 'static,
{
    let (opened, actual_id) = match open_and_negotiate(pcm_id, req) {
        Ok(pair) => pair,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };
    let OpenedPcm {
        pcm,
        format,
        buffer_frames,
        period_frames,
        can_pause,
    } = opened;
    let info = StreamInfo {
        device_name: if display_name.starts_with("hw:") {
            display_name
        } else {
            format!("{display_name} ({actual_id})")
        },
        sample_rate: format.sample_rate,
        channels: EXCLUSIVE_CHANNELS,
        bits_per_sample: format.bits_per_sample,
        buffer_frames,
    };
    if ready_tx.send(Ok(info)).is_err() {
        let _ = pcm.drop();
        return;
    }

    let frame_bytes = usize::from(format.block_align());
    let scratch_frames = period_frames.clamp(64, MAX_SCRATCH_FRAMES);
    let mut scratch = vec![0.0_f32; scratch_frames * usize::from(EXCLUSIVE_CHANNELS)];
    let mut byte_buf = vec![0_u8; scratch_frames * frame_bytes];
    let io = pcm.io_bytes();
    let mut running = false;
    let mut consecutive_xruns = 0_u32;
    let mut fatal: Option<String> = None;

    'main: loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        loop {
            match cmd_rx.try_recv() {
                Ok(Command::Resume) => {
                    let ok = prepare_for_resume(&pcm);
                    if ok {
                        running = true;
                        consecutive_xruns = 0;
                    }
                    let _ = ack_tx.send(ok);
                }
                Ok(Command::Pause) => {
                    if running && can_pause {
                        if pcm.pause(true).is_err() {
                            let _ = pcm.drop();
                        }
                    } else if running {
                        let _ = pcm.drop();
                    }
                    running = false;
                    // Also discard residual frames so resume never bursts stale audio.
                    let _ = pcm.drop();
                    let _ = pcm.prepare();
                    let _ = ack_tx.send(true);
                }
                Ok(Command::Stop) => {
                    break 'main;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    break 'main;
                }
            }
        }

        if !running {
            match cmd_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Command::Resume) => {
                    if prepare_for_resume(&pcm) {
                        running = true;
                        consecutive_xruns = 0;
                    }
                    let _ = ack_tx.send(true);
                }
                Ok(Command::Pause) => {
                    let _ = pcm.drop();
                    let _ = pcm.prepare();
                    let _ = ack_tx.send(true);
                }
                Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break 'main;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            continue;
        }

        match pcm.wait(Some(50)) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(e) if e.errno() == ERR_EINTR => continue,
            Err(e) if matches!(e.errno(), ERR_EPIPE | ERR_ESTRPIPE) => {
                let _ = pcm.prepare();
                consecutive_xruns += 1;
                if consecutive_xruns > 50 {
                    fatal = Some(format!("ALSA 独占音频流欠载恢复失败（{e}）"));
                    break;
                }
                continue;
            }
            Err(e) => {
                fatal = Some(map_alsa_error("等待 ALSA 独占音频缓冲失败", &e).message);
                break;
            }
        }

        let avail = pcm.avail_update().unwrap_or(0);
        if avail <= 0 {
            continue;
        }
        let mut remaining = (avail as usize).min(scratch_frames);
        let mut wrote_any = false;
        let mut guard_loops = 0;
        while remaining > 0 && guard_loops < 4 {
            guard_loops += 1;
            let chunk_frames = remaining.min(period_frames).min(scratch_frames).max(1);
            let sample_count = chunk_frames * usize::from(EXCLUSIVE_CHANNELS);
            let block = &mut scratch[..sample_count];
            block.fill(0.0);
            if std::panic::catch_unwind(AssertUnwindSafe(|| fill(block))).is_err() {
                block.fill(0.0);
            }
            let byte_count = chunk_frames * frame_bytes;
            let encoded =
                encode_f32_to_pcm(block, format.bits_per_sample, &mut byte_buf[..byte_count]);
            if encoded * usize::from(format.bits_per_sample) / 8 < byte_count {
                byte_buf[..byte_count].fill(0);
            }

            match io.writei(&byte_buf[..byte_count]) {
                Ok(0) => break,
                Ok(written_frames) => {
                    wrote_any = true;
                    let consumed_frames = written_frames.min(chunk_frames);
                    consecutive_xruns = 0;
                    remaining = remaining.saturating_sub(consumed_frames);
                    if consumed_frames < chunk_frames {
                        // Keep unwritten tail by shifting bytes forward.
                        let consumed_bytes = consumed_frames * frame_bytes;
                        byte_buf.copy_within(consumed_bytes..byte_count, 0);
                        let leftover_bytes = byte_count - consumed_bytes;
                        let mut offset = 0;
                        while offset < leftover_bytes {
                            match io.writei(&byte_buf[offset..byte_count]) {
                                Ok(n) if n > 0 => {
                                    offset += n * frame_bytes;
                                    remaining = remaining.saturating_sub(n.min(remaining));
                                }
                                _ => break,
                            }
                        }
                        break;
                    }
                }
                Err(e) if e.errno() == ERR_EINTR => continue,
                Err(e) if matches!(e.errno(), ERR_EPIPE | ERR_ESTRPIPE) => {
                    let _ = pcm.prepare();
                    consecutive_xruns += 1;
                    if consecutive_xruns > 50 {
                        fatal = Some(format!("ALSA 独占音频写入欠载恢复失败（{e}）"));
                        break 'main;
                    }
                    break;
                }
                Err(e) => {
                    fatal = Some(map_alsa_error("ALSA 独占音频写入失败", &e).message);
                    break 'main;
                }
            }
        }
        if wrote_any && pcm.state() == State::Prepared {
            let _ = pcm.start();
        }
    }

    let _ = pcm.drop();
    if let Some(message) = fatal {
        on_error(message);
    }
}

fn prepare_for_resume(pcm: &PCM) -> bool {
    let _ = pcm.drop();
    pcm.prepare().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_pcm_name_filter_excludes_plugins_and_defaults() {
        assert!(is_hardware_pcm_name("hw:0,0"));
        assert!(is_hardware_pcm_name("hw:CARD=Generic,DEV=0"));
        assert!(is_hardware_pcm_name("hw:CARD=PCH,DEV=1"));
        assert!(!is_hardware_pcm_name("hw:"));
        assert!(!is_hardware_pcm_name("plughw:0,0"));
        assert!(!is_hardware_pcm_name("plughw:CARD=Generic,DEV=0"));
        assert!(!is_hardware_pcm_name("default"));
        assert!(!is_hardware_pcm_name("sysdefault:CARD=Generic"));
        assert!(!is_hardware_pcm_name("pipewire"));
        assert!(!is_hardware_pcm_name("pulse"));
    }

    #[test]
    fn extract_hw_token_handles_embedded_labels() {
        assert_eq!(extract_hw_token("hw:0,0"), Some("hw:0,0".to_string()));
        assert_eq!(
            extract_hw_token("HDA Intel PCH [ALSA hw:CARD=PCH,DEV=0]"),
            Some("hw:CARD=PCH,DEV=0".to_string())
        );
        assert_eq!(
            extract_hw_token("内置音频（ALSA hw:1,2）"),
            Some("hw:1,2".to_string())
        );
        assert_eq!(extract_hw_token("plughw:0,0"), None);
        assert_eq!(extract_hw_token("USB DAC"), None);
        assert_eq!(extract_hw_token("hw:"), None);
    }

    #[test]
    fn alsa_errno_mapping_covers_busy_format_and_missing() {
        assert_eq!(classify_alsa_errno(ERR_EBUSY), ExclusiveErrorKind::Busy);
        assert_eq!(
            classify_alsa_errno(ERR_ENODEV),
            ExclusiveErrorKind::DeviceNotFound
        );
        assert_eq!(
            classify_alsa_errno(ERR_ENOENT),
            ExclusiveErrorKind::DeviceNotFound
        );
        assert_eq!(
            classify_alsa_errno(ERR_EINVAL),
            ExclusiveErrorKind::UnsupportedFormat
        );
        assert_eq!(classify_alsa_errno(999), ExclusiveErrorKind::Other);
        let busy = map_alsa_error("测试", &alsa::Error::new("snd_pcm_open", ERR_EBUSY));
        assert_eq!(busy.kind, ExclusiveErrorKind::Busy);
        assert!(busy.message.contains("PulseAudio/PipeWire"));
    }

    #[test]
    fn missing_explicit_hw_device_reports_device_not_found() {
        let err = crate::open_exclusive(
            ExclusiveRequest {
                device_name: Some("hw:99,99".to_string()),
                sample_rate: Some(48_000),
                buffer_ms: 40,
            },
            |block: &mut [f32]| block.fill(0.0),
            |_msg: String| {},
        )
        .expect_err("hw:99,99 must not exist");
        assert!(
            matches!(
                err.kind,
                ExclusiveErrorKind::DeviceNotFound | ExclusiveErrorKind::Busy
            ),
            "unexpected error kind/message: {err:?}"
        );
    }

    #[test]
    fn enumerate_and_optionally_open_first_hw_device_without_panicking() {
        let devices = list_hardware_pcms();
        for dev in &devices {
            assert!(
                is_hardware_pcm_name(&dev.pcm_id),
                "non-hw id leaked: {dev:?}"
            );
            assert!(!dev.description.trim().is_empty());
        }
        // Hardware-dependent portion: only exercises real open when a physical hw PCM exists
        // and is not busy; no `#[ignore]` needed because both paths assert valid behavior.
        if let Some(first) = devices.first() {
            match crate::open_exclusive(
                ExclusiveRequest {
                    device_name: Some(first.pcm_id.clone()),
                    sample_rate: None,
                    buffer_ms: 40,
                },
                |block: &mut [f32]| block.fill(0.0),
                |_msg: String| {},
            ) {
                Ok(stream) => {
                    assert!(stream.is_exclusive());
                    assert_eq!(stream.channels(), 2);
                    assert!(matches!(stream.bits_per_sample(), 16 | 24 | 32));
                    assert!(stream.resume());
                    std::thread::sleep(Duration::from_millis(30));
                    assert!(stream.pause());
                    assert!(stream.resume());
                    drop(stream);
                }
                Err(err) => {
                    assert_ne!(err.kind, ExclusiveErrorKind::Unsupported);
                }
            }
        }
    }
}
