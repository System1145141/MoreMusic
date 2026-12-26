//! Test DSP provider without FLAG_REPLACES_MAIN_CHAIN (FIX-08 rejection tests).
use std::ffi::{CStr, c_char, c_void};

#[repr(C)]
struct MmDspPluginInfo {
    name: *const c_char,
    version: *const c_char,
    vendor: *const c_char,
    max_channels: u32,
    flags: u32,
}

#[repr(C)]
struct MmDspPluginApi {
    abi_version: u32,
    struct_size: u32,
    info: *const MmDspPluginInfo,
    create: Option<unsafe extern "C" fn(u32, u32) -> *mut c_void>,
    destroy: Option<unsafe extern "C" fn(*mut c_void)>,
    process: Option<unsafe extern "C" fn(*mut c_void, *mut f32, u32, u32) -> i32>,
    set_parameter: Option<unsafe extern "C" fn(*mut c_void, *const c_char, f32) -> i32>,
    get_parameter: Option<unsafe extern "C" fn(*mut c_void, *const c_char, *mut f32) -> i32>,
    latency_frames: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    reset: Option<unsafe extern "C" fn(*mut c_void)>,
}

struct Plugin {
    gain: f32,
    fail_next: bool,
    sample_rate: u32,
    channels: u32,
}

unsafe extern "C" fn create(sample_rate: u32, channels: u32) -> *mut c_void {
    Box::into_raw(Box::new(Plugin {
        gain: 1.0,
        fail_next: false,
        sample_rate,
        channels,
    }))
    .cast()
}

unsafe extern "C" fn destroy(handle: *mut c_void) {
    if !handle.is_null() {
        // SAFETY: pointer came from Box::into_raw in create.
        drop(unsafe { Box::from_raw(handle.cast::<Plugin>()) });
    }
}

unsafe extern "C" fn process(handle: *mut c_void, interleaved: *mut f32, frames: u32, channels: u32) -> i32 {
    if handle.is_null() || interleaved.is_null() || channels == 0 {
        return -3;
    }
    // SAFETY: valid instance pointer + caller guarantees frames*channels floats.
    let plugin = unsafe { &mut *handle.cast::<Plugin>() };
    if plugin.fail_next {
        plugin.fail_next = false;
        return -1;
    }
    let n = frames as usize * channels as usize;
    for i in 0..n {
        // SAFETY: i < n and buffer is valid for n elements.
        unsafe {
            let ptr = interleaved.add(i);
            *ptr *= plugin.gain;
        }
    }
    0
}

unsafe extern "C" fn set_parameter(handle: *mut c_void, key: *const c_char, value: f32) -> i32 {
    if handle.is_null() || key.is_null() {
        return -3;
    }
    // SAFETY: pointers validated and owned by caller.
    let plugin = unsafe { &mut *handle.cast::<Plugin>() };
    let key = match unsafe { CStr::from_ptr(key) }.to_str() {
        Ok(key) => key,
        Err(_) => return -4,
    };
    match key {
        "gain" => {
            plugin.gain = if value.is_finite() { value.clamp(0.0, 4.0) } else { 1.0 };
            0
        }
        "fail_next" => {
            plugin.fail_next = value != 0.0;
            0
        }
        _ => -2,
    }
}

unsafe extern "C" fn get_parameter(handle: *mut c_void, key: *const c_char, out: *mut f32) -> i32 {
    if handle.is_null() || key.is_null() || out.is_null() {
        return -3;
    }
    // SAFETY: pointers validated.
    let plugin = unsafe { &*handle.cast::<Plugin>() };
    let key = match unsafe { CStr::from_ptr(key) }.to_str() {
        Ok(key) => key,
        Err(_) => return -4,
    };
    match key {
        "gain" => {
            // SAFETY: out validated non-null.
            unsafe { *out = plugin.gain };
            0
        }
        _ => -2,
    }
}

unsafe extern "C" fn latency_frames(_handle: *mut c_void) -> u32 {
    64
}

unsafe extern "C" fn reset(_handle: *mut c_void) {}

struct SyncInfo(MmDspPluginInfo);
unsafe impl Sync for SyncInfo {}
struct SyncHolder(MmDspPluginApi);
unsafe impl Sync for SyncHolder {}

static INFO: SyncInfo = SyncInfo(MmDspPluginInfo {
    name: b"mm-dsp-test-plugin-flags0\0" as *const u8 as *const c_char,
    version: b"1.0.0\0" as *const u8 as *const c_char,
    vendor: b"MoreMusic tests\0" as *const u8 as *const c_char,
    max_channels: 2,
    flags: 0,
});

static API: SyncHolder = SyncHolder(MmDspPluginApi {
    abi_version: 1,
    struct_size: std::mem::size_of::<MmDspPluginApi>() as u32,
    info: &INFO.0 as *const MmDspPluginInfo,
    create: Some(create),
    destroy: Some(destroy),
    process: Some(process),
    set_parameter: Some(set_parameter),
    get_parameter: Some(get_parameter),
    latency_frames: Some(latency_frames),
    reset: Some(reset),
});

#[unsafe(no_mangle)]
pub extern "C" fn moremusic_dsp_entry_v1() -> *const MmDspPluginApi {
    &API.0 as *const MmDspPluginApi
}
