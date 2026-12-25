//! Per-track lyric preferences stored in the `kv` table (M5-03, M5-04).
//!
//! Two independent key spaces are used so picking a lyric version and nudging
//! its time offset never overwrite each other:
//! - `lyrics:offset:<track_key>` — per-track offset in milliseconds (±60s cap)
//! - `lyrics:choice:<track_key>` — chosen lyric candidate JSON

use mm_core::{MError, Result, SourceKind, Track};
use serde::{Deserialize, Serialize};

use crate::library::Library;

/// Maximum absolute per-track lyric offset, in milliseconds.
pub const MAX_TRACK_LYRIC_OFFSET_MS: i32 = 60_000;

const OFFSET_KEY_PREFIX: &str = "lyrics:offset:";
const CHOICE_KEY_PREFIX: &str = "lyrics:choice:";

/// A manually chosen lyric candidate remembered for one track identity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LyricChoiceRecord {
    /// Lyric file id on the provider.
    pub id: String,
    /// Download access key paired with `id`.
    pub accesskey: String,
    /// Format token ("krc", "lrc" or the candidate's "krc+lrc" tag).
    pub format: String,
    /// Candidate song title shown in the picker.
    pub title: String,
    /// Candidate artist shown in the picker.
    pub artist: String,
    /// Candidate duration in milliseconds.
    pub duration_ms: u64,
    /// Unix timestamp (seconds) when the choice was saved.
    pub chosen_at: i64,
}

/// Stable lyric identity key for a track (M5-03/M5-04).
///
/// Online tracks key on provider + rendition id/hash; local files key on
/// canonical path plus file size and mtime so replacing a file under the same
/// name gets fresh lyric preferences. CUE virtual tracks keep their synthetic
/// `<image>#cue=NN` path so different cuts of one image never collide.
pub fn lyric_identity_key(track: &Track) -> String {
    if track.source == SourceKind::Remote {
        if let Some(remote_id) = track
            .remote_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let provider = track.provider.as_deref().unwrap_or("online");
            return format!("online:{provider}:{remote_id}");
        }
        if track.id.is_persisted() {
            return format!("online:db:{}", track.id.0);
        }
    }

    if let Some(path) = track.path.as_deref() {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let path_text = canonical.to_string_lossy();
        let meta = std::fs::metadata(path).ok();
        let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let mtime_ns = meta
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        // Include segment start for virtual cuts sharing one synthetic path.
        if track.segment_start_ms > 0 || track.segment_end_ms.is_some() {
            return format!(
                "file:{path_text}:seg{}:{size}:{mtime_ns}",
                track.segment_start_ms
            );
        }
        return format!("file:{path_text}:{size}:{mtime_ns}");
    }

    format!("track:db:{}", track.id.0)
}

impl Library {
    fn offset_kv_key(track_key: &str) -> String {
        format!("{OFFSET_KEY_PREFIX}{track_key}")
    }

    fn choice_kv_key(track_key: &str) -> String {
        format!("{CHOICE_KEY_PREFIX}{track_key}")
    }

    /// Read the per-track lyric offset, or `None` when unset or corrupt.
    pub fn get_track_lyric_offset(&self, track_key: &str) -> Result<Option<i32>> {
        let raw = self.kv_get(&Self::offset_kv_key(track_key))?;
        Ok(raw.and_then(|text| text.trim().parse::<i32>().ok()))
    }

    /// Persist a per-track lyric offset, clamped to ±60 000 ms.
    pub fn set_track_lyric_offset(&mut self, track_key: &str, offset_ms: i32) -> Result<()> {
        let clamped = offset_ms.clamp(-MAX_TRACK_LYRIC_OFFSET_MS, MAX_TRACK_LYRIC_OFFSET_MS);
        self.kv_set(&Self::offset_kv_key(track_key), &clamped.to_string())
    }

    /// Reset a track to having no per-track offset (global offset still applies).
    pub fn clear_track_lyric_offset(&mut self, track_key: &str) -> Result<()> {
        self.kv_delete(&Self::offset_kv_key(track_key))?;
        Ok(())
    }

    /// Read the remembered manual lyric choice, or `None` when unset or corrupt.
    pub fn get_lyric_choice(&self, track_key: &str) -> Result<Option<LyricChoiceRecord>> {
        let Some(raw) = self.kv_get(&Self::choice_kv_key(track_key))? else {
            return Ok(None);
        };
        Ok(serde_json::from_str(&raw).ok())
    }

