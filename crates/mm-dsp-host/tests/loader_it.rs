//! Integration tests for loading real cdylib providers built from the fixture crates.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use mm_dsp_host::{
    DspHost, DspHostError, LoadOrCallError, inspect_provider, resolve_provider_path, scan_providers,
};

struct Fixtures {
    good: PathBuf,
    bad: PathBuf,
}

fn lib_file_name(crate_name: &str) -> String {
    if cfg!(target_os = "windows") {
        format!("{crate_name}.dll")
    } else if cfg!(target_os = "macos") {
        format!("lib{crate_name}.dylib")
    } else {
        format!("lib{crate_name}.so")
    }
}

fn build_fixture(manifest_rel: &str, crate_name: &str, debug_dir: &Path) -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest = manifest_dir.join(manifest_rel);
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let status = Command::new(cargo)
        .args([
            "build",
            "--offline",
            "--quiet",
            "--manifest-path",
            manifest.to_str().expect("manifest path"),
            "--target-dir",
            debug_dir
                .parent()
                .expect("target dir")
                .to_str()
                .expect("target dir"),
        ])
        .status()
        .expect("run cargo build for fixture plugin");
    assert!(status.success(), "building {manifest_rel} failed");
    let lib = debug_dir.join(lib_file_name(crate_name));
    assert!(lib.is_file(), "built plugin not found at {}", lib.display());
    lib
}

fn fixtures() -> &'static Fixtures {
    static FIXTURES: OnceLock<Fixtures> = OnceLock::new();
    FIXTURES.get_or_init(|| {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let target_dir = manifest_dir.join("../../target/dsp-fixture-build");
        let debug_dir = target_dir.join("debug");
        let good = build_fixture(
            "tests/fixture_plugin/Cargo.toml",
            "mm_dsp_test_plugin",
            &debug_dir,
        );
        let bad = build_fixture(
            "tests/fixture_bad/Cargo.toml",
            "mm_dsp_test_plugin_bad",
            &debug_dir,
        );
        let _ = std::fs::create_dir_all(&debug_dir);
        Fixtures { good, bad }
    })
}

#[test]
fn loads_valid_provider_reads_metadata_parameters_processes_and_unloads() {
    let good = &fixtures().good;
    let inspected = inspect_provider(good);
    assert!(inspected.ok, "inspect failed: {:?}", inspected.error);
    assert_eq!(inspected.name, "mm-dsp-test-plugin");
    assert_eq!(inspected.version, "1.0.0");
    assert_eq!(inspected.vendor, "MoreMusic tests");
    assert_eq!(inspected.abi_version, 1);
    assert_eq!(inspected.max_channels, 2);
    assert_eq!(inspected.flags, 1);

    let mut host = DspHost::load(good, 48_000, 2).expect("load provider");
    assert_eq!(host.name(), "mm-dsp-test-plugin");
    assert_eq!(host.version(), "1.0.0");
    assert_eq!(host.vendor(), "MoreMusic tests");
    assert_eq!(host.abi_version(), 1);
    assert_eq!(host.latency_frames(), 64);
    assert!(host.replaces_main_chain());
    assert!(!host.is_failed());
    assert_eq!(host.sample_rate(), 48_000);
    assert_eq!(host.channels(), 2);
    assert_eq!(host.get_parameter("gain").expect("default gain"), 1.0);

    host.set_parameter("gain", 0.5).expect("set gain");
    assert!((host.get_parameter("gain").expect("get gain") - 0.5).abs() < 1e-6);
    let mut buf = vec![1.0_f32; 16];
    host.process(&mut buf).expect("process");
    assert!(buf.iter().all(|s| (*s - 0.5).abs() < 1e-6), "{buf:?}");
    host.reset();
    // Unknown parameter reports a failure without poisoning the instance.
    let err = host.set_parameter("nope", 1.0).expect_err("unknown param");
    assert!(
        matches!(err.kind, LoadOrCallError::ParameterFailed(-2)),
        "{err:?}"
    );
    assert!(
        !host.is_failed(),
        "parameter error does not disable audio processing"
    );
    drop(host);

    // Loading/unloading repeatedly must be stable and give a fresh state each time.
    for _ in 0..10 {
        let host = DspHost::load(good, 44_100, 2).expect("reload");
        assert_eq!(host.get_parameter("gain").expect("fresh gain"), 1.0);
    }
}

