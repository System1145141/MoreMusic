# Feature parity: EchoMusic 2.3.4-beta.3 + MoeKoe 31-band EQ plugin

Status legend: **done** = implemented and covered by tests; **partial** = implemented with a
documented reduction or limitation; **stored-but-unwired** = config field exists but no
behaviour/UI (hidden in v0.2.1); **not done** = planned in a later milestone or out of scope
(reason given).

Baseline: **EchoMusic 2.3.4-beta.3** (the earlier research snapshot
`docs/research/echomusic-features.md` was taken against 2.3.3-beta.4 and now carries a stale
notice at the top). Milestone plan: `docs/feature-plan.md`. Settings ↔ consumer checklist:
`docs/settings.md`.

## 1. MoeKoe Music "31段均衡器音效插件" v2.1.1

Every row is traceable to a constant table or a test. Full constant provenance lives in
`fixtures/eq/plugin-constants.json` (dumped from the installed extension) and
`docs/research/moekoe-31band-eq-spec.md`.

| Plugin feature | MoreMusic | Evidence |
| --- | --- | --- |
| 31 ISO bands 20 Hz – 20 kHz | done | `mm_core::EQ_FREQUENCIES`; `plugin_parity::band_frequencies_match_the_plugin` |
| Per-band gain −6…+6 step 0.5 | done | `GAIN_MIN/MAX/STEP`, `EqPanel::nudge_gain`, `quantise_gain` |
| Per-band Q 0.1…18 default 1.4 step 0.1 | done | `Q_*`, `quantise_q`, `eq::tests::peaking_band_hits_its_gain_at_center` |
| Channel modes stereo/left/right/independent | done | `ChannelMode`, `eq::tests::independent_mode_uses_separate_gain_sets`, `left_mode_mutes_the_right_channel` |
| Mid/side mode | done | `mid_side_encode_decode_is_transparent_when_flat` |
| Linear phase (4096-tap, rotate 2048, taper, peak compensation) | done | `linear_phase` tests (kernel response, group delay, compensation > 2.0, refused in M/S) |
| Dynamic EQ (FFT 4096, 30 ms glide, per-band) | done | `dynamic_eq` tests (hop 1/30 s, tau, band isolation) |
| 12 dB/oct DC filter | done | `DcFilterSettings`, chain stage 1 |
| TPDF dither + noise shaping, missing block = enabled | done | `dither` tests; `plugin_parity::advanced_defaults_match_the_plugin` |
| True-peak limiter (4x, Hermite soft clip, ceiling) | done | `dynamics::true_peak_*` tests |
| Master limiter (soft knee, −3 dB, 8:1) | done | `dynamics::limiter_clamps_hot_signal` |
| 23 effect sliders with exact formulas | done | `effects::tests::every_effect_maps_at_half_and_full_scale` + per-effect tests |
| Effects relay quirk (any non-default engages the segment) | done | `effects::defaults_are_inactive_and_engage_as_a_relay` |
| 35 built-in presets | done | `plugin_parity::every_plugin_preset_is_present_with_identical_gains` |
| Custom presets (save/apply/rename/delete, duplicate-name error) | done | `presets_store` tests + EQ panel F2–F5 |
| Share code `MEQ:2.0:<lzbase64>`, 10 optional groups | done | `sharecode` 12 tests, all seven Chinese error strings |
| Spectrum 64 log bars + 31-point gain curve | done | `meter` tests, `widgets/spectrum.rs`, `curve_points` |
| Reference profile capture (250 frames) / match (30 frames ±2 bins) | done | `PlayerCommand::{CaptureReference,MatchReference}`, `EqSettings::reference_profile` |
| Plugin disable / EQ bypass | done | `plugin_disabled`, `chain::plugin_disabled_bypasses_the_effects_relay` |

### Documented deviations (all forced by the platform)

1. **Oversampling**: the plugin's WaveShaper 4x tables are replaced by a polyphase half-band
   up/down sampler; shapers stay analytic. Same transfer curve, different interpolation.