    /// Remember the lyric candidate manually chosen for `track_key`.
    pub fn set_lyric_choice(&mut self, track_key: &str, choice: &LyricChoiceRecord) -> Result<()> {
        let json = serde_json::to_string(choice)
            .map_err(|err| MError::Config(format!("歌词选择序列化失败: {err}")))?;
        self.kv_set(&Self::choice_kv_key(track_key), &json)
    }

    /// Restore automatic lyric matching for a track; keeps its time offset.
    pub fn clear_lyric_choice(&mut self, track_key: &str) -> Result<()> {
        self.kv_delete(&Self::choice_kv_key(track_key))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mm_core::AppPaths;
    use mm_core::SourceKind as Kind;

    fn lib() -> (tempfile::TempDir, Library) {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::at(dir.path());
        let lib = Library::open_in_memory(paths).expect("library");
        (dir, lib)
    }

    #[test]
    fn offsets_and_choices_use_independent_key_spaces() {
        let (_dir, mut lib) = lib();
        let key = "online:kugou:abc";
        lib.set_track_lyric_offset(key, 1_250).expect("offset");
        let choice = LyricChoiceRecord {
            id: "77".into(),
            accesskey: "ak".into(),
            format: "krc+lrc".into(),
            title: "晴天".into(),
            artist: "周杰伦".into(),
            duration_ms: 269_000,
            chosen_at: 100,
        };
        lib.set_lyric_choice(key, &choice).expect("choice");
        assert_eq!(lib.get_track_lyric_offset(key).expect("read"), Some(1_250));
        assert_eq!(
            lib.get_lyric_choice(key).expect("read"),
            Some(choice.clone())
        );
        // Clearing the choice restores auto matching and keeps the offset.
        lib.clear_lyric_choice(key).expect("clear choice");
        assert!(lib.get_lyric_choice(key).expect("read").is_none());
        assert_eq!(
            lib.get_track_lyric_offset(key).expect("offset kept"),
            Some(1_250)
        );
        // Clearing the offset keeps the choice.
        lib.set_lyric_choice(key, &choice).expect("choice again");
        lib.clear_track_lyric_offset(key).expect("clear offset");
        assert!(lib.get_track_lyric_offset(key).expect("offset").is_none());
        assert!(lib.get_lyric_choice(key).expect("choice kept").is_some());
    }

    #[test]
    fn offset_is_clamped_and_corrupt_values_fall_back_safely() {
        let (_dir, mut lib) = lib();
        lib.set_track_lyric_offset("k", 999_999).expect("set");
        assert_eq!(
            lib.get_track_lyric_offset("k").expect("read"),
            Some(MAX_TRACK_LYRIC_OFFSET_MS)
        );
        lib.set_track_lyric_offset("k", -999_999).expect("set");
        assert_eq!(
            lib.get_track_lyric_offset("k").expect("read"),
            Some(-MAX_TRACK_LYRIC_OFFSET_MS)
        );
        lib.kv_set("lyrics:offset:k", "not-a-number")
            .expect("corrupt offset");
        assert_eq!(lib.get_track_lyric_offset("k").expect("fallback"), None);
        lib.kv_set("lyrics:choice:k", "{broken")
            .expect("corrupt choice");
        assert!(lib.get_lyric_choice("k").expect("fallback").is_none());
    }

    #[test]
    fn different_track_identities_never_share_preferences() {
        let (_dir, mut lib) = lib();
        let mut a = Track::local("/music/a.flac");
        a.id = mm_core::TrackId(1);
        let mut b = Track::local("/music/b.flac");
        b.id = mm_core::TrackId(2);
        let ka = lyric_identity_key(&a);
        let kb = lyric_identity_key(&b);
        assert_ne!(ka, kb);
        assert!(ka.starts_with("file:"));
        lib.set_track_lyric_offset(&ka, 500).expect("a");
        lib.set_track_lyric_offset(&kb, -250).expect("b");
        assert_eq!(lib.get_track_lyric_offset(&ka).expect("a"), Some(500));
        assert_eq!(lib.get_track_lyric_offset(&kb).expect("b"), Some(-250));

        // Online tracks key on provider + rendition id, independent of path.
        let mut remote = Track::local("");
        remote.source = Kind::Remote;
        remote.provider = Some("kugou".into());
        remote.remote_id = Some("HASH123".into());
        assert_eq!(lyric_identity_key(&remote), "online:kugou:HASH123");

        // CUE virtual cuts sharing one image path still get distinct keys.
        let mut cut1 = Track::local("/music/image.flac");
        cut1.segment_start_ms = 0;
        cut1.segment_end_ms = Some(60_000);
        let mut cut2 = cut1.clone();
        cut2.segment_start_ms = 61_000;
        assert_ne!(lyric_identity_key(&cut1), lyric_identity_key(&cut2));
        let _ = Track::default();
    }
}
