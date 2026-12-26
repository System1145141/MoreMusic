//! Integration tests for the M3-06 CUE parser (mm-library public API).
//!
//! Uses the checked-in fixtures under fixtures/cue/ plus temp files for
//! lossy UTF-8 and error paths.

use std::path::{Path, PathBuf};

use mm_library::{CueError, CueSheet, parse_cue, parse_cue_bytes, parse_cue_file, timestamp_ms};

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/cue")
}

#[test]
fn reexported_api_parses_single_flac_fixture() {
    let sheet: CueSheet =
        parse_cue_file(&fixtures_dir().join("single_flac.cue")).expect("single_flac.cue");
    assert_eq!(sheet.title.as_deref(), Some("The Dark Side of the Moon"));
    assert_eq!(sheet.tracks.len(), 4);
    let starts: Vec<u64> = sheet.tracks.iter().map(|track| track.start_ms).collect();
    assert_eq!(starts, vec![0, 112_000, 333_000, 597_600]);
    let ends: Vec<Option<u64>> = sheet.tracks.iter().map(|track| track.end_ms).collect();
    assert_eq!(
        ends,
        vec![Some(110_000), Some(331_000), Some(597_600), None]
    );
    assert_eq!(sheet.tracks[2].performer_or(&sheet), Some("Pink Floyd"));
    assert_eq!(timestamp_ms("00:00:75"), Some(1_000));
}

#[test]
fn fixture_errors_expose_line_and_chinese_message() {
    let err: CueError =
        parse_cue_file(&fixtures_dir().join("missing_index.cue")).expect_err("missing index");
    assert_eq!(err.line, 8);
    assert!(err.to_string().contains("第 8 行"), "{}", err);
    assert!(err.to_string().contains("曲目 02 缺少 INDEX 01"), "{}", err);

    let err = parse_cue_file(&fixtures_dir().join("malformed_index.cue")).expect_err("bad frame");
    assert_eq!(err.line, 4);
    assert!(err.to_string().contains("00:00:76"), "{}", err);

    let err = parse_cue_file(&fixtures_dir().join("no_tracks.cue")).expect_err("no tracks");
    assert_eq!(err.line, 0);
    assert!(err.to_string().contains("没有任何 TRACK"), "{}", err);
}

#[test]
fn parses_wav_bom_crlf_and_multi_file_fixtures_from_disk() {
    let wav = parse_cue_file(&fixtures_dir().join("wav_bom_crlf.cue")).expect("wav");
    assert!(!wav.lossy_utf8);
    assert_eq!(wav.title.as_deref(), Some("Best of \"La Môme\""));
    assert_eq!(wav.tracks.len(), 3);
    assert!(!wav.tracks[1].is_audio);
    assert_eq!(wav.audio_tracks().count(), 2);
    assert_eq!(wav.tracks[2].effective_title(), "Track 03");

    let multi = parse_cue_file(&fixtures_dir().join("multi_file.cue")).expect("multi");
    assert_eq!(multi.tracks.len(), 5);
    assert_eq!(multi.tracks_in_file("Bonus/bonus.wav").count(), 1);
    assert_eq!(multi.tracks[1].end_ms, None, "last track of first FILE");
    assert_eq!(multi.tracks[3].end_ms, None, "last track of second FILE");
    assert_eq!(multi.tracks[2].start_ms, 2_266);
}

#[test]
fn temp_files_cover_lossy_utf8_and_missing_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let lossy = dir.path().join("legacy.cue");
    std::fs::write(
        &lossy,
        b"TITLE \"Caf\xE9\"\r\nFILE \"a.flac\" WAVE\r\n  TRACK 01 AUDIO\r\n    INDEX 01 00:00:00\r\n",
    )
    .expect("write");
    let sheet = parse_cue_file(&lossy).expect("lossy");
    assert!(sheet.lossy_utf8);
    assert_eq!(sheet.legacy_encoding, None);
    assert_eq!(
        sheet.decoding_warning().as_deref(),
        Some("CUE 编码无法识别，已按 UTF-8 lossy 解码")
    );
    assert_eq!(sheet.title.as_deref(), Some("Caf\u{fffd}"));

    // GBK-encoded titles decode without replacement and carry a warning.
    let gbk_path = dir.path().join("gbk.cue");
    let mut gbk = b"TITLE \"".to_vec();
    gbk.extend_from_slice(&[0xC7, 0xE7, 0xCC, 0xEC]);
    gbk.extend_from_slice(
        b"\"\r\nFILE \"a.flac\" WAVE\r\n  TRACK 01 AUDIO\r\n    INDEX 01 00:00:00\r\n",
    );
    std::fs::write(&gbk_path, gbk).expect("write gbk");
    let sheet = parse_cue_file(&gbk_path).expect("gbk");
    assert!(!sheet.lossy_utf8);
    assert_eq!(sheet.legacy_encoding, Some("GB18030"));
    assert_eq!(sheet.title.as_deref(), Some("晴天"));
    assert_eq!(
        sheet.decoding_warning().as_deref(),
        Some("CUE 文件非 UTF-8，已按 GB18030 解码")
    );

    let err = parse_cue_file(&dir.path().join("absent.cue")).expect_err("absent");
    assert!(err.to_string().contains("无法读取 CUE 文件"), "{}", err);

    // parse_cue / parse_cue_bytes remain usable without touching disk.
    let inline = "FILE \"a.flac\" WAVE\n TRACK 01 AUDIO\n  INDEX 01 00:00:00\n";
    let sheet = parse_cue(inline).expect("inline");
    assert_eq!(sheet.tracks[0].start_ms, 0);
    let bytes =
        b"\xEF\xBB\xBFTITLE \"Bom\"\nFILE \"a.flac\" WAVE\n TRACK 01 AUDIO\n  INDEX 01 00:00:00\n";
    let sheet = parse_cue_bytes(bytes).expect("bytes");
    assert_eq!(sheet.title.as_deref(), Some("Bom"));
}
