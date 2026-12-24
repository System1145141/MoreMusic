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
| Speed 0.1–5.0x | **done (v0.3.0 M3-01)** — pitch-preserving time stretch: `mm-audio::tempo::TempoStretcher` (WSOLA 0.5–2.0×, `rustfft` phase vocoder 0.1–0.5× / 2.0–5.0×, 1.0× bit-exact bypass, 12 ms cross-faded speed/mode changes, flush/latency compensation); `rubato` only converts sample rates. Speed survives seek, repeat-one, pause/resume and device reopen. Evidence: `tempo::tests` (440 Hz peak ±10 Hz and duration ≈ input/speed at 0.5/2.0/5.0×, 0.1× finite, multi-tone, mode switch click, arbitrary chunk sizes), `resample::tests`, `player::tests::speed_change_scales_the_source_resampler` (renamed pitch-preserving assertions), seek/reopen speed tests. Settings range 0.1–5.0×, hint 不变调变速. Not verified: subjective audio quality on real hardware. |
| Repeat off/all/one/shuffle | done — `RepeatMode`, seeded Fisher–Yates |
| Gapless + crossfade | done — preload next decoder, equal-power crossfade |
| Fade on pause/resume/stop | **done (v0.3.0 M3-04)** — built-in 12 ms fades (`FADE_MS`, `FadeEnvelope`, `fade_frames`) in the realtime callback gate for pause/resume/stop/play and new-source/reopen starts; paused silence does not consume the ring or advance `frames_played`, and does not count as underrun. Evidence: `FadeEnvelope` monotonicity/exact-frame/NaN tests, callback fade/pause-resume/non-finite tests; existing crossfade/gapless/stop-after-current tests still pass. |
| ReplayGain-style normalisation | done — `SetNormalization` + `normalization_gain`, plus `REPLAYGAIN_TRACK_GAIN` / `REPLAYGAIN_ALBUM_GAIN` tags |
| Output device selection | done — cpal enumeration, `--list-devices`, settings row |
| Exclusive/WASAPI mode | **done on Windows (v0.3.0 M3-02), platform-limited elsewhere** — new `mm-platform` crate (unsafe isolated to `src/windows.rs`) opens WASAPI exclusive streams with PCM 16/24/32-bit stereo negotiation; busy/unsupported devices fall back to shared with an explicit warning, and the status bar shows `设备 · 独占/共享`. Non-Windows stays shared with a platform notice (Linux ALSA exclusive is v0.6.0 M6-09). Evidence: `mm-platform` pure-logic tests (format candidates, HRESULT classification, PCM encoding), `device::tests` fallback decisions, `cargo check/clippy --target x86_64-pc-windows-gnu`; **not verified on a real Windows audio device**. |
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
| CUE virtual tracks | **done (v0.3.0 M3-06)** — `mm-library::cue` parser (FILE/TRACK/TITLE/PERFORMER/INDEX 00/01/PREGAP/REM/CATALOG/ISRC, multi-FILE, BOM/CRLF, line-number errors, data-track skip); schema **v6** adds `audio_path`/`cue_path`/`segment_start_ms`/`segment_end_ms`; scanner indexes virtual rows under `image#cue=NN`, hides the referenced image single, refreshes/cleans rows on rescan and watcher changes and rejects unsupported image formats with the M3-03 reason. Decoder/Player play only the segment window, seek relative to INDEX 01, stop at the next INDEX 01 and keep preload/gapless; detail pane shows `[CUE start–end]`. Evidence: `cue::tests` + `tests/cue_it.rs` (parser), `tests/cue_library_it.rs` (scan/rescan/watcher/image-removal/unsupported format), `decode::tests::cue_segment_reads_only_its_window_and_seeks_relative`. Limitations: last track `end_ms=None`, `PREGAP` recorded but not rendered as extra silence, non-UTF-8 cue text is lossy. |
| Playlist import M3U/PLS | **done (v0.3.0 M3-07)** — `playlist_import` parses .m3u/.m3u8/.pls (BOM/CRLF, #EXTINF/comments, relative-to-playlist paths, PLS FileN/TitleN/LengthN, Windows separators, duplicates/invalid lines) and `Library::import_playlist_file` creates a uniquely named playlist in one transaction, reusing/ingesting tracks and reporting `added/duplicates/missing`; `i` dialog on library/playlists screens, `--import-playlist FILE` repeatable CLI. Evidence: `playlist_import::tests` (12), `tests/playlist_import_it.rs` (6), fixtures `fixtures/playlists`, keymap dialog/modal tests. Limitation: import only (no export). |
| Format matrix | **done (v0.3.0 M3-03)** — `mm_core::formats::DECODABLE_EXTENSIONS = mp3/flac/m4a/aac/ogg/wav/aiff` is the single source for config defaults, scanner whitelist, Settings validation and decode docs; symphonia `aiff` feature enabled (generated-AIFF decode test); APE/DSF/WV/Opus removed from defaults, filtered at scan time and rejected in Settings with a toast. `docs/formats.md` records decode/scan/progressive matrix. Evidence: `formats::tests`, scanner default/rejection tests, decode AIFF + unplayable-format tests. |
| Cover art cache | done — content-addressed JPEG q85 cache (`sha1(jpeg)`) on disk plus online cover cache `covers/online-<sha1(url)>.jpg` |
| Embedded lyrics | **done (v0.3.0 M3-08)** — schema v5 `track_lyrics` (cascade delete). With `library.indexEmbeddedLyrics` on, scans/watched ingests extract USLT/UNSYNCEDLYRICS (empty row = indexed none), unchanged files are backfilled, the lyrics pipeline reads the cache first via `local_lyric_source` and falls back to on-demand tag reading only when no row exists. Settings row 索引内嵌歌词 is visible and resettable; toggling queues `reindex_embedded_lyrics_async`, off ignores the cache and changed files drop stale rows; tag edits invalidate the row. Evidence: `lyrics_index::tests` (empty marker, flag-off stale drop, real MP3 lyrics tag edit→refresh→rescan, reindex/clear), schema v4→v5 migration test. |
| Scan with progress, incremental rescan, folder watch | done — `--scan [DIR...]`, rescan dialog, progress in the player bar, `notify` watcher (the `Scan` screen variant is unused) |
| Backup/restore | **done (v0.3.0 M3-09)** — backup `schemaVersion 2`: scrubbed settings (`mm_core::config_export`: session/cookie/proxy/audio device excluded), `libraryRoots` and user data (playlists, favourites, history, ratings); no library index/cover cache/EQ. v1 backups still import (user data only); restore keeps merge semantics in a transaction with rollback tests; the app applies restored settings (machine/secret fields preserved) and non-empty roots, reapplies/saves config and reports counts. `--export-eq`/`--import-eq` remain the plugin EQ JSON. Evidence: `config_export::tests`, `backup::tests` incl. `failed_import_rolls_back_every_change`, `tests/backup_it.rs`, UI copy and app wiring. |
| Tag editing | **done (v0.3.0 M3-05)** — `E` on a local track opens the tag editor modal (标题/歌手/专辑/专辑艺术家/音轨号/年份/流派/封面/内嵌歌词; keyboard + mouse hit targets). MP3/FLAC/M4A/OGG write back through lofty via temp file + atomic replace (`.bak` rollback path on Windows); read-only/corrupt/DB-failure leave original bytes intact; covers validated ≤8 MB / ≤8192 px and re-encoded into the JPEG cache; DB/FTS/CJK/albums/artists and view copies refresh. `Library::edit_track_tags` + `LibraryHandle::edit_track_tags`; tests `tags::tests` (4 format round-trips, cover replace/remove, rollback), `tests/tags_it.rs`, `widgets/tag_editor::tests`, keymap/mouse modal tests. LIMITATION: single file only (no batch), CUE virtual tracks and remote tracks rejected, cover source PNG/JPEG; `library.writeTags` removed (old key ignored with warning). |

### 2.3 Online (Kugou, same backend as EchoMusic)

| EchoMusic | MoreMusic |
| --- | --- |
| Song search with paging | **done (v0.4.0 M4-03)** — categorized online search 综合/单曲/歌单/专辑/歌手/MV with paging (`n`/`p`), clickable category strip and `←`/`→` cycling, header type/page, stale-response sequence guard, and per-type open actions. Single-track search keeps `/v2/search/song`; playlist/album/artist/MV use `/v1/search/special`, `/v1/search/album`, `/v1/search/author`, `/v1/search/mv`. 综合 is a documented degradation: `/v6/search/complex` returns `error_code 152` on guest sessions, so All merges 4 hits per category locally (`merge_all_hits`). Fixtures: `fixtures/kugou/search-*.json`, tests `models::discovery_model_tests`, keymap/mouse category tests. 歌词/译名/有声 categories are backlog |
| Account playlists (我的歌单) | done and verified against a live account in an earlier build — `MusicProvider::user_playlists` (`POST /v7/get_all_list`, router `cloudlist.service.kugou.com`, `total_ver` 979, `type` 2, token + userid in query and body) lists the rows; `playlist(id)` loads their songs from `POST /v4/get_list_all_file_v3` with the account-scoped `listid` (300 per page, every page walked), merging the original public playlist named by `list_create_gid` so an empty or shorter account copy does not hide songs. Shown in the online 我的歌单 tab; `--user-playlists` and `--playlist-songs N` are the headless counterparts |
| Playback URL resolution, quality tiers | done — `/v5/url` candidate walk, 128/320/flac/hires |
| Progressive (start-before-complete) playback | done for mp3/flac/ogg/wav — the decoder reads the growing `.part` file (see [Progressive online playback](#progressive-online-playback)); m4a/mp4/aac stay whole-file |
| Album / playlist / rank / artist browsing | **done (v0.4.0 M4-02/M4-04)** — 探索发现 now has seven sections (排行榜 / 我的歌单 / 推荐 / 每日 / FM / 歌手 / 专辑) with an adaptive 80×24 tab strip plus a Recommend sub-strip; Songs & Playlists keep their existing flows. Artist list `/ocean/v6/singer/list` + detail `/kmr/v3/author` (profile, hot songs `/kmr/v1/audio_group/author`, albums `/kmr/v1/author/albums`, Tab toggles song/album focus) and new-album list `/musicadservice/v1/mobile_newalbum_sp` (POST JSON body — query params fail with 20010) re-enable the 专辑 tab; album detail walks `/v1/album_audio/lite` to `total`. Detail history returns from an album to its artist, loading/empty/error states are shown, and every track can play (whole-list remote context queue), enqueue (`e`), or join 我喜欢 via `h` (decision: heart sync is the only new write op; arbitrary cloud playlist writes and remote tracks in local playlists are not added). Fixtures `artist-*.json`, `albums-new.json`, tests in `models::discovery_model_tests`, `screens::online::tests`, keymap/mouse |
| Lyrics LRC + KRC word timing, translation, 简繁 | done — `mm-lyrics`, offset, karaoke highlight; online loading fills in a track whose local copy has no timing (`lyric_for`: rendition hash for online tracks, artist + title + duration match for local ones, KRC preferred over LRC), `<stem>.krc`/`<stem>.lrc` written alongside when `lyrics.saveOnline` is on (never overwriting), `r` re-fetches. Extra lyric features (KRC romanization, OpenCC 5 variants, manual search/multi-version, per-track offset, filter regex, copy/export) are not done (v0.5.0, M5-01…M5-05) |
| Login (phone/QR/QQ/WeChat) | partial — concept-version QR + SMS with lite signing and DPAPI storage are done; QQ/WeChat login and multi-account are not done (v0.6.0, M6-01/M6-02) |
| Recommended / daily | **done (v0.4.0 M4-05)** — 推荐 tab sub-strip 推荐歌单 `/v2/special_recommend` / 推荐歌曲 `/musicadservice/container/v1/newsong_publish`; 每日 tab `/everyday_song_recommend`. All three work in guest mode (verified live), show loading/empty/error states, play via remote context queue, and refresh with `r`; fixtures `recommend-*.json`, `daily-songs.json`. If an endpoint needs login or fails, the error is surfaced instead of silently degrading |
| Personal FM | **done (v0.4.0 M4-06)** — `/v2/personal_recommend` play/click_red/cancel_red/garbage with platform-salted signParamsKey; pure `mm-app::fm::FmState` saves the ordinary queue, buffers tracks, rejects empty responses, keeps the session on error, restores the saved queue paused on exit, and never writes FM tracks into that queue. Keys: Enter/r start, n next, h like (heart + FM feedback), x trash (feedback + next), Esc exit in FM tab; Eof auto-advances; failures stay in FM with a message. Fixtures `personal-fm.json`; tests in `fm::tests` and keymap |
| Comments (read-only) and MV metadata/external link | **done (v0.4.0 M4-07, Nice delivered)** — comments modal (`c`) hot `/mcomment/v1/cmtlist` and newest `/r/v1/rank/newest`, floor replies via `childrenid = special_child_id`, paging, sort toggle, copy text via OSC52, mouse/keyboard rows, no write actions. MV modal (`v`) lists `/kmr/v1/audio/mv` MVs, loads `/v1/video` metadata, copies or opens `https://www.kugou.com/mv/{id}.html` via configurable `provider.mvOpener` (default xdg-open/open/cmd start), falls back to copying the link when opening fails; terminal never plays video. Fixtures `comments-*.json`, `mvs-for-song.json`, `mv-detail.json`; tests in `models::discovery_model_tests`, `widgets::online_modal`, keymap/mouse, and `external_opener_command_supports_templates_and_platform_default` |
| Online heart sync (我喜欢 write) | **done (v0.4.0 M4-08; live write not verified with a real account)** — `h` on online tracks optimistically toggles the heart and calls `/cloudlist.service/v6/add_song` or `/v4/delete_songs` against the account's 我喜欢 list (located via `is_def=2` or exact name 我喜欢/我喜歡; `CloudPlaylistRef.listid`). Pending guard, login prompt, failure rollback and success refresh of 我最喜爱 are unit-tested (`apply_like_result`, keymap tests); local favourite `f` remains local-only and unchanged. Request bodies are covered by `like_request_bodies_match_the_cloudlist_contract`; `like-success.json` models the client-contract success envelope. Note: only request shape/signature and failure paths were exercised live — no real logged-in account was available |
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

## 3. Known deviations and resolutions (v0.3.0)

Resolved in v0.3.0 (kept for traceability):

1. **Speed changes pitch → resolved (M3-01).** Speed is now a separate time stretch before
   sample-rate conversion (`mm-audio/src/tempo.rs`); pitch is preserved. Old
   "变速会改变音高" copy was replaced by "不变调变速".
2. **No pause/resume/stop fade → resolved (M3-04).** Built-in 12 ms fades in the callback
   gate (`FADE_MS`, `FadeEnvelope`).
3. **Exclusive mode shared-only → resolved on Windows (M3-02).** `mm-platform` opens WASAPI
   exclusive with format negotiation and explicit shared fallback; non-Windows stays shared
   with a platform notice (Linux ALSA v0.6.0 M6-09). Not verified on Windows hardware yet.
4. **Backup scope → resolved (M3-09).** Backup schema v2 contains scrubbed settings +
   `libraryRoots` + user data; v1 imports still work. Still excluded: library index, cover
   cache, EQ state, session/window layout, login/cookie/proxy/audio device.
5. **Embedded lyrics on demand → resolved (M3-08).** Schema v5 `track_lyrics`; scanner
   extracts/backfills, pipeline reads cache first, setting row visible. `library.writeTags`
   removed in favour of the tag editor (M3-05).
6. **Format matrix mismatch → resolved (M3-03).** `mm_core::formats` is the single source;
   APE/DSF/WV/Opus rejected; AIFF enabled; `docs/formats.md` records the matrix.

Still open / limitations:

7. **Global shortcuts** in earlier parity meant the in-app keymap, not OS-wide hotkeys.
   Only media keys through SMTC/MPRIS are planned (v0.6.0); arbitrary global chords are out
   of scope.
8. **Stop after queue** (`playback.stopAfterQueue`) is implemented by switching repeat to
   Off plus a status-bar marker, not by a separate engine stop. "Stop after current track"
   (`playback.sleepStopAfterCurrent`) is a real one-shot engine action since v0.2.1.
9. **Settings/controls caveats:** `audio.volume` remains intentionally keys/player-bar
   controlled; `provider.platform` is a documented config-only option; `Config::session` is
   a documented legacy placeholder (real sessions live in `session.json`); the Keys section
   edits overrides present in `[keys]` (defaults live in `DEFAULT_BINDINGS`); a backup v2
   restore preserves the current session/cookie/proxy/audio device and leaves non-empty
   roots only when the backup supplied roots. See `docs/settings.md`.
10. **CUE limitations (M3-06):** `PREGAP` is parsed/recorded but not rendered as extra
    silence; non-UTF-8 CUE text is decoded lossily; `end_ms` of a track stops at the next
    track's INDEX 01 (includes that track's INDEX 00 gap); CUE virtual tracks cannot be
    tag-edited from the UI (edit the image or the sheet); last track `end_ms = None`.
11. **Tag editor limits (M3-05):** single file only (no batch/rename), MP3/FLAC/M4A/OGG
    only, PNG/JPEG covers ≤8 MB / ≤8192 px, CUE virtual/online tracks rejected; Windows
    `.bak` rollback branch is cfg-compiled only (not run on this Linux host).
12. **Audio verification limits:** WSOLA/phase-vocoder quality is verified by synthetic
    sine/multi-tone spectra, duration and discontinuity tests only (no subjective listening
    on real hardware in this environment); WASAPI exclusive is cross-type-checked for
    `x86_64-pc-windows-gnu` + Linux stub/pure-logic tests, not run on Windows hardware.
13. **Remaining hidden / future surfaces (v0.4.0).** `Screen::Scan` is unused. The 专辑 tab is
    now enabled with a real new-album source. QQ/WeChat login, multi-account, external
    playlist import, listening statistics, SMTC/MPRIS, DLNA, update check and Linux ALSA
    exclusive remain scheduled for v0.6.0.
14. **Live-network claims.** Guest online endpoints added in v0.4.0 were verified live on
    2026-12-24 via ignored tests (`live_discovery_and_comments_smoke`,
    `live_personal_fm_smoke`); `live_search_and_stream_smoke` is also ignored. Logged-in
    red-heart writes and FM feedback success responses were NOT verified against a real
    account. Earlier playback/login figures remain historical; the 5 000-track perf gate
    and live tests are not part of the default run.
15. **v0.4.0 online limitations.** 综合搜索 degrades to merging five category endpoints
    because `/v6/search/complex` returns `error_code 152` for guests; newest comments use
    the upstream http comment-service host; online tracks join playlists only through
    heart sync into 我喜欢 (no arbitrary cloud playlist writes, no remote tracks in local
    playlists); FM feedback and red-heart failures keep/rollback UI state but their
    logged-in success shape is contract-modelled rather than recorded from a live account.
16. **Test counts unified.** README/parity report the measured v0.4.0 run below.

## 4. Verification gates (v0.4.0, measured 2026-12-24)

`scripts/check.sh` runs `cargo fmt --all -- --check`,
`cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`:

- `cargo test --workspace`: **1046 passed, 0 failed, 4 ignored** (3 live-network tests in
  mm-provider and the 5 000-track perf gate); **mm-ui alone has 327 unit tests**, including
  **41 hit-testing tests** in `mm-ui/src/mouse.rs`. Per crate/lib: mm-app 81, mm-audio 93,
  mm-core 53 unit + 5 integration, mm-dsp 118, mm-library 90 unit + 53 integration + 2
  doctests, mm-lyrics 61, mm-platform 11, mm-provider 144 (3 ignored), mm-secret 3, mm-ui
  327 (1046 passed + 4 ignored including doctests; counted 2026-12-24 for v0.4.0).
- `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings`
  exit 0.
- Windows cross-check was **not re-run for v0.4.0**: this environment lacks
  `x86_64-w64-mingw32-gcc`, so cc-rs fails before Rust type-checking. The v0.3.0 WASAPI check
  above remains historical; v0.4.0 changes are pure Rust (the only target-specific branch is
  the Windows default opener in `external_opener_command`, unit-tested via template/default
  shapes) and Linux build/clippy/test are green.
- `scripts/smoke.sh` on this headless Linux/WSL host (no system ffmpeg or `python` alias; no
  physical sound card) re-run for v0.4.0 with temporary shims (`ffmpeg` generating the 14 s
  WAV / 6 s FLAC via Python `wave` + `flac`, and `python` → `python3`): **every step passed**
  — selftest, scan (indexes 2 files), EQ JSON export/import round-trip, `--list-devices`
  (ALSA host lists virtual devices) and reference capture (`captured 1024 bins at 48000 Hz`,
  profile written to `eq.json`), ending with `smoke test ok`. The shims are NOT part of the
  repository; re-run `scripts/smoke.sh` with real ffmpeg/python on Windows with audio as the
  release hand-check. On this headless host the reference-capture step was intermittent (one
  re-run ended with `no reference captured`, an immediate re-run passed), so `scripts/smoke.sh`
  was recorded as passing after a clean retry.
- Python changelog check: `python3 scripts/changelog.py check` passes for workspace version
  `0.4.0` and `python3 scripts/changelog.py notes v0.4.0` prints the release notes (see
  `CHANGELOG.md`).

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
