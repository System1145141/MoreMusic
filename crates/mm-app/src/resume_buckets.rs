//! Multi-bucket resume logic (M5-08).
//!
//! Each listening context (album, playlist, artist, online equivalents) gets its
//! own resume position instead of one global "last played" slot. Persistence
//! lives in `mm_library::resume` (`Library::get_resume_buckets` /
//! `save_resume_bucket`); this module owns the pure rules:
//!
//! * a bucket is only recorded after **30 s** of real playback in that track,
//! * the saved position is rewound by **5 s** so playback resumes a little
//!   before where the listener stopped,
//! * pausing and seek jumps never count as listening time (wall-clock ticks only
//!   accumulate while `is_playing`),
//! * buckets untouched for **90 days** are pruned,
//! * online contexts carry an `account_scope` so different accounts never share
//!   a bucket,
//! * opening a detail page only *offers* "继续播放"; it never preempts the
//!   current playback or the existing global session restore (`session.json`).

use mm_library::ResumeBucket;
use serde::{Deserialize, Serialize};

/// Minimum real playback (ms) before a bucket may be written.
pub const RESUME_THRESHOLD_MS: u64 = 30_000;
/// Milliseconds rewound from the stop position when saving.
pub const RESUME_REWIND_MS: u64 = 5_000;
/// Days without an update after which a bucket is pruned.
pub const RESUME_MAX_AGE_DAYS: i64 = 90;
/// Maximum synthetic tick delta counted (protects against timer jumps).
const MAX_TICK_MS: i64 = 1_000;

/// Kind of listening context that owns a resume bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResumeContextKind {
    Album,
    Playlist,
    Artist,
    OnlinePlaylist,
    OnlineAlbum,
    OnlineArtist,
}

impl ResumeContextKind {
    /// Stable token used in storage keys.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Album => "album",
            Self::Playlist => "playlist",
            Self::Artist => "artist",
            Self::OnlinePlaylist => "online-playlist",
            Self::OnlineAlbum => "online-album",
            Self::OnlineArtist => "online-artist",
        }
    }

    /// True for contexts that come from the online provider (account scoped).
    #[allow(dead_code)] // part of the context API; exercised by unit tests
    pub const fn is_online(self) -> bool {
        matches!(
            self,
            Self::OnlinePlaylist | Self::OnlineAlbum | Self::OnlineArtist
        )
    }

    /// Chinese label for UI hints.
    #[allow(dead_code)] // part of the context API; used by hints/tests
    pub const fn label(self) -> &'static str {
        match self {
            Self::Album => "专辑",
            Self::Playlist => "歌单",
            Self::Artist => "歌手",
            Self::OnlinePlaylist => "在线歌单",
            Self::OnlineAlbum => "在线专辑",
            Self::OnlineArtist => "在线歌手",
        }
    }
}

/// Identity of one resume bucket.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ResumeContext {
    /// Bucket kind.
    pub kind: ResumeContextKind,
    /// Stable context id (local album/playlist/artist key or online id).
    pub key: String,
    /// Account scope for online contexts (`""` for local/anonymous).
    pub account_scope: String,
}

impl ResumeContext {
    /// Local context (shared across accounts, scope empty).
    pub fn local(kind: ResumeContextKind, key: impl Into<String>) -> Self {
        Self {
            kind,
            key: key.into(),
            account_scope: String::new(),
        }
    }

    /// Online context isolated per account scope (empty scope for guest).
    pub fn online(
        kind: ResumeContextKind,
        key: impl Into<String>,
        account_scope: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            key: key.into(),
            account_scope: account_scope.into(),
        }
    }

    /// Stable storage key used as the bucket map key.
    ///
    /// Percent-escapes `%` and `|` so different (kind, key, scope) triples can
    /// never collide even when keys contain separators.
    pub fn storage_key(&self) -> String {
        format!(
            "resume:v1:{}|{}|{}",
            escape(&self.account_scope),
            self.kind.as_str(),
            escape(&self.key)
        )
    }
}

fn escape(part: &str) -> String {
    let mut out = String::with_capacity(part.len());
    for ch in part.chars() {
        match ch {
            '%' => out.push_str("%25"),
            '|' => out.push_str("%7C"),
            _ => out.push(ch),
        }
    }
    out
}

/// Pure tracker that accumulates real listening time for the current context and
/// emits [`ResumeBucket`] snapshots once the 30 s threshold is reached.
#[derive(Debug, Clone)]
pub struct ResumeTracker {
    threshold_ms: u64,
    rewind_ms: u64,
    context: Option<ResumeContext>,
    display_name: String,
    track_key: String,
    track_index: usize,
    played_ms: u64,
    last_tick_ms: Option<i64>,
    last_playing: bool,
}

