# MoreMusic crate contracts

Frozen interfaces between the nine workspace crates. Everything below is
authoritative: if a change is needed, the lead edits this file first, then the
crate, then everyone rebases.

## Crates and ownership

| crate | owner | responsibility | write scope |
|---|---|---|---|
| `mm-core` | lead | domain types, config, paths, EQ model, presets, message contracts | `crates/mm-core/**` |
| `mm-audio` | audio | cpal output, symphonia decode, resample, queue/transport state machine | `crates/mm-audio/**` |
| `mm-dsp` | dsp | 31-band EQ, 23 effects, dynamic EQ, linear phase, true peak, dither, metering | `crates/mm-dsp/**`, `fixtures/dsp/**` |
| `mm-library` | data | SQLite schema, scanner, playlists, search, backups | `crates/mm-library/**` |
| `mm-lyrics` | data | LRC/KRC parse, word timings, offset, 简繁 conversion, sidecar discovery | `crates/mm-lyrics/**` |
| `mm-provider` | provider | Kugou signed API client implementing `MusicProvider` | `crates/mm-provider/**`, `fixtures/kugou/**` |
| `mm-ui` | ui | ratatui screens, widgets, keymap, theme, spectrum/curve drawing | `crates/mm-ui/**` |
| `mm-app` | lead | wiring, CLI, event loop, persistence, SMTC, pipe, packaging | `crates/mm-app/**` |
| `mm-secret` | lead | DPAPI (current user) secret protection; the only crate allowed to call Win32 | `crates/mm-secret/**` |
| `mm-platform` | audio | Windows WASAPI exclusive output behind a safe API (unsafe isolated to `src/windows.rs`); non-Windows stub | `crates/mm-platform/**` |

Rules: `#![forbid(unsafe_code)]` in every crate except `mm-secret` and
`mm-platform` (added v0.3.0 M3-02; `#![allow(unsafe_code)]` lives next to its
WASAPI call sites in `src/windows.rs` and the crate exposes only safe wrappers); no
`unwrap`/`expect` on non-test paths; no blocking I/O on the audio thread; every
crate keeps `cargo clippy --workspace -- -D warnings` clean.

## Message contracts (mm-core, frozen)

```rust
pub enum PlayerCommand {
    Load(Track), PlayQueue { tracks: Vec<Track>, start: usize },
    Enqueue(Vec<Track>), InsertAt { index: usize, tracks: Vec<Track> },
    RemoveAt(usize), Move { from: usize, to: usize }, ClearQueue, JumpTo(usize),
    Play, Pause, Toggle, Stop, Seek(Duration), SeekBy(i64), Next, Prev,
    SetVolume(f32), SetMuted(bool), SetSpeed(f32),
    SetRepeat(RepeatMode), SetShuffle(bool), SetNormalization(Option<f32>),
    ApplyEq(Box<EqSettings>), SetEqEnabled(bool), CaptureReference, MatchReference,
    SetDevice(Option<String>), SwitchSource(PathBuf), Shutdown,
}

pub enum PlayerEvent {
    State(PlaybackState), Track(Option<Track>),
    Position { position_ms: u64, duration_ms: u64 },
    Queue(Vec<Track>), Volume(f32), Muted(bool), Speed(f32),
    Mode { repeat: RepeatMode, shuffle: bool },
    Eq(Box<EqSettings>), ReferenceCaptured, Spectrum(SpectrumFrame),
    Device(Option<String>), Eof, Warning(String), Error(String),
}
```

Transport: two `crossbeam_channel` endpoints owned by `mm-app`. The player
thread owns decode + DSP + output; the UI thread never blocks on it.

### The audio pipeline contract

`mm-audio` drives `mm-dsp` through this single entry point (implemented by
`mm_dsp::Chain`):

```rust
pub trait DspChain: Send {
    /// Process one interleaved stereo block in place (frames = buf.len() / 2).
    fn process(&mut self, buf: &mut [f32], sample_rate: u32);
    /// Apply a new settings snapshot; must be allocation-free at block rate.
    fn set_settings(&mut self, eq: &EqSettings);
    /// Latest metering snapshot (pre/post magnitudes, peak, RMS, gain reduction).
    fn meters(&self) -> Meters;
    /// Order-sensitive DSP state reset (seek, track change, device change).
    fn reset(&mut self);
    /// Output latency introduced by look-ahead/linear-phase paths, in frames.
    fn latency_frames(&self, sample_rate: u32) -> u32;
}
```

