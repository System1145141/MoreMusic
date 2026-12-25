use super::*;

#[test]
fn resolve_provider_path_handles_names_stems_and_explicit_paths() {
    let dir = tempfile::tempdir().unwrap();
    let providers = providers_dir(dir.path());
    std::fs::create_dir_all(&providers).unwrap();
    let so = providers.join("my-eq.so");
    std::fs::write(&so, b"not a real lib").unwrap();

    assert_eq!(resolve_provider_path(dir.path(), "my-eq"), so);
    assert_eq!(resolve_provider_path(dir.path(), "my-eq.so"), so);
    assert_eq!(
        resolve_provider_path(dir.path(), "/abs/path/lib.so"),
        std::path::PathBuf::from("/abs/path/lib.so")
    );
    assert_eq!(
        resolve_provider_path(dir.path(), "rel/dir/lib.so"),
        std::path::PathBuf::from("rel/dir/lib.so")
    );
    assert_eq!(
        resolve_provider_path(dir.path(), "missing"),
        providers.join("missing")
    );
}

#[test]
fn scan_providers_on_missing_or_empty_dir_and_invalid_files() {
    let dir = tempfile::tempdir().unwrap();
    assert!(scan_providers(&dir.path().join("nope")).is_empty());
    assert!(scan_providers(dir.path()).is_empty());
    // A text file with a .so name is reported as a failed inspection, never a panic.
    let bogus = dir.path().join("bogus.so");
    std::fs::write(&bogus, b"plain text").unwrap();
    let listed = scan_providers(dir.path());
    assert_eq!(listed.len(), 1);
    assert!(!listed[0].ok);
    assert!(listed[0].error.is_some());
    assert_eq!(listed[0].path, bogus);
    // Non-library files are ignored by the scanner.
    std::fs::write(dir.path().join("readme.txt"), b"hi").unwrap();
    assert_eq!(scan_providers(dir.path()).len(), 1);
    let missing = inspect_provider(&dir.path().join("not-there.dll"));
    assert!(!missing.ok);
    assert_eq!(missing.error.as_deref(), Some("文件不存在"));
}

#[test]
fn abi_constants_match_header_contract() {
    assert_eq!(MM_DSP_ABI_VERSION, 1);
    assert_eq!(ENTRY_SYMBOL, "moremusic_dsp_entry_v1");
    assert_eq!(FLAG_REPLACES_MAIN_CHAIN, 1);
    assert!(std::mem::size_of::<MmDspPluginApi>() >= 2 * 4 + 5 * 8);
}