impl Default for ResumeTracker {
    fn default() -> Self {
        Self::new(RESUME_THRESHOLD_MS, RESUME_REWIND_MS)
    }
}

impl ResumeTracker {
    /// Create a tracker with explicit threshold/rewind (tests may lower them).
    pub fn new(threshold_ms: u64, rewind_ms: u64) -> Self {
        Self {
            threshold_ms,
            rewind_ms,
            context: None,
            display_name: String::new(),
            track_key: String::new(),
            track_index: 0,
            played_ms: 0,
            last_tick_ms: None,
            last_playing: false,
        }
    }

    /// Start tracking a new track inside a context.
    ///
    /// Calling this for the same context + track keeps the accumulated time? No:
    /// every `begin_track` starts a fresh listening session for that track.
    /// Switching away from a context simply leaves its stored bucket untouched.
    pub fn begin_track(
        &mut self,
        context: ResumeContext,
        display_name: &str,
        track_key: &str,
        track_index: usize,
        now_ms: i64,
    ) {
        self.context = Some(context);
        self.display_name = display_name.to_string();
        self.track_key = track_key.to_string();
        self.track_index = track_index;
        self.played_ms = 0;
        self.last_tick_ms = Some(now_ms);
        // begin_track is called when the track starts playing; the first tick
        // while playing therefore counts the time since this call.
        self.last_playing = true;
    }

    /// Leave the current context (stop tracking; no bucket emitted).
    pub fn clear(&mut self) {
        self.context = None;
        self.display_name.clear();
        self.track_key.clear();
        self.track_index = 0;
        self.played_ms = 0;
        self.last_tick_ms = None;
        self.last_playing = false;
    }

    /// Current accumulated real playback ms for this track.
    #[allow(dead_code)] // observable state used by tests/diagnostics
    pub fn played_ms(&self) -> u64 {
        self.played_ms
    }

    /// True once the threshold has been reached for the current track.
    #[allow(dead_code)] // observable state used by tests/diagnostics
    pub fn reached_threshold(&self) -> bool {
        self.played_ms >= self.threshold_ms && self.context.is_some()
    }

    /// Feed a playback tick.
    ///
    /// `position_ms` is the reported playback position (for the saved position
    /// and UI); `is_playing` is true only while audio is actually advancing.
    /// Wall-clock time between ticks is accumulated only while playing, capped
    /// per call at [`MAX_TICK_MS`] so application sleep/suspend never counts as
    /// listening. Seek jumps change `position_ms` but not the accumulated time.
    ///
    /// Returns a [`ResumeBucket`] snapshot when the threshold has been reached
    /// (every tick after that point, so the app can persist the latest position);
    /// returns `None` before the threshold or without a context.
    pub fn on_tick(
        &mut self,
        now_ms: i64,
        position_ms: u64,
        is_playing: bool,
    ) -> Option<ResumeBucket> {
        let ctx = self.context.as_ref()?;
        if let Some(last) = self.last_tick_ms {
            if is_playing && self.last_playing {
                let delta = (now_ms - last).clamp(0, MAX_TICK_MS) as u64;
                self.played_ms = self.played_ms.saturating_add(delta);
            } else if is_playing && !self.last_playing {
                // First playing tick after a pause: start counting from now.
            }
        }
        self.last_tick_ms = Some(now_ms);
        self.last_playing = is_playing;
        if self.played_ms < self.threshold_ms {
            return None;
        }
        let saved_position = position_ms.saturating_sub(self.rewind_ms);
        Some(ResumeBucket {
            context_key: ctx.storage_key(),
            display_name: self.display_name.clone(),
            track_id_or_key: self.track_key.clone(),
            track_index_in_context: self.track_index,
            position_ms: saved_position,
            updated_at: now_ms.div_euclid(1000),
            account_scope: ctx.account_scope.clone(),
        })
    }

