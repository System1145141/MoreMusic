//! Test plugin returning an unsupported ABI version (99) for rejection tests.
#![allow(non_camel_case_types)]

#[repr(C)]
struct BadApi {
    abi_version: u32,
    struct_size: u32,
}

struct SyncBad(BadApi);
unsafe impl Sync for SyncBad {}

static BAD: SyncBad = SyncBad(BadApi {
    abi_version: 99,
    struct_size: 16,
});

#[unsafe(no_mangle)]
pub extern "C" fn moremusic_dsp_entry_v1() -> *const BadApi {
    &BAD.0 as *const BadApi
}