2. **Reverb wet path**: fixed 1024-frame block delay on the wet signal (WebAudio convolved
   with a block delay); dry path unaffected.
3. **Linear-phase taper**: source-exact 40-sample taper (`min(64, floor(4096 * 0.01))`); the
   prose spec's "64" was wrong.
4. **Stereo panner**: unity gain at centre (WebAudio), not the mono pan formula in the doc.
5. **Dither**: a single TPDF generator; the plugin double-scales because it builds two.
6. **Q mapping**: linear in Q for the 31 peaking bands (the plugin passes Q through), no
   bilinear warping. Only the low-pass/high-pass nodes (DC filter, surround HP, sub-harmonic LP,
   crossfeed LP, multiband crossover) follow WebAudio's dB rule, `Q_linear = 10^(Q_db/20)`;
   shelves ignore Q. That is what `mm-dsp` implements (`Biquad::set_params` vs
   `Biquad::set_params_webaudio`).

## 2. EchoMusic (baseline 2.3.4-beta.3)

### 2.1 Transport and audio

| EchoMusic | MoreMusic |
| --- | --- |
| Play/pause/seek/next/prev, volume, mute | done — `PlayerCommand` + `mm-audio` queue |
| Speed 0.1–5.0x | done — `Resampler` pitch-following speed: speed is a resampling ratio, so **pitch changes with speed** (like HTML5 `playbackRate`). The Settings row exposes the full 0.1–5.0 range and warns 当前变速会改变音高（v0.3.0 改为保调）. Pitch-preserving time-stretch is not done (planned v0.3.0, M3-01). |
| Repeat off/all/one/shuffle | done — `RepeatMode`, seeded Fisher–Yates |
| Gapless + crossfade | done — preload next decoder, equal-power crossfade |
| Fade on pause/resume/stop | not done — pause/stop pause or flush immediately; only track-to-track crossfade and volume smoothing exist. Short pause/resume/stop ramps are planned v0.3.0 (M3-04). |
| ReplayGain-style normalisation | done — `SetNormalization` + `normalization_gain`, plus `REPLAYGAIN_TRACK_GAIN` / `REPLAYGAIN_ALBUM_GAIN` tags |
| Output device selection | done — cpal enumeration, `--list-devices`, settings row |
| Exclusive/WASAPI mode | partial — `audio.exclusive` is stored and shown, but cpal 0.18 exposes no exclusive flag: `mm-audio/src/device.rs` warns and runs **shared output only**. The row hint states 当前仅共享输出（真独占见 v0.3.0）; true Windows WASAPI exclusive is planned v0.3.0 (M3-02), Linux ALSA v0.6.0 (M6-09). |
| Sleep timer, stop after queue | partial — sleep timer works (`SetSleepTimer`, `enforce_sleep_timer` pauses at deadline, status/player-bar label). `playback.stopAfterQueue` is implemented as a repeat-off guard plus a status-bar marker, not a separate engine stop. |
| Stop after current track | done (v0.2.1) — Settings row 本首结束后停止 (`playback.sleepStopAfterCurrent`) → `PlayerCommand::SetStopAfterCurrent`: the player drops any preloaded next track/crossfade, ends the current track in every repeat mode, emits `Eof` once; the app clears the one-shot, toasts 已在曲末停止, saves config and shows 本首结束后停止 in the status bar. |
| Resume last session/queue | done — `SessionState` + `--no-restore` |

### 2.2 Library and metadata