    /// Look up a saved bucket for a context among persisted buckets.
    pub fn find_bucket<'a>(
        buckets: &'a [ResumeBucket],
        context: &ResumeContext,
    ) -> Option<&'a ResumeBucket> {
        let key = context.storage_key();
        buckets.iter().find(|b| b.context_key == key)
    }

    /// Keys of buckets older than `max_age_days` relative to `now_secs`.
    pub fn expired_keys(buckets: &[ResumeBucket], now_secs: i64, max_age_days: i64) -> Vec<String> {
        let max_age = max_age_days.saturating_mul(86_400);
        buckets
            .iter()
            .filter(|b| now_secs.saturating_sub(b.updated_at) > max_age)
            .map(|b| b.context_key.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mm_core::{AppPaths, Config};
    use mm_library::Library;

    fn ctx() -> ResumeContext {
        ResumeContext::local(ResumeContextKind::Album, "album:42")
    }

    fn test_lib() -> (tempfile::TempDir, Library) {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::at(dir.path());
        let lib = Library::open_in_memory(paths).expect("library");
        (dir, lib)
    }

    #[test]
    fn threshold_is_thirty_seconds_and_rewinds_five_seconds() {
        let mut t = ResumeTracker::default();
        t.begin_track(ctx(), "测试专辑", "track-1", 3, 0);
        // 29.999 s in 1s ticks: not yet recorded.
        for i in 1..=30 {
            let now = i * 1_000;
            let bucket = t.on_tick(now, 40_000 + i as u64 * 1_000, true);
            if i < 30 {
                assert!(bucket.is_none(), "must not record before 30 s (tick {i})");
            } else {
                let b = bucket.expect("30 s reached");
                assert_eq!(b.context_key, ctx().storage_key());
                assert_eq!(b.display_name, "测试专辑");
                assert_eq!(b.track_id_or_key, "track-1");
                assert_eq!(b.track_index_in_context, 3);
                // Position at tick 30 = 70_000 -> rewind 5_000 = 65_000.
                assert_eq!(b.position_ms, 65_000);
                assert_eq!(b.updated_at, 30);
                assert_eq!(b.account_scope, "");
            }
        }
        // A position under 5 s rewinds to zero, never negative.
        let mut t = ResumeTracker::default();
        t.begin_track(ctx(), "x", "k", 0, 0);
        let mut bucket = None;
        for i in 1..=30 {
            bucket = t.on_tick(i * 1_000, 3_000, true);
        }
        assert_eq!(bucket.expect("recorded").position_ms, 0);
    }

    #[test]
    fn pause_time_and_seeks_do_not_count_as_listening() {
        let mut t = ResumeTracker::default();
        t.begin_track(ctx(), "a", "k", 0, 0);
        // 10 s of ticks with is_playing = false: paused time counts zero.
        for i in 1..=10 {
            assert!(t.on_tick(i * 1_000, 0, false).is_none());
        }
        assert_eq!(t.played_ms(), 0);
        // Resuming at 11 s: the paused interval 10s..11s is not counted; the
        // 9 following playing seconds are.
        for i in 11..=20 {
            assert!(t.on_tick(i * 1_000, 10_000, true).is_none());
        }
        assert_eq!(t.played_ms(), 9_000);
        // A seek jump (position jumps to 180_000) with only 1 s elapsed adds 1 s,
        // not the 170 s jump.
        let _ = t.on_tick(21_000, 180_000, true);
        assert_eq!(t.played_ms(), 10_000);
        // A long wall-clock gap (app suspend) is capped at MAX_TICK_MS (1 s).
        let _ = t.on_tick(600_000, 180_000, true);
        assert_eq!(t.played_ms(), 11_000);
        assert!(!t.reached_threshold());
    }

    #[test]
    fn same_song_in_different_contexts_keeps_independent_buckets() {
        let mut albums = ResumeTracker::default();
        albums.begin_track(ctx(), "专辑 A", "track-1", 1, 0);
        let mut bucket = None;
        for i in 1..=30 {
            bucket = albums.on_tick(i * 1_000, 100_000 + (i as u64) * 1_000, true);
        }
        let album_bucket = bucket.expect("album bucket");

        let mut playlist = ResumeTracker::default();
        playlist.begin_track(
            ResumeContext::local(ResumeContextKind::Playlist, "playlist:7"),
            "歌单 B",
            "track-1",
            2,
            0,
        );
        let mut bucket = None;
        for i in 1..=30 {
            bucket = playlist.on_tick(i * 1_000, 20_000 + (i as u64) * 1_000, true);
        }
        let playlist_bucket = bucket.expect("playlist bucket");

        assert_ne!(album_bucket.context_key, playlist_bucket.context_key);
        assert_eq!(album_bucket.position_ms, 125_000);
        assert_eq!(playlist_bucket.position_ms, 45_000);
        assert_eq!(album_bucket.track_index_in_context, 1);
        assert_eq!(playlist_bucket.track_index_in_context, 2);

        // Persist both through Library and read them back independently.
        let (_dir, mut lib) = test_lib();
        lib.save_resume_bucket(&album_bucket).expect("save album");
        lib.save_resume_bucket(&playlist_bucket)
            .expect("save playlist");
        let all = lib.get_resume_buckets().expect("buckets");
        assert_eq!(all.len(), 2);
        let found_album = ResumeTracker::find_bucket(&all, &ctx()).expect("album lookup");
        assert_eq!(found_album.position_ms, 125_000);
        let pl_ctx = ResumeContext::local(ResumeContextKind::Playlist, "playlist:7");
        let found_pl = ResumeTracker::find_bucket(&all, &pl_ctx).expect("playlist lookup");
        assert_eq!(found_pl.position_ms, 45_000);
        // A third context with no bucket has no hint (never auto-preempts).
        let artist_ctx = ResumeContext::local(ResumeContextKind::Artist, "artist:9");
        assert!(ResumeTracker::find_bucket(&all, &artist_ctx).is_none());
    }

    #[test]
    fn online_contexts_are_isolated_by_account_scope() {
        let acc_a = ResumeContext::online(ResumeContextKind::OnlineAlbum, "123", "uid:111");
        let acc_b = ResumeContext::online(ResumeContextKind::OnlineAlbum, "123", "uid:222");
        let guest = ResumeContext::online(ResumeContextKind::OnlineAlbum, "123", "");
        assert_ne!(acc_a.storage_key(), acc_b.storage_key());
        assert_ne!(acc_a.storage_key(), guest.storage_key());
        assert!(
            acc_a
                .storage_key()
                .starts_with("resume:v1:uid:111|online-album|123")
        );
        assert!(ResumeContextKind::OnlineAlbum.is_online());
        assert!(!ResumeContextKind::Album.is_online());
        // Separator characters in keys/scopes never collide.
        let weird1 = ResumeContext::local(ResumeContextKind::Playlist, "a|b");
        let weird2 = ResumeContext::local(ResumeContextKind::Playlist, "a");
        assert_ne!(weird1.storage_key(), weird2.storage_key());
        let scope1 = ResumeContext::online(ResumeContextKind::OnlineArtist, "k", "x|y");
        let scope2 = ResumeContext::online(ResumeContextKind::OnlineArtist, "y|k", "x");
        assert_ne!(scope1.storage_key(), scope2.storage_key());
    }

    #[test]
    fn expired_buckets_are_pruned_after_ninety_days() {
        let now = 1_800_000_000i64;
        let day = 86_400i64;
        let fresh = ResumeBucket {
            context_key: "fresh".into(),
            updated_at: now - 10 * day,
            ..Default::default()
        };
        let edge = ResumeBucket {
            context_key: "edge".into(),
            updated_at: now - 90 * day,
            ..Default::default()
        };
        let stale = ResumeBucket {
            context_key: "stale".into(),
            updated_at: now - 91 * day,
            ..Default::default()
        };
        let buckets = vec![fresh.clone(), edge.clone(), stale.clone()];
        let expired = ResumeTracker::expired_keys(&buckets, now, RESUME_MAX_AGE_DAYS);
        assert_eq!(expired, vec!["stale".to_string()]);
        let (_dir, mut lib) = test_lib();
        for b in &buckets {
            lib.save_resume_bucket(b).expect("save");
        }
        for key in expired {
            lib.delete_resume_bucket(&key).expect("delete");
        }
        let remaining = lib.get_resume_buckets().expect("remaining");
        assert_eq!(remaining.len(), 2);
        assert!(remaining.iter().all(|b| b.context_key != "stale"));
    }

    #[test]
    fn local_buckets_survive_and_corrupt_storage_falls_back() {
        let (_dir, mut lib) = test_lib();
        // Corrupt the kv store entry directly: reads must fall back to empty.
        lib.kv_set(mm_library::RESUME_BUCKETS_KV_KEY, "{not json")
            .expect("write garbage");
        assert!(lib.get_resume_buckets().expect("fallback").is_empty());
        let b = ResumeBucket {
            context_key: ctx().storage_key(),
            display_name: "专辑".into(),
            track_id_or_key: "1".into(),
            track_index_in_context: 0,
            position_ms: 42_000,
            updated_at: 100,
            account_scope: String::new(),
        };
        lib.save_resume_bucket(&b).expect("save after corruption");
        let all = lib.get_resume_buckets().expect("read");
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].position_ms, 42_000);
        // Deleting a missing bucket is a no-op; existing delete works.
        lib.delete_resume_bucket("nope").expect("noop delete");
        lib.delete_resume_bucket(&ctx().storage_key())
            .expect("delete");
        assert!(lib.get_resume_buckets().expect("empty").is_empty());
        let _ = Config::default();
    }

    #[test]
    fn bucket_map_caps_at_five_hundred_and_evicts_oldest() {
        let (_dir, mut lib) = test_lib();
        for i in 0..510i64 {
            let b = ResumeBucket {
                context_key: format!("k{i:04}"),
                updated_at: 1_000 + i,
                ..Default::default()
            };
            lib.save_resume_bucket(&b).expect("save");
        }
        let all = lib.get_resume_buckets().expect("read");
        assert_eq!(all.len(), mm_library::MAX_RESUME_BUCKETS);
        assert!(all.iter().all(|b| b.context_key != "k0000"));
        assert!(all.iter().any(|b| b.context_key == "k0509"));
    }
}