The chain is stereo-only, `f32`, non-interleaved internally. It must be
sample-exact reproducible: same input + same settings => same output, no
floating-point dependence on wall-clock time except explicit smoothing.

### Provider contract

`mm_provider::kugou::KugouProvider` implements `mm_core::provider::MusicProvider`
(search / stream / lyric / album / playlist / user_playlists / ranks / account). All
signing lives in `mm_provider::kugou::signing` with unit tests against captured
fixtures in `fixtures/kugou/`.

An account playlist row carries an opaque id (`cloud:<listid>|...|...`) because
the cloud track endpoint needs the account-scoped `listid` while metadata needs
the collection id; `PlaylistDetail.id` remains the only handle the UI passes back
to `playlist(id)`.

`mm_provider::auth::LoginClient` owns the concept-version login surface:
`qr_ticket()` / `qr_status(key)` (Waiting / Scanned / Confirmed / Expired),
`send_code(mobile)` / `login_code(mobile, code, userid)` and `refresh(auth)` /
`profile(auth)`. It takes the platform profile and device identity from
`mm-core`, so the same signing code serves standard and lite.

### Library contract

```rust
pub struct Library { /* … */ }
impl Library {
    pub fn open(paths: &AppPaths) -> Result<Self>;
    pub fn upsert_track(&mut self, t: &mut Track) -> Result<()>;
    pub fn get_track(&self, id: TrackId) -> Result<Option<Track>>;
    pub fn tracks(&self, q: &TrackQuery) -> Result<Vec<Track>>;
    pub fn count_tracks(&self) -> Result<u64>;
    pub fn scan(&mut self, roots: &[PathBuf], progress: &dyn Fn(ScanProgress)) -> Result<ScanReport>;
    pub fn create_playlist(&mut self, name: &str) -> Result<Playlist>;
    pub fn playlist_tracks(&self, id: i64) -> Result<Vec<Track>>;
    pub fn add_to_playlist(&mut self, id: i64, tracks: &[TrackId]) -> Result<()>;
    pub fn record_play(&mut self, id: TrackId, at: i64) -> Result<()>;
    pub fn history(&self, limit: usize) -> Result<Vec<Track>>;
    pub fn backup_to(&self, dir: &Path) -> Result<PathBuf>;
    pub fn restore_from(&mut self, file: &Path) -> Result<()>;
}
```

### UI contract

`mm-ui` owns no I/O. `mm-app` gives it `AppState` + `Action`:

```rust
pub struct AppState { /* tracks, queue, now_playing, eq, lyrics, screen stack, focus */ }
pub fn render(frame: &mut ratatui::Frame, state: &mut AppState);
pub fn handle_key(state: &mut AppState, key: KeyEvent) -> Vec<Action>;
pub enum Action { Player(PlayerCommand), Library(LibraryAction), Navigate(Screen), Quit, … }
```

## On-disk layout (`%APPDATA%\\MoreMusic`)

`config.toml`, `library.db`, `eq.json`, `eq-presets.json`, `session.json`,
`account.json` (DPAPI-wrapped session, with `account.json.bak`),
`device.json` (guid/mid/mac device identity), `covers/`, `logs/`, `cache/`,
`backups/`.

`eq.json` is byte-compatible with the plugin's `chrome.storage.local.eqSettings`
and `eq-presets.json` with `eqCustomPresets`. `fixtures/eq/plugin-constants.json`
holds the extracted plugin constants used by the golden tests.

## Milestone gates

- **M0** `cargo test --workspace` green, this document committed.
- **M1** three codecs × 1 h playback without xrun; seek < 30 ms; speed 0.1–5×; gapless + crossfade.
- **M2** DSP golden tests (per-band, per-effect, limiter/true-peak/dither, linear phase, dynamic EQ, share code), CPU < 15 % of one core at 48 kHz.
- **M3** 5 000-file scan < 3 min, playlists/history/favorites/search, LRC + KRC word lyrics, backup/restore.
- **M4** Kugou search/stream/lyric/album/playlist/rank, 29 signing unit tests.
- **M5** SMTC, named-pipe single instance, release build, docs, screenshot-driven TUI smoke test.