#[test]
fn process_failure_disables_instance_until_reloaded() {
    let good = &fixtures().good;
    let mut host = DspHost::load(good, 48_000, 2).expect("load");
    host.set_parameter("fail_next", 1.0).expect("arm failure");
    let mut buf = vec![0.1_f32; 8];
    let err = host.process(&mut buf).expect_err("process must fail");
    assert!(
        matches!(err.kind, LoadOrCallError::ProcessFailed(-1)),
        "{err:?}"
    );
    assert!(host.is_failed());
    let again = host.process(&mut buf).expect_err("disabled afterwards");
    assert!(matches!(again.kind, LoadOrCallError::Disabled), "{again:?}");
    assert!(
        host.set_parameter("gain", 0.2).is_err(),
        "disabled instance rejects params"
    );
    drop(host);
    // A fresh instance is healthy again (the app falls back to the built-in chain on failure).
    let mut fresh = DspHost::load(good, 48_000, 2).expect("reload after failure");
    let mut ok_buf = vec![0.1_f32; 8];
    fresh.process(&mut ok_buf).expect("fresh instance healthy");
}

#[test]
fn rejects_bad_abi_and_non_libraries_without_panicking() {
    let bad = &fixtures().bad;
    let inspected = inspect_provider(bad);
    assert!(!inspected.ok);
    assert!(
        inspected
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("ABI 版本不匹配"),
        "{:?}",
        inspected.error
    );
    let err = DspHost::load(bad, 48_000, 2).expect_err("bad ABI must be rejected");
    assert!(
        matches!(
            err.kind,
            LoadOrCallError::AbiMismatch {
                found: 99,
                expected: 1
            }
        ),
        "{err:?}"
    );
    let _: &DspHostError = &err;

    let dir = tempfile::tempdir().unwrap();
    let bogus = dir.path().join("not-a-lib.so");
    std::fs::write(&bogus, b"definitely not an ELF/SO file").unwrap();
    let err = DspHost::load(&bogus, 48_000, 2).expect_err("garbage file must fail");
    assert!(matches!(err.kind, LoadOrCallError::Open(_)), "{err:?}");
    let inspected = inspect_provider(&bogus);
    assert!(!inspected.ok);
    assert!(inspected.error.is_some());
}

#[test]
fn scan_and_resolve_providers_from_config_directory() {
    let fixtures = fixtures();
    let dir = tempfile::tempdir().unwrap();
    let providers = mm_dsp_host::providers_dir(dir.path());
    std::fs::create_dir_all(&providers).unwrap();
    let good_copy = providers.join("my-eq.so");
    let bad_copy = providers.join("bad-abi.so");
    std::fs::copy(&fixtures.good, &good_copy).unwrap();
    std::fs::copy(&fixtures.bad, &bad_copy).unwrap();
    std::fs::write(providers.join("notes.txt"), b"hi").unwrap();

    let resolved = resolve_provider_path(dir.path(), "my-eq");
    assert_eq!(resolved, good_copy);
    let host = DspHost::load(&resolved, 48_000, 2).expect("load resolved provider");
    assert_eq!(host.name(), "mm-dsp-test-plugin");

    let listed = scan_providers(&providers);
    assert_eq!(listed.len(), 2, "only .so files are inspected: {listed:?}");
    let ok_entry = listed
        .iter()
        .find(|p| p.path == good_copy)
        .expect("good entry");
    assert!(ok_entry.ok);
    assert_eq!(ok_entry.name, "mm-dsp-test-plugin");
    let bad_entry = listed
        .iter()
        .find(|p| p.path == bad_copy)
        .expect("bad entry");
    assert!(!bad_entry.ok);
    assert!(
        bad_entry
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("ABI")
    );
}
