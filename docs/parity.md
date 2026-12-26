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
| Gapless + crossfade | done — preload next decoder, equal-power crossfade; **v0.5.0 M5-06** adds a natural transition mode on top (`naturalTransition`, energy-envelope-guided overlap), while gapless remains the default boundary |
| Natural transition (energy envelope) | **done (v0.5.0 M5-06)** — `transition_overlap_ms` priority (natural on: explicit `crossfadeMs` first, else `naturalTransitionMs`; off: `crossfadeMs`; repeat-one/`stopAfterCurrent` still win); `mix_natural_frame` biases the equal-power curve (`t_eff = t + 0.15*max(bias,0)*sin(πt)` over smoothed energy, anchored endpoints, collapses to equal-power for equal energy) and peak-guards each frame (|out|≤1). No BPM/beat analysis. Tests: overlap priority/clamp, frame mixing, dual-tone offline integration (440→660 Hz order, overlap frames, no clipping, track switch), existing gapless/crossfade regressions. |
| Fade on pause/resume/stop | **done (v0.3.0 M3-04; parameterised v0.5.0 M5-06)** — callback `FadeEnvelope` gate for pause/resume/stop/play/new source/reopen; durations now configurable: `audio.pauseFadeMs` (default 12 ms, 0–500, 0 = immediate) for pause/resume/stop, `audio.startFadeMs` (default 12 ms, 0–2000) for start-of-track fade-in. Paused silence does not consume the ring, advance `frames_played` or count underrun. Evidence: `FadeEnvelope` monotonicity/exact-frame/NaN tests, callback configured fade-frame test (`fade_frames_ms`, `callback_uses_pause_and_start_fade_durations`), existing fade/crossfade/stop-after-current tests. |
| Multi-bucket resume | **done (v0.5.0 M5-08; FIX-14)** — per-context album/playlist/artist resume buckets in kv `resume:buckets:v1` (30 s real-playback threshold, 5 s rewind, paused/seek time not counted, 90-day prune, 500-bucket cap, online `account_scope` isolation, corrupt→empty); detail pages show a non-preemptive `↻ 继续播放` hint (bottom overlay) and `Shift+C` resumes from saved index/position; global `session.json` restore unchanged. FIX-14: a saved track missing from the current list sets `missing_track=true`, restarts at index 0 and shows `原曲目已不在列表…` instead of reusing a stale index; empty lists produce no hint; dispatch is mutually exclusive on the open page context (`current_ui_resume_context`/`sync_resume_ui_context`) and hint context is rebuilt when the page changes. Tests: `resume_buckets::tests`, library store tests, app `resume_hint_flags_missing_saved_track_and_clamps_to_list_start`, keymap `detail_pages_offer_continue_playback_with_shift_c`, render hint test. |
| Stream buffering recovery & stall refetch | **done (v0.5.0 M5-07; FIX-01…05)** — `GrowableFile` 10 s configurable stall timeout → `TimedOut` without moving the read cursor; decoder maps it to `MError::Io` and maps unseekable/forward-only errors to a retryable `WouldBlock`; player keeps the source/position, emits `PlayerEvent::StreamStalled` once and resumes exact playback when bytes arrive; `GrowableFile::seek` waits for a growing stream to publish the target offset (bounded by stall timeout) for refetched resume. `StallDetector` + `mm-app::stream_recovery` state machine (3 retries, 500 ms→5 s backoff, `bypass_cache: true`, reset only on real progress, terminal error or auto-next per `autoNextOnStreamError`); provider `stream_fresh` invalidates only its `(id,quality)` URL cache key; app refetches with a new attempt and deferred seek. FIX-01: recovery requests carry a monotonic `request_id` + captured target (key/remote_id/track) and stale answers are dropped without clearing a newer in-flight flag; FIX-02: streaming seek is incremental/non-blocking (`StreamSeeking` + `pump_stream_seek`, `WouldBlock` classified retryable) with exact landing; FIX-03: recovery timeout is checked even while paused/stopped and manual retry exits the error state; FIX-04: crossfade prefetch is non-blocking and distinguishes incoming waiting vs EOF (outgoing/incoming silence contribution) without consuming the outgoing track; FIX-05: deferred seeks are keyed by `(key, attempt)`, passed as the initial seek on `Ready`, consumed on whole-file `Done`, and never leak into the next track. Tests: stall clock logic, GrowableFile nonblocking read/seek + decoder starvation→resume, recovery backoff/retry/auto-next, provider cache isolation, player streaming seek/crossfade/stop-after-queue regressions, app `recovery_result_must_match_request_id_key_and_current_remote`/`pending_seek_is_consumed_only_by_its_key_and_attempt`. |
| ReplayGain-style normalisation | done — `SetNormalization` + `normalization_gain`, plus `REPLAYGAIN_TRACK_GAIN` / `REPLAYGAIN_ALBUM_GAIN` tags |
| Output device selection | done — cpal enumeration, `--list-devices`, settings row |
| Exclusive output mode | **done on Windows (WASAPI M3-02) and Linux (ALSA hw M6-09); shared elsewhere** — Windows `mm-platform` WASAPI exclusive with PCM 16/24/32 negotiation; Linux `mm-platform::alsa` opens physical `hw:` devices directly (S32LE/S24_3LE/S16LE candidates, EBUSY → `Busy` with PulseAudio/PipeWire message, EPIPE `prepare` recovery), listed distinctly; both fall back to shared CPAL with an explicit `fallback_warning` and show `设备 · 独占/共享`. macOS/other stay shared. Evidence: pure logic + fallback tests, `x86_64-pc-windows-gnu` cross-check of mm-platform; **neither Windows WASAPI nor Linux PulseAudio/PipeWire hw grab has been verified on real audio hardware yet**. |
| Sleep timer, stop after queue | **done (v0.5.0 PART-01)** — sleep timer works (`SetSleepTimer`, `enforce_sleep_timer` pauses at deadline, status/player-bar label). `playback.stopAfterQueue` is an **engine-level stop** (`SetStopAfterQueue` → `Queue::stop_after_queue`): playback stops at the end of the current pass in every repeat mode without rewriting the repeat setting (Repeat-One stops after the current track, shuffle stops at the end of the shuffled pass, linear stops at the last entry); manual next/prev still wraps; status-bar marker. Tests: `queue::stop_after_queue_tests`, player `stop_after_queue_*`. |
| Stop after current track | done (v0.2.1) — Settings row 本首结束后停止 (`playback.sleepStopAfterCurrent`) → `PlayerCommand::SetStopAfterCurrent`: the player drops any preloaded next track/crossfade, ends the current track in every repeat mode, emits `Eof` once; the app clears the one-shot, toasts 已在曲末停止, saves config and shows 本首结束后停止 in the status bar. |
| Resume last session/queue | done — `SessionState` + `--no-restore` |