| EchoMusic | MoreMusic |
| --- | --- |
| Online-only library | local library **plus** online (superset) |
| Playlists CRUD | done — SQLite create/rename/delete and add/remove; the TUI's 自建歌单 screen creates (`n`), adds through the picker (`p`), renames (`F2`), deletes (`d`) and opens a playlist's tracks (`Enter` / double-click) to play, enqueue, remove or reorder them (`J` / `K` move the selected row down / up through `move_playlist_item`) |
| Favorites, play history (cap 1000), ratings | done — `favorites`, `history`, `set_rating`, tabs 收藏/历史 |
| Album/artist grouping | done — library tabs and online detail views |
| Cover art cache | done — content-addressed JPEG q85 cache (`sha1(jpeg)`) on disk plus online cover cache `covers/online-<sha1(url)>.jpg` |
| Embedded lyrics | partial — embedded/sidecar lyrics are read **on demand** from the file through `mm-lyrics` (`find_lyrics`); the scanner does not index them. `library.indexEmbeddedLyrics` is stored-but-unwired and its Settings row is hidden in v0.2.1; scanner indexing is planned v0.3.0 (M3-08). |
| Scan with progress, incremental rescan, folder watch | done — `--scan [DIR...]`, rescan dialog, progress in the player bar, `notify` watcher (the `Scan` screen variant is unused) |
| Backup/restore | partial — `LibraryAction::{ExportBackup,ImportBackup}` (`y` on library lists / Music Library Settings actions) writes/merges a **user-data JSON** backup: playlists, favourites, history, ratings. It does **not** contain settings, library index, cover cache or EQ; `--export-eq` / `--import-eq` are the plugin's 21-key EQ JSON, not a backup. Settings + `library.roots` backup is planned v0.3.0 (M3-09). |
| Tag editing | stored-but-unwired — `library.writeTags` has no consumer and no Settings row; single-file tag editing is planned v0.3.0 (M3-05) and will replace that flag. |

### 2.3 Online (Kugou, same backend as EchoMusic)

| EchoMusic | MoreMusic |
| --- | --- |
| Song search with paging | partial — single-song search with paging (`/v2/search/song`) is done; category search (综合/歌单/专辑/歌手/MV) is not done (v0.4.0, M4-03) |
| Account playlists (我的歌单) | done and verified against a live account in an earlier build — `MusicProvider::user_playlists` (`POST /v7/get_all_list`, router `cloudlist.service.kugou.com`, `total_ver` 979, `type` 2, token + userid in query and body) lists the rows; `playlist(id)` loads their songs from `POST /v4/get_list_all_file_v3` with the account-scoped `listid` (300 per page, every page walked), merging the original public playlist named by `list_create_gid` so an empty or shorter account copy does not hide songs. Shown in the online 我的歌单 tab; `--user-playlists` and `--playlist-songs N` are the headless counterparts |
| Playback URL resolution, quality tiers | done — `/v5/url` candidate walk, 128/320/flac/hires |
| Progressive (start-before-complete) playback | done for mp3/flac/ogg/wav — the decoder reads the growing `.part` file (see [Progressive online playback](#progressive-online-playback)); m4a/mp4/aac stay whole-file |
| Album / playlist / rank browsing | partial — playlists and ranks in the online screen with detail views; album detail exists (`provider.album`, `LoadAlbum`) but there is no album listing source yet, so the 专辑 tab is hidden. Artist pages/album listings are planned v0.4.0 (M4-04) |
| Lyrics LRC + KRC word timing, translation, 简繁 | done — `mm-lyrics`, offset, karaoke highlight; online loading fills in a track whose local copy has no timing (`lyric_for`: rendition hash for online tracks, artist + title + duration match for local ones, KRC preferred over LRC), `<stem>.krc`/`<stem>.lrc` written alongside when `lyrics.saveOnline` is on (never overwriting), `r` re-fetches. Extra lyric features (KRC romanization, OpenCC 5 variants, manual search/multi-version, per-track offset, filter regex, copy/export) are not done (v0.5.0, M5-01…M5-05) |
| Login (phone/QR/QQ/WeChat) | partial — concept-version QR + SMS with lite signing and DPAPI storage are done; QQ/WeChat login and multi-account are not done (v0.6.0, M6-01/M6-02) |
| Personal FM, 评论, MV, 红心同步 | not done — planned v0.4.0 (M4-06/M4-07/M4-08) |
| 一起听, 云盘, 已购, 识曲, 外部歌单导入, 听歌统计 | not done — 云盘/已购 are v0.7 stretch; 一起听/识曲 are backlog; 外部歌单导入 and 听歌统计 are v0.6.0 (M6-04/M6-03) |
| DLNA/AirPlay casting | not done — DLNA cast planned v0.6.0 (M6-07); AirPlay out of scope |

### 2.4 Presentation

| EchoMusic | MoreMusic |
| --- | --- |
| Themes (default/light/…, theme centre) | done — 4 themes + `SwitchTheme` (no marketplace) |
| Desktop/taskbar/mini lyrics | out of scope — TUI has an inline lyrics screen |
| AMLL word-by-word mode | done — karaoke highlight on the lyrics screen (toggle: `lyrics.karaoke`) |
| Global shortcuts | partial / out of scope — only an **in-app** rebindable keymap (`config.toml` `[keys]` + Settings 快捷键 section) exists; no OS-wide global hotkeys are registered (media keys via SMTC/MPRIS are planned v0.6.0) |
| SMTC / media keys | not done — Windows SMTC + Linux MPRIS planned v0.6.0 (M6-05/M6-06) |
| Mouse | done — click sidebar sections/playlists/tools, content tabs and rows (double-click plays), floating windows (focus/drag/close), click the player-bar cover/title for the now-playing page, drag EQ sliders/progress/volume, wheel scrolls; `--no-mouse` and Settings `ui.mouse` toggle capture; see [docs/mouse.md](mouse.md) |
| Plugin market / plugin runtime | out of scope — no Electron plugin host |
| Spectrum visualiser | done — 64 bars from the DSP post-EQ tap |

## 3. Known deviations (docs previously more optimistic than code)

Fixed in v0.2.1 documentation, or recorded here for later milestones:

1. **Speed changes pitch.** The speed multiplier is applied to the resampling ratio
   (`mm-audio/src/resample.rs`); it is not pitch-preserving. Any "不变调变速" wording was
   removed from current docs; v0.3.0 M3-01 will replace it with time-stretching.
2. **No pause/resume/stop fade.** Pause/stop act immediately; only track crossfade and
   volume smoothing exist. Planned v0.3.0 M3-04.
3. **Exclusive mode is shared-only.** `audio.exclusive` warns and falls back to shared
   output (cpal 0.18 has no exclusive flag). Planned Windows WASAPI v0.3.0 M3-02, Linux ALSA
   v0.6.0 M6-09.
4. **Backup scope.** Backups contain user data only (playlists, favourites, history,
   ratings) — not settings, library index, covers or EQ. The earlier Settings dialog text
   ("播放列表与设置会合并") was corrected in v0.2.1; settings backup is v0.3.0 M3-09.
5. **Embedded lyrics are read on demand, not indexed.** `library.indexEmbeddedLyrics` is
   stored-but-unwired; its Settings row was removed in v0.2.1 and wiring is v0.3.0 M3-08.
   `library.writeTags` is stored-but-unwired and has no row; v0.3.0 M3-05 replaces it.
6. **Global shortcuts** in earlier parity meant the in-app keymap, not OS-wide hotkeys.
   Only media keys through SMTC/MPRIS are planned (v0.6.0); arbitrary global chords are out
   of scope.
7. **Stop after queue** (`playback.stopAfterQueue`) is implemented by switching repeat to
   Off plus a status-bar marker, not by a separate engine stop. "Stop after current track"
   (`playback.sleepStopAfterCurrent`) is a real one-shot engine action since v0.2.1.
8. **Settings gaps closed in v0.2.1:** `ui.sort`, `ui.mouse` and `library.extensions` gained
   wired Settings rows; `playback.sleepStopAfterCurrent` gained its row and behaviour;
   Settings now draws the focused row's hint; `ui.startScreen` offers only restorable
   full-page choices (+ `nowplaying`) instead of tool windows; `ui.sort`'s `modified` key
   uses file mtime in both DB and in-memory sorts; Settings Repeat / StopAfterQueue keep
   their mutual exclusion on both edit paths; sleep timer restores/clears with config
   startup and resets; mouse capture re-applies on reset; `audio.volume` remains
   intentionally keys/player-bar controlled; `provider.platform` is a documented
   config-only option; `Config::session` is a documented legacy placeholder (real sessions
   live in `session.json`); the Keys section edits overrides present in `[keys]` (defaults
   live in `DEFAULT_BINDINGS`). See `docs/settings.md`.
9. **Format matrix mismatch.** Default `library.extensions` contains `ape`, `dsf`, `wv`,
   `aiff` while symphonia decode coverage differs; unifying the source of truth is v0.3.0
   M3-03.
10. **Unused/hidden surfaces.** `Screen::Scan` is unused; the online 专辑 tab is hidden
    until an album listing source exists; QQ/WeChat login, multi-account, FM, comments,
    MV and 红心同步 are not implemented (scheduled v0.4.0/v0.6.0).
11. **Live-network claims are historical.** The end-to-end online/login figures in the
    sections below were measured on earlier builds; v0.2.1 Phase 0 did not re-run live
    network checks. Tests marked `ignored` (live-network and 5 000-track perf gate) were
    not run.
12. **Test counts unified.** Earlier README (723 / 238) and parity (819 / 260) numbers
    conflicted; both now report the measured v0.2.1 run below.

## 4. Verification gates (v0.2.1, measured 2026-12-24)

`scripts/check.sh` runs `cargo fmt --all -- --check`,
`cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`:

- `cargo test --workspace`: **865 passed, 0 failed, 2 ignored** (live-network and the
  5 000-track perf gate); **mm-ui alone has 296 unit tests**, including 35 hit-testing tests
  in `mm-ui/src/mouse.rs` (counted 2026-12-24 for v0.2.1).
- `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings`
  exit 0.
- `scripts/smoke.sh` on this headless Linux/WSL host (no system ffmpeg/python and no working
  audio output device): with temporary generation shims for the test media, **selftest, scan
  (indexes 2 files) and the EQ JSON export/import round-trip pass**; the **reference-capture
  step fails with `no reference captured` because there is no usable audio output device
  here** (ffmpeg and a working audio output are required to complete this gate; re-run
  `scripts/smoke.sh` on a machine with audio, Windows being the primary target). The
  device-listing step was not reached. This is an environment limitation, not a claim that
  the gate passed.
- Python changelog check: `python3 scripts/changelog.py check` passes for workspace version
  `0.2.1` (see `CHANGELOG.md`).

## 5. Online playback: quality tiers and trial clip

*Historical verification from an earlier build; not re-run in v0.2.1.*

EchoMusic asks `/v5/url` with album ids and `IsFreePart: 0`, and falls back to `song_url_auth`
(`/tracker/v5/url`) or `/v6/priv_url` for member renditions. MoreMusic signs every request with
the concept-version profile (appid 3116, clientver 11440, lite salt, pid 411, page_id 967177915),
which is what EchoMusic does at runtime. A signed-in session adds `token`/`userid` to every
request and can unlock the higher tiers (not verified against a real member account); a guest walks
the request shapes a signed-out client can use:

1. `album_audio_id` + `album_id`, `IsFreePart=0` (the normal rendition)
2. the same ids with `IsFreePart=1` (the trial rendition)
3. ids zeroed, `IsFreePart=0`
4. ids zeroed, `IsFreePart=1`

The first response with `status=1` and a URL wins. Two consequences are surfaced in the UI:

- `StreamInfo.quality` is derived from the *delivered* container and bitrate
  (`actual_quality()`), so a Hi-Res request that returns a 128 kbps MP3 reports `Standard`.
- When the decoded stream is more than 5 s shorter than the track's advertised duration, the app
  toasts `试听片段（N 秒）· 完整版需要会员` once per track.

Verified end-to-end on an earlier build with `moremusic --play-online 晴天 --seconds 5`
(delivered Standard 128 kbps MP3, 960 116-byte trial clip, 0 underruns, spectrum peak 0.86) and
`--play-online b529ac4852b0262f39e2a3332e3be436` (full 128 kbps rendition, 4 083 257 bytes).
After the layer-profile fix the resolved URL itself carries the concept-version identity
(`ap3116_mi…_pi411_…_pa967177915`), so server-side tier decisions match the official app.

## 6. Progressive online playback

The download thread writes into `<key>.part` and publishes each chunk through a
`mm_audio::StreamProgress` slot; the decoder reads that file through
`GrowableFile` (a `Read + Seek + MediaSource` view that blocks at the end of the
file instead of reporting an early end of stream). Playback therefore starts as
soon as `READY_BYTES` (384 KiB — the FLAC header plus roughly ten seconds of
320 kbps audio) are on disk, instead of after the whole track:

| Piece | Where |
| --- | --- |
| `StreamProgress` / `GrowableFile` / `Decoder::open_stream` / `PlayerHandle::load_stream` | `crates/mm-audio/src/{stream_source.rs,decode.rs,player.rs}` |
| `FetchEvent::Ready`, `READY_BYTES`, format policy, `MOREMUSIC_NO_STREAMING` | `crates/mm-app/src/stream_cache.rs` |
| Start-on-`Ready`, promote path on `Done` without reloading, block seek while buffering | `crates/mm-app/src/app.rs` (`on_stream_ready` / `on_fetch_done` / `buffering`) |

Format policy: mp3, flac, ogg and wav stream. m4a/mp4/aac always download whole,
because MP4 usually keeps its `moov` index at the end of the file. A file smaller
than the threshold announces itself when complete. Seeking while
`is_done() == false` is refused with the toast `缓冲中，暂不能跳转`; once the
download finishes (`finish()` before the rename) `is_seekable()` becomes true and
seeking works normally. `.part` tracks are filtered out of the queue commands so
gapless/crossfade never opens a second reader on a file the downloader owns.

What is **not** verified: first-play latency on a real network. The unit and
integration tests cover the threshold, the one-shot `Ready`, the rename, the
`Done`-without-reload decision and the failure path, but the "sub-second start"
claim needs a real run of `moremusic --play-online <song>` on the user's machine.

## 7. Trial clips (60 seconds)

Some tracks are served as a 60-second excerpt. This is decided by the server from
the account's entitlement, not by the player: a signed-in non-member account
receives `IsFreePart=1` renditions (or a clip from the normal request) for tracks
that need a membership, and there is no client-side way around it — the full
recording is simply not sent.

What the app does about it:

| Behaviour | Where |
| --- | --- |
| Reports it as soon as the stream resolves, before playback starts: `试听片段（N 秒）· 完整版需要会员` | `ProviderEvent::Audition` → `App::on_provider_event` |
| Keeps the same message in the online banner and the status-bar label (`stream_label`) | `app.rs`, `stream_cache::stream_label` |
| Stores an excerpt under its own cache key, so a later full rendition is never served from a 60-second file | `stream_cache::cache_key` (`<key>-trial`) |
| Drops a cached file that is far shorter than the announced duration (200 ms per 4 MB, half-size bar) instead of replaying it | `stream_cache::looks_truncated` |
| `--play-online` prints the excerpt length in its `mode:` line | `main.rs::probe_mode` |

To get the whole recording, play it after signing in to an account that holds the
entitlement (the account screen, `U`); the app re-resolves the stream per play, so
the next attempt asks the server again. Whether a given account is entitled is a
server decision, and it is **not verified** here — no member account was used.

Login (see [docs/login.md](login.md)) uses the same profile: `--login-qr` draws the Kugou
concept-app QR code in the terminal, `--login-status` prints the stored profile and `--logout`
forgets it. Tokens are protected with DPAPI; the TUI exposes the same flow under the account screen
(`U` or the sidebar tool row 账号), including QR refresh, a 60 s SMS countdown and the profile/VIP panel. The
screen is also reachable by mouse.