### 2.2 Library and metadata

| EchoMusic | MoreMusic |
| --- | --- |
| Online-only library | local library **plus** online (superset) |
| Playlists CRUD | done — SQLite create/rename/delete and add/remove; the TUI's 自建歌单 screen creates (`n`), adds through the picker (`p`), renames (`F2`), deletes (`d`) and opens a playlist's tracks (`Enter` / double-click) to play, enqueue, remove or reorder them (`J` / `K` move the selected row down / up through `move_playlist_item`) |
| Favorites, play history (cap 1000), ratings | done — `favorites`, `history`, `set_rating`, tabs 收藏/历史 |
| Album/artist grouping | done — library tabs and online detail views |
| CUE virtual tracks | **done (v0.3.0 M3-06)** — `mm-library::cue` parser (FILE/TRACK/TITLE/PERFORMER/INDEX 00/01/PREGAP/REM/CATALOG/ISRC, multi-FILE, BOM/CRLF, line-number errors, data-track skip); schema **v6** adds `audio_path`/`cue_path`/`segment_start_ms`/`segment_end_ms`; scanner indexes virtual rows under `image#cue=NN`, hides the referenced image single, refreshes/cleans rows on rescan and watcher changes and rejects unsupported image formats with the M3-03 reason. Decoder/Player play each segment window from INDEX 01 to the next track's pregap start, seek relative to the virtual track start (pregap start when pregap exists) and keep preload/gapless. **PART-03 resolved in v0.7.0 (schema v7 → v8)**: `segment_pregap_ms` stores `max(PREGAP, INDEX01 - INDEX00)` for non-first audio tracks; `[0, pregap_ms)` emits silence frames before `segment_start_ms` in the decoder clock (speed/fade compatible, seekable into silence), while `segment_end_ms` is `next.start_ms - next_pregap` (or INDEX 00), so gaps belong to the following track rather than the previous one. Evidence: `cue::tests` + `tests/cue_it.rs`, `tests/cue_library_it.rs` (incl. pregap/index00 scan+rescan persistence test), `decode::tests::cue_pregap_emits_silence_then_segment_audio_and_seeks_relative`, schema v7→v8 migration test. Limitations: last track `end_ms=None`, first-track HTOA (audio before the first INDEX 01) is not prepended to track 1 (documented), non-UTF-8 cue text tries GB18030/Shift-JIS and falls back to lossy UTF-8 with a scan warning (`CueSheet::decoding_warning` surfaced in `ScanReport::warnings`); lossless coverage of every legacy encoding is not promised. |
| Playlist import M3U/PLS | **done (v0.3.0 M3-07)** — `playlist_import` parses .m3u/.m3u8/.pls (BOM/CRLF, #EXTINF/comments, relative-to-playlist paths, PLS FileN/TitleN/LengthN, Windows separators, duplicates/invalid lines) and `Library::import_playlist_file` creates a uniquely named playlist in one transaction, reusing/ingesting tracks and reporting `added/duplicates/missing`; `i` dialog on library/playlists screens, `--import-playlist FILE` repeatable CLI. Evidence: `playlist_import::tests` (12), `tests/playlist_import_it.rs` (6), fixtures `fixtures/playlists`, keymap dialog/modal tests. **Export added in v0.7.0 (PART-10)** — `mm-library::playlist_export` writes `.m3u8`/`.m3u` (`#EXTM3U`/`#EXTINF`) or `.pls` (`FileN`/`TitleN`/`LengthN`) with relative-to-output or absolute paths (CUE virtual tracks export their image path); remote rows are skipped and counted in `ExportReport`. TUI `O` on 自建歌单 (dialog path or default `<config>/playlists-export/<name>.m3u8`) and repeatable CLI `--export-playlist NAME_OR_ID FILE`; round-trip import tests and `scripts/smoke.sh` export→import step pass. |
| Format matrix | **done (v0.3.0 M3-03)** — `mm_core::formats::DECODABLE_EXTENSIONS = mp3/flac/m4a/aac/ogg/wav/aiff` is the single source for config defaults, scanner whitelist, Settings validation and decode docs; symphonia `aiff` feature enabled (generated-AIFF decode test); APE/DSF/WV/Opus removed from defaults, filtered at scan time and rejected in Settings with a toast. `docs/formats.md` records decode/scan/progressive matrix. Evidence: `formats::tests`, scanner default/rejection tests, decode AIFF + unplayable-format tests. Legacy rows already indexed by older builds (APE/DSF/WV/Opus) stay in the DB, carry a `⚠` marker in the library list, can be filtered with `x` (tracks tab) and removed from the index only with `X` (`Library::remove_unsupported_from_index`, files untouched), with a one-time startup hint. Online progressive playback (v0.7.0): mp3/flac/ogg/wav/**aiff** stream (AIFF verified by streaming spike test); m4a/mp4/aac download whole (`moov`-at-end rejected by non-seekable `isomp4` at probe time — PART-07 spike recorded). |
| Cover art cache | done — content-addressed JPEG q85 cache (`sha1(jpeg)`) on disk plus online cover cache `covers/online-<sha1(url)>.jpg` |
| Embedded lyrics | **done (v0.3.0 M3-08)** — schema v5 `track_lyrics` (cascade delete). With `library.indexEmbeddedLyrics` on, scans/watched ingests extract USLT/UNSYNCEDLYRICS (empty row = indexed none), unchanged files are backfilled, the lyrics pipeline reads the cache first via `local_lyric_source` and falls back to on-demand tag reading only when no row exists. Settings row 索引内嵌歌词 is visible and resettable; toggling queues `reindex_embedded_lyrics_async`, off ignores the cache and changed files drop stale rows; tag edits invalidate the row. Evidence: `lyrics_index::tests` (empty marker, flag-off stale drop, real MP3 lyrics tag edit→refresh→rescan, reindex/clear), schema v4→v5 migration test. |
| Scan with progress, incremental rescan, folder watch | done — `--scan [DIR...]`, rescan dialog, progress in the player bar, `notify` watcher (the `Scan` screen variant is unused) |
| Backup/restore | **done (v0.3.0 M3-09)** — backup `schemaVersion 2`: scrubbed settings (`mm_core::config_export`: session/cookie/proxy/audio device excluded), `libraryRoots` and user data (playlists, favourites, history, ratings); no library index/cover cache/EQ. v1 backups still import (user data only); restore keeps merge semantics in a transaction with rollback tests; the app applies restored settings (machine/secret fields preserved) and non-empty roots, reapplies/saves config and reports counts. `--export-eq`/`--import-eq` remain the plugin EQ JSON. Evidence: `config_export::tests`, `backup::tests` incl. `failed_import_rolls_back_every_change`, `tests/backup_it.rs`, UI copy and app wiring. |
| Tag editing | **done (v0.3.0 M3-05)** — `E` on a local track opens the tag editor modal (标题/歌手/专辑/专辑艺术家/音轨号/年份/流派/封面/内嵌歌词; keyboard + mouse hit targets). MP3/FLAC/M4A/OGG write back through lofty via temp file + atomic replace (`.bak` rollback path on Windows); read-only/corrupt/DB-failure leave original bytes intact; covers validated ≤8 MB / ≤8192 px and re-encoded into the JPEG cache; DB/FTS/CJK/albums/artists and view copies refresh. `Library::edit_track_tags` + `LibraryHandle::edit_track_tags`; tests `tags::tests` (4 format round-trips, cover replace/remove, rollback), `tests/tags_it.rs`, `widgets/tag_editor::tests`, keymap/mouse modal tests. LIMITATION: single file only (no batch), CUE virtual tracks and remote tracks rejected, cover source PNG/JPEG; `library.writeTags` removed (old key ignored with warning). |

### 2.3 Online (Kugou, same backend as EchoMusic)

| EchoMusic | MoreMusic |
| --- | --- |
| Song search with paging | **done (v0.4.0 M4-03; v0.5.0 PART-05口径修正)** — categorized online search 综合/单曲/歌单/专辑/歌手/MV with paging (`n`/`p`), clickable category strip and `←`/`→` cycling, header type/page, stale-response sequence guard, and per-type open actions. Single-track search keeps `/v2/search/song`; playlist/album/artist/MV use `/v1/search/special`, `/v1/search/album`, `/v1/search/author`, `/v1/search/mv`. 综合 is a documented degradation: `/v6/search/complex` returns `error_code 152` on guest sessions, so All merges the **5 category endpoints, at most 4 hits per category** (`merge_all_hits`, round-robin interleaved in 单曲→歌单→专辑→歌手→MV order, deduped by `(kind,id)` before capping). `CategorySearchPage.total` is the sum of per-category totals with the breakdown in `category_totals`; the merged header shows `各类合计` and `每类最多 4 条`; `has_more` is true when any category reported more pages. Fixtures: `fixtures/kugou/search-*.json`, tests `models::discovery_model_tests` (interleave/dedupe/all-search totals/paging), keymap/mouse category tests. 歌词/译名/有声 categories are backlog; `/v6/search/complex` login-state retry is a separate spike and the merge fallback stays the shipped path |
| Account playlists (我的歌单) | done and verified against a live account in an earlier build — `MusicProvider::user_playlists` (`POST /v7/get_all_list`, router `cloudlist.service.kugou.com`, `total_ver` 979, `type` 2, token + userid in query and body) lists the rows; `playlist(id)` loads their songs from `POST /v4/get_list_all_file_v3` with the account-scoped `listid` (300 per page, every page walked), merging the original public playlist named by `list_create_gid` so an empty or shorter account copy does not hide songs. Shown in the online 我的歌单 tab; `--user-playlists` and `--playlist-songs N` are the headless counterparts |
| Playback URL resolution, quality tiers | done — `/v5/url` candidate walk, 128/320/flac/hires |
| Progressive (start-before-complete) playback | done for mp3/flac/ogg/wav/aiff (AIFF enabled in v0.7.0 after spike passed) — the decoder reads the growing `.part` file (see [Progressive online playback](#progressive-online-playback)); m4a/mp4/aac stay whole-file (verified PART-07 spike: non-seekable Symphonia `isomp4` fails with `missing moov atom` when `moov` follows `mdat`) |
| Album / playlist / rank / artist browsing | **done (v0.4.0 M4-02/M4-04)** — 探索发现 now has seven sections (排行榜 / 我的歌单 / 推荐 / 每日 / FM / 歌手 / 专辑) with an adaptive 80×24 tab strip plus a Recommend sub-strip; Songs & Playlists keep their existing flows. Artist list `/ocean/v6/singer/list` + detail `/kmr/v3/author` (profile, hot songs `/kmr/v1/audio_group/author`, albums `/kmr/v1/author/albums`, Tab toggles song/album focus) and new-album list `/musicadservice/v1/mobile_newalbum_sp` (POST JSON body — query params fail with 20010) re-enable the 专辑 tab; album detail walks `/v1/album_audio/lite` to `total`. Detail history returns from an album to its artist, loading/empty/error states are shown, and every track can play (whole-list remote context queue), enqueue (`e`), or join 我喜欢 via `h` (decision: heart sync is the only new write op; arbitrary cloud playlist writes and remote tracks in local playlists are not added). Fixtures `artist-*.json`, `albums-new.json`, tests in `models::discovery_model_tests`, `screens::online::tests`, keymap/mouse |
| Lyrics LRC + KRC word timing, translation, 简繁 | **done (v0.3.0 base + v0.5.0 M5-01…M5-05; FIX-06/07/10/11)** — LRC/KRC word timing, translation, karaoke highlight, lyric offset, online loading (`lyric_for`: rendition hash for online tracks, artist+title+duration for local, KRC preferred over LRC), `<stem>.krc`/`<stem>.lrc` write-behind when `lyrics.saveOnline` on (never overwriting), `r` re-fetches. **v0.5.0**: KRC `type 0` romanization sub-lines (with `lyrics.showRomanization`, shown on lyrics + merged now-playing + legacy player karaoke), enhanced-LRC word timings/translations, OpenCC six profiles 原文/简体/繁体/异体繁体/台湾正体/香港正体 via `opencc-fmmseg` + upstream reverse-variant dictionaries (derived views keep original), manual lyric search modal (`s`; editable title/artist, candidates with duration delta/format/source, live preview, apply & remember by track identity, Ctrl+R restore auto, Esc close), per-track offset (`lyrics:offset:` kv + `,`/`.`/`0` keys + footer display), filter regex (`lyrics.filterRegex`, validated length≤256, linear-time `regex`), copy current/full (`y`/`Y`, OSC52 with atomic `<root>/clipboard-fallback.txt` fallback) and export `.lrc`/`.txt` (`e`, `lyrics-export/`) plus four lyric colour themes (`lyrics.theme`: theme/high-contrast/warm/mono). FIX-06: lyric line seek/jump uses global + per-track offset; FIX-07: LRC export keeps offset/translation/romanization round-trip; FIX-10: lyric requests carry a generation/seq and the search modal is bound to its track. Tests: `mm-lyrics` KRC/LRC/OpenCC/filter/export tests, `mm-app` lyric_view/pref key/export/OSC52/script parse tests, UI lyrics/theme/modal/keymap tests, library kv preference tests. Limits: live KRC manual search not verified with real network/account (fixtures + ignored live test); LRC export omits word-level timings (standard portable LRC). |
| Login (phone/QR/QQ/WeChat) & multi-account | **implemented (v0.6.0 M6-01/M6-02)** — concept QR + SMS, QQ/WeChat QR openplat exchange, experimental token/Cookie/JSON import (online profile verification before save), `accounts.json` v2 per-account DPAPI with v1 migration backup, saved-account switch/remove and logout 保留账号 vs 删除凭据; account switch replaces provider/fetch channels and resets online caches/FM/resume context while local data and account-scoped resume buckets stay isolated. **Live QQ/WeChat phone scan, openplat exchange and real-account token refresh remain unverified without real accounts**; `docs/login.md` and spike notes record boundaries |
| Recommended / daily | **done (v0.4.0 M4-05)** — 推荐 tab sub-strip 推荐歌单 `/v2/special_recommend` / 推荐歌曲 `/musicadservice/container/v1/newsong_publish`; 每日 tab `/everyday_song_recommend`. All three work in guest mode (verified live), show loading/empty/error states, play via remote context queue, and refresh with `r`; fixtures `recommend-*.json`, `daily-songs.json`. If an endpoint needs login or fails, the error is surfaced instead of silently degrading |
| Personal FM | **done (v0.4.0 M4-06)** — `/v2/personal_recommend` play/click_red/cancel_red/garbage with platform-salted signParamsKey; pure `mm-app::fm::FmState` saves the ordinary queue, buffers tracks, rejects empty responses, keeps the session on error, restores the saved queue paused on exit, and never writes FM tracks into that queue. Keys: Enter/r start, n next, h like (heart + FM feedback), x trash (feedback + next), Esc exit in FM tab; Eof auto-advances; failures stay in FM with a message. Fixtures `personal-fm.json`; tests in `fm::tests` and keymap |
| Comments (read-only) and MV metadata/external link | **done (v0.4.0 M4-07, Nice delivered; v0.5.0 FIX-11/12/PART-06 hardening)** — comments modal (`c`) hot `/mcomment/v1/cmtlist` and newest `/r/v1/rank/newest` (HTTPS host tried first; plaintext HTTP only as a fallback and the modal header then shows `未加密`), floor replies via `childrenid = special_child_id`, paging, sort toggle, copy text via OSC52 (`y`/`c`) with an atomic `<root>/clipboard-fallback.txt` fallback when the terminal rejects OSC52, mouse/keyboard rows, no write actions; HTTP/API failures surface as the modal's error state instead of an empty list. MV modal (`v`) lists `/kmr/v1/audio/mv` MVs, loads `/v1/video` metadata, copies or opens `https://www.kugou.com/mv/{id}.html` via configurable `provider.mvOpener` (templates tokenized without a shell, quotes/backslash supported, http/https only; default `xdg-open`/`open`/`rundll32.exe url.dll,FileProtocolHandler`; opener process monitored for a grace window and failure falls back to copying the link). Fixtures `comments-*.json`, `mvs-for-song.json`, `mv-detail.json`; tests in `models::discovery_model_tests`, `widgets::online_modal`, keymap/mouse, `external_opener_command_*`/`tokenize_opener_template`, `spawn_external_opener_*`, `osc52_copy_always_writes_atomic_fallback_file` |
| Online heart sync (我喜欢 write) | **done (v0.4.0 M4-08; v0.5.0 PART-06 write-ack hardening)** — `h` on online tracks optimistically toggles the heart and calls `/cloudlist.service/v6/add_song` or `/v4/delete_songs` against the account's 我喜欢 list (located via `is_def=2` or exact name 我喜欢/我喜歡; `CloudPlaylistRef.listid`). Pending guard (repeated clicks while in flight are ignored), login prompt, failure rollback and success refresh of 我最喜爱 are unit-tested (`apply_like_result`, keymap tests); local favourite `f` remains local-only and unchanged. Write acknowledgements are validated (`write_ack_error`: non-zero `error_code`/`errcode`, `status` failure, non-empty `error` even with `status:1`, or a missing success marker all become `Err` → rollback), covered by failure fixtures `like-failure.json`/`fm-feedback-failure.json`, a mock HTTP integration test and the env-gated live test `live_like_write_roundtrip_when_account_env_is_set` (`MOREMUSIC_KUGOU_TOKEN` + `MOREMUSIC_KUGOU_USERID`; early-returns when unset, not `#[ignore]`). Request bodies are covered by `like_request_bodies_match_the_cloudlist_contract`; `like-success.json` models the client-contract success envelope. Note: a real logged-in account still needs the release hand-check with the env vars above |
| 听歌统计 | **done (v0.6.0 M6-03)** — schema v7 `listening_daily`/`listening_hours` ledger (account-shared, independent of `tracks`/`history` pruning); `ListeningTracker` counts only playing, non-stalled, advancing intervals and records an effective play once at 30 s audible time; History `Tab` stats dashboard with 7d/all top tracks/artists/albums, 35-day heatmap, 24h clock and `.txt`/`.json` export (`stats-export/`). |
| 外部歌单导入 | **implemented with documented degradations (v0.6.0 M6-04)** — `Shift+I` modal parses NetEase/QQ/Kugou/Kuwo/Qishui public links and `歌名 - 歌手` plain text, scores Kugou candidates conservatively, previews matched/unmatched with progress/cooperative cancel and conflict policy (追加同名 / 自动重命名), commits one SQLite transaction of remote rows (`source=remote`) that stream via provider queue. Spotify/Apple explicitly report 不支持/需要凭据; anti-bot Qishui pages degrade with plain-text guidance. External live share pages are not verified live here (offline fixture tests cover parsers). |
| 云盘（只读） | **implemented (v0.7.0 S7-01)** — `cloud_songs` calls `POST mcloudservice.kugou.com/v1/get_list` (AES-CBC playlist encryption + RSA `p` key exchange, decrypted response parsed into tracks); playback resolves through `/bsstrackercdngz/v2/query_musicclound_url` (`signCloudKey`, pid 20026, `kv_id=file_id`) with stream caching. 「云盘」 tab on 探索发现 supports `n`/`p` paging, Enter context-queue play, `e`/`h`/`c`/`v`/`r` and login-required prompt. Guest tracker signature accepted (returns business `82003` for non-cloud hashes, not `20006` signature error); **real-account cloud list + own-file URL playback still require a logged-in account hand-test**. No upload/delete. |
| 已购单曲/专辑 | **implemented with account hand-test boundary (v0.7.0 S7-02)** — `purchased_songs` (`/openapi/copyright/v1/audio/get_goods`) and `purchased_albums` (`/openapi/v1/copyright/get_album_goods`) read-only lists; 「已购」 tab has `w` sub-strip 单曲/专辑, `n`/`p` paging, Enter context play or album detail. Guest calls require login and surface an explicit auth message (verified unauth error path + contract fixture parser tests); **logged-in success payloads need a real purchasing account to verify live**. |
| 概念版免费听 | **done (v0.7.0 S7-03)** — `free_listen_songs` POSTs `/concepts/v1/ai/recommend_song` with concept identity (`appid=3116`, `clientver=11621`, 6 common query params + lite-salt `k=v` signature, numeric body `source=2`/`apiver=2`). **Verified live in guest mode** (`errcode=0` list, fixture `fixtures/kugou/free-listen.json`) and sample tracks resolved playable URLs through `stream`. 「免费听」 tab pages with `n`/`p` and plays as a remote context queue; delivery quality/audition hints unchanged. |
| 刷歌（首页推荐流） | **done (v0.7.0 S7-04)** — `brush_discover` POSTs `gateway.kugou.com/homediscoverrec/v1/client/home_discover_rec` (`clientver=20809`, `appid=1005`, `support=only_song`, `today_play_num` counter). **Verified live in guest mode** (`errcode=0` items, fixture `brush-discover.json`; `papi.kugou.com` 404s and is not used) and sample tracks resolved playable URLs. 「刷歌」 tab runs an independent session backed by a second `FmState` (saves/restores ordinary queue without polluting it, EOF auto-advances, `n` next, `h` heart sync, Esc restores queue). `x` skips with an explicit toast that no upstream dislike report is sent (no verified public dislike endpoint for this feed). |
| 一起听, 识曲 | not done — backlog (云盘/已购 delivered above as v0.7 read-only stretch) |
| DLNA/AirPlay casting | **DLNA implemented (v0.6.0 M6-07); AirPlay out of scope** — `F6` picker, SSDP discovery, device XML/AVTransport/RenderingControl SOAP control, local token-secured HTTP Range relay (≤2 active tokens), local mute save/restore, volume/seek/queue-next follow and Settings rows. Real LAN renderer hardware hand-test still pending. |

### 2.4 Presentation

| EchoMusic | MoreMusic |
| --- | --- |
| Themes (default/light/…, theme centre) | done — 4 themes + `SwitchTheme` (no marketplace) |
| Desktop/taskbar/mini lyrics | out of scope — TUI has an inline lyrics screen |
| AMLL word-by-word mode | done — karaoke highlight on the lyrics screen (toggle: `lyrics.karaoke`) |
| Global shortcuts | out of scope for arbitrary OS-wide chords — only an **in-app** rebindable keymap exists; OS **media keys** are now handled via Windows SMTC and Linux MPRIS (v0.6.0 M6-05/M6-06), not arbitrary global hotkey registration |
| SMTC / media keys | **implemented (v0.6.0 M6-05/M6-06)** — `mm_platform::SmtcSession` (Windows MTA thread, WinRT buttons/timeline/metadata) and `mm_platform::MprisSession` (`zbus` blocking, non-blocking handlers, cached snapshot + property updates; no D-Bus session → `Ok(None)` graceful degrade; **tested against a real local D-Bus session bus**), with `integration.smtc`/`integration.mpris` Settings toggles. Windows SMTC on a real Windows console still needs hand-test (`GetForCurrentView` fallback). |
| Mouse | done — click sidebar sections/playlists/tools, content tabs and rows (double-click plays), floating windows (focus/drag/close), click the player-bar cover/title for the now-playing page, drag EQ sliders/progress/volume, wheel scrolls; `--no-mouse` and Settings `ui.mouse` toggle capture; see [docs/mouse.md](mouse.md) |
| Plugin market / plugin runtime | out of scope — no Electron plugin host |
| Spectrum visualiser | done — 64 bars from the DSP post-EQ tap |

### 2.5 Spatial effect and external DSP (v0.5.0)

| Feature | MoreMusic | Evidence |
| --- | --- | --- |
| Local IR convolution spatial effect | **done (v0.5.0 M5-09; FIX-09/13)** — pure-Rust WAV/IRS RIFF parser (PCM 16/24/32, float32, extensible fmt, odd padding, unknown chunks; `.irs` WAV container only; mono/stereo/4ch true-stereo; >8 s rejected; linear resample to chain rate), zero-latency hybrid convolver (512-tap direct head + shifted partitioned FFT tail) inserted after loudness maximizer and before the master limiter. Disabled or wet=0 bypasses completely and is bit-exact with the old chain (chain tests + existing 5 plugin parity tests); enabled output stays bounded by the limiter/true-peak/dither tail. Preset import (validate/copy/`-2` collision suffix)/rename/delete (rename/delete move the IR file first; I/O failure keeps the old config entry, missing files are treated as gone), `spatial.*` settings rows and EQ 「空间音效」tab (Tab/mouse, Enter toggle, j/k preset, h/l wet ±5%; digits 4–9 stay screen shortcuts). `apply_spatial_atomic` installs settings+IR together or keeps the previous settings/IR bit-exact; sample-rate changes resample the cached IR and the feeder never reads disk. `SpatialSettings` is on `Config`, separate from `EqSettings`, preserving plugin JSON/share-code compatibility. Tests: `mm-dsp::spatial::tests`/`preset_tests`, `chain::spatial_chain_tests` (4 incl. bit-exact), EQ panel/keymap tests. Not verified: subjective listening on real hardware. |
| External C-ABI DSP provider loader | **done (v0.5.0 M5-10; FIX-08/09/13)** — new `mm-dsp-host` crate is the only workspace crate allowed `unsafe` (unsafe isolated to `loader.rs`/`host.rs`); ABI v1 (`moremusic_dsp_entry_v1` → `MmDspPluginApi` with abi_version/struct_size/info/create/destroy/process/set_parameter/get_parameter/latency_frames/reset); metadata/size/required-fn/UTF-8/max_channels validation; safe `DspHost` (Drop destroys handle before unloading the library, `Send` not `Sync`, process failure disables instance, parameter errors do not poison audio), `inspect_provider`, `scan_providers`, `resolve_provider_path`, C header `moremusic_dsp.h`, `docs/dsp-provider-abi.md`, fixture cdylibs + real-build integration tests (load/params/process/failure disable/reload ×10/scan/resolve/bad ABI/garbage). `DspAdapter` runs external provider before the chain safety tail (built-in EQ/effects bypassed, limiter/true-peak/dither kept), falls back on failure, reports combined latency; `ApplySpatial`/`SetExternalDsp` commands + `AudioChain` hooks; `dsp.*` rows validate via `inspect_provider` before loading; CLI `--list-dsp-providers` / `--inspect-dsp`. FIX-08/09: providers without `FLAG_REPLACES_MAIN_CHAIN` are rejected (`ExternalDspFailed` with reason), old hosts are unloaded when a replacement fails/is rejected, a `process` failure disables the provider and notifies with the matching `request_id` while the current and later blocks stay bit-exact built-in; sample-rate changes reload the host library and resample the spatial IR from cache (no disk IO in the feeder), with reload failure disabling external DSP + `ExternalDspFailed` and a missing cached IR disabling spatial + `SpatialFailed`. Tests: `mm-dsp-host` unit + `tests/loader_it.rs`, app `DspAdapter` tests incl. flags0 fixture/rate reload/bit-exact fallbacks, CLI parse tests. Limits: in-process plugin crash cannot be caught (documented; trusted libraries only); Windows/macOS loading hand-test pending. |

## 3. Known deviations and resolutions (v0.3.0)

Resolved in v0.3.0 (kept for traceability):

1. **Speed changes pitch → resolved (M3-01).** Speed is now a separate time stretch before
   sample-rate conversion (`mm-audio/src/tempo.rs`); pitch is preserved. Old
   "变速会改变音高" copy was replaced by "不变调变速".
2. **No pause/resume/stop fade → resolved (M3-04).** Built-in 12 ms fades in the callback
   gate (`FADE_MS`, `FadeEnvelope`).
3. **Exclusive mode shared-only → resolved on Windows (M3-02) and Linux (M6-09).** `mm-platform`
   opens WASAPI exclusive (Windows) and ALSA `hw` exclusive (Linux) with format negotiation
   and explicit shared fallback; macOS/other stay shared with a platform notice. Neither
   path has been run on a real physical audio device in this environment yet.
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
   Media keys are now integrated via SMTC/MPRIS (v0.6.0); arbitrary global chords remain
   out of scope.
8. **Stop after queue** (`playback.stopAfterQueue`) is an engine-level stop (PART-01,
   `Queue::stop_after_queue`) that stops at the end of the current pass in every repeat
   mode without rewriting the repeat setting. "Stop after current track"
   (`playback.sleepStopAfterCurrent`) is a real one-shot engine action since v0.2.1.
9. **Settings/controls caveats:** `audio.volume` remains intentionally keys/player-bar
   controlled; `provider.platform` is a documented config-only option; `Config::session` was
   removed in v0.7.0 (all sessions live in `session.json`; legacy `config.toml` `[session]`
   tables are ignored by serde); the Keys section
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
13. **v0.6.0 feature wave delivered.** The v0.6.0 items formerly listed as remaining here
    (QQ/WeChat login + token import, multi-account, external playlist import, listening
    statistics, SMTC/MPRIS, DLNA cast, `--check-update` and Linux ALSA hw exclusive) are now
    implemented (see §1/§2 rows and CHANGELOG 0.6.0 for per-item spike degradations and
    hand-test boundaries). `Screen::Scan` was removed earlier (PART-11).
14. **Live-network claims.** Guest online endpoints added in v0.4.0 were verified live on
    2026-12-24 via ignored tests (`live_discovery_and_comments_smoke`,
    `live_personal_fm_smoke`); `live_search_and_stream_smoke` is also ignored. Logged-in
    red-heart writes and FM feedback success responses were NOT verified against a real
    account. Earlier playback/login figures remain historical; the 5 000-track perf gate
    and live tests are not part of the default run.
15. **v0.4.0 online limitations.** 综合搜索 degrades to merging five category endpoints
    because `/v6/search/complex` returns `error_code 152` for guests; newest comments use
    the upstream http comment-service host; ordinary online search/detail rows join
    我喜欢 only through heart sync (no arbitrary cloud playlist writes); the explicit
    M6-04 external playlist import can persist matched remote tracks into local playlists
    as `source=remote` rows (handled by online queue playback); FM feedback and red-heart failures keep/rollback UI state but their
    logged-in success shape is contract-modelled rather than recorded from a live account.
16. **Test counts unified.** README and §4 report the measured v0.6.0 run below.

### v0.5.0 notes

- **OpenCC licensing & size**: `opencc-fmmseg 0.12` (MIT) bundles OpenCC dictionaries
  (Apache-2.0, ~598 KB zstd compressed; several MB RAM after first load). The variant
  profile also embeds upstream `TWVariantsRev` / `TWVariantsRevPhrases` derived from
  BYVoid/OpenCC (Apache-2.0) under `crates/mm-lyrics/data/` with license text. Old static
  hanzi tables remain as a load-failure fallback.
- **Spatial effect bit-exact contract**: `SpatialSettings` lives on `Config`, not in
  `EqSettings`, so plugin-compatible EQ JSON/share codes are unchanged; with spatial
  disabled or wet=0 the chain bypasses the stage completely and matches the pre-v0.5.0
  chain bit-for-bit (tested).
- **External DSP replaces only the main chain**: the enabled provider runs before the
  existing limiter/true-peak/dither safety tail; failure of `process` disables the host and
  falls back to the built-in chain on the next block (configured EQ restored). ABI is
  versioned; `struct_size` must match exactly.
- **Streaming behaviour change**: a stream that stops producing bytes reports `TimedOut`
  after 10 s (previously 60 s) and is recoverable; seeking forward inside an unfinished
  stream now waits for those bytes instead of returning an error (still refuses when the
  download finished shorter than the target).
- **Resume buckets are independent of session restore**: opening a detail page never
  auto-plays; the hint requires `Shift+C` (online detail) / `Shift+C` on an open local
  playlist. Account-scoped online buckets do not leak across users; local buckets are
  shared across accounts by design.

## 4. Verification gates (v0.7.0, measured 2026-12-27)

`scripts/check.sh` runs `cargo fmt --all -- --check`,
`cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`:

- `cargo test --workspace`: **1326 passed, 0 failed, 7 ignored** (6 live-network tests in
  mm-provider and the 5 000-track perf gate; measured 2026-12-27 on Rust **1.100.1**).
  The 2 new `#[ignore]` tests are the v0.7 live spikes (both run manually and passed).
- `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings`
  exit 0 with zero manifest or compiler warnings on Rust 1.100.1 (CI pins 1.101.0).
- `scripts/smoke.sh` **passes headless without ffmpeg** with `python` or `python3`
  (`PYTHON` overridable): selftest, scan, EQ JSON round-trip, playlist `.m3u8` & `.pls`
  export → `.m3u8` re-import round-trip, `--list-devices`; reference capture still runs
  only with `MOREMUSIC_SMOKE_AUDIO=1` on an audio-capable machine.
- `python3 scripts/changelog.py check` passes for `0.7.0`.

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
| `StreamProgress` / `GrowableFile` / `StallDetector` / `Decoder::open_stream` / `PlayerHandle::load_stream` | `crates/mm-audio/src/{stream_source.rs,decode.rs,player.rs}` |
| Recovery state machine (3 retries, 500 ms→5 s backoff, cache-bypass refetch), auto-next policy | `crates/mm-app/src/stream_recovery.rs` |
| `FetchEvent::Ready`, `READY_BYTES`, format policy, `MOREMUSIC_NO_STREAMING`, unique `.part` per attempt | `crates/mm-app/src/stream_cache.rs` |
| Start-on-`Ready`, promote path on `Done` without reloading, blocked UI seek while buffering, `StreamStalled` handling / deferred recovery seek | `crates/mm-app/src/app.rs` (`on_stream_ready` / `on_fetch_done` / `tick_stream_recovery`) |
| `stream_fresh` URL-cache-bypassing resolve + per-`(id,quality)` invalidation | `crates/mm-provider/src/kugou.rs`, `crates/mm-core/src/provider.rs` |

Format policy (v0.7.0): mp3, flac, ogg, wav and aiff stream (AIFF enabled after its
PART-07 spike proved probe/decoding from 12 KB of leading bytes). m4a/mp4/aac download
whole: Symphonia's non-seekable MP4 reader fails `missing moov atom` at `mdat` when
`moov` is at the end (covered by spike test). A file smaller
than the threshold announces itself when complete. Seeking while
`is_done() == false` is refused with the toast `缓冲中，暂不能跳转`; once the
download finishes (`finish()` before the rename) `is_seekable()` becomes true and
seeking works normally. `.part` tracks are filtered out of the queue commands so
gapless/crossfade never opens a second reader on a file the downloader owns.

**v0.5.0 recovery**: a `GrowableFile` that makes no progress for 10 s reports a
recoverable `TimedOut` without moving the read cursor; the player keeps the source and
emits `StreamStalled` instead of failing, resumes exactly when bytes return, and the app
refetches (bypassing the provider URL cache) with exponential backoff; `GrowableFile::seek`
waits for a growing stream to publish a forward target so a refetched resume lands at the
saved position.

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
concept-app QR code

## 8. v0.5.0 remediation status (FIX-01…15 / PART-01…12)

- **P0 fixes landed with regression tests**: FIX-01 recovery request identity; FIX-02
  non-blocking streaming seek/error classification; FIX-03 recovery timeout/manual retry;
  FIX-04 non-blocking crossfade prefetch + waiting/EOF distinction; FIX-05 deferred seek
  keyed by `(key, attempt)`; FIX-06 lyric jump offset stacking; FIX-07 LRC export
  round-trip; FIX-08/09/13 DSP flags/failure receipts/sample-rate reload/spatial atomic
  presets; FIX-10 lyric request generation + modal binding; FIX-11 OSC52 atomic fallback;
  FIX-12 opener template tokenization/validation/grace/Windows rundll32; FIX-14 resume
  missing-track hint/context matching; FIX-15 docs alignment.
- **P1 items in v0.5.x**: PART-01 `stopAfterQueue` engine stop; PART-02 Keys full default
  bindings + conflict validation; PART-04 CUE GB18030/Shift-JIS fallback with scan
  warnings; PART-05 All-search interleave/dedupe/total breakdown/paging; PART-06 write
  ack validation + newest-comments HTTPS-first/plaintext label + env-gated live test;
  PART-07 legacy unsupported-format row marker/filter/one-time hint/index-only cleanup;
  PART-08 Windows tag-edit rollback covered on a real Windows runner; PART-09 CI Windows
  integration steps + headless no-ffmpeg smoke job; PART-11 `audio.volume`/`provider.platform`
  read-only rows and `Screen::Scan` removal; PART-12 backup scope documented with restore
  hint.
- **v0.7.0 closure of earlier deferred items**: PART-03 CUE exact `PREGAP`/`INDEX 00`
  boundaries delivered with schema v8 (`segment_pregap_ms`) and decoder pregap silence;
  PART-07 AIFF progressive enabled after live streaming spike, m4a/mp4/aac kept whole-file
  with a recorded spike test; PART-10 M3U/PLS playlist export delivered (`O` / CLI); the
  legacy `Config::session` placeholder field removed. Remaining limits: `/v6/search/complex`
  login retry = spike; real-account Kugou writes run via `MOREMUSIC_KUGOU_TOKEN` /
  `MOREMUSIC_KUGOU_USERID` in release hand-checks; Windows/macOS DSP loading, real WASAPI
  hardware, spatial listening and smoke reference capture with audio output remain
  hand-test items (CI covers logic/headless paths). in the terminal, `--login-status` prints the stored profile and `--logout`
forgets it. Tokens are protected with DPAPI; the TUI exposes the same flow under the account screen
(`U` or the sidebar tool row 账号), including QR refresh, a 60 s SMS countdown and the profile/VIP panel. The
screen is also reachable by mouse.


## 9. v0.6.0 verification limits & remaining hand-test checklist (2026-12-26, historical)

> See §4 for the v0.7.0 numbers and `CHANGELOG.md` 0.7.0 for newly closed items; items below not mentioned in v0.7.0 still require hardware/real accounts.

- **All automated gates pass locally**: fmt check, clippy `-D warnings` (Rust 1.100.1 and
  1.101.0), 1311 tests (0 failed, 5 ignored on both toolchains), headless `scripts/smoke.sh`,
  `python3 scripts/changelog.py check` / `notes v0.6.0`, and pure-Rust Windows target
  cross-checks for `mm-platform` / `mm-core` / `mm-ui` (`x86_64-pc-windows-gnu`, offline).
- **Cross-link limitation of this Linux sandbox**: full `x86_64-pc-windows-gnu` cross
  check of `mm-app`/`mm-library`/`mm-provider` stops in build scripts because
  `x86_64-w64-mingw32-gcc` is not installed (`ring` and `zstd-sys` C code). CI's native
  `windows-latest` MSVC matrix (pinned Rust 1.101.0, fmt/clippy/test + Windows integration
  steps + release build) is the full Windows build gate.
- **User-reported bug fixed**: `流式播放重试失败：流式重取缺少曲目标识` — root-caused to
  recovery treating promoted `remote_now` as an active growing stream after
  `stream_key`/`pending_remote` were cleared, then requiring those exact fields for the
  refetch key. Active-stream gating, remote-id key/track derivation, local-cache resume
  and stale identity cleanup all carry regression tests (see CHANGELOG `[0.6.0]`).
- **Still not claimed verified (require real accounts, phone apps or hardware)**:
  QQ/WeChat live QR scan + `/v6/login_by_openplat` live response, imported real token
  member tiers, real-account heart-write success and token-refresh server acceptance,
  Windows real-hardware WASAPI exclusive and SMTC system flyout/media buttons, Linux
  PulseAudio/PipeWire real `hw` exclusive grab and audible ALSA DSP/cast playback, real
  LAN DLNA renderer discovery/control/seek/queue-next, and smoke reference capture with
  an audio output device.
- **v0.7.0 closure**: CUE exact `PREGAP`/`INDEX 00` boundary (PART-03), AIFF progressive
  playback (PART-07), M3U/PLS playlist export (PART-10) and legacy `Config::session`
  removal are all delivered in v0.7.0; m4a/mp4/aac progressive playback was spiked and
  intentionally kept whole-file (evidence in `docs/formats.md`). Batch tag editing and
  backup v3 remain optional backlog; 一起听/识曲 stay in `docs/feature-plan.md` §10 backlog.
