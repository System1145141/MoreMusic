# MoreMusic

A terminal (TUI) music player in Rust, built to cover most of **EchoMusic**'s feature set and to
reproduce the **MoeKoe 31-band equalizer plugin** exactly - all 31 bands, all 23 effects, all 35
presets, the share-code format and the plugin's quirks.

![status](https://img.shields.io/badge/status-v0.7.0-brightgreen) ![tests](https://img.shields.io/badge/tests-passing-brightgreen)

## What it does

| Area | Features |
| --- | --- |
| Playback | Local library + Kugou online (mp3/flac/ogg/wav/aiff start playing from the growing cache file once 384 KiB arrived; m4a/mp4/aac still download whole because their index sits at the end; `MOREMUSIC_NO_STREAMING=1` forces the old whole-file behaviour), gapless, equal-power crossfade, **natural transition** (energy-envelope guided overlap, no BPM analysis), **parameterised start/pause fades** (`audio.startFadeMs`/`pauseFadeMs`, 0 = immediate), **pitch-preserving speed 0.1–5.0×** (WSOLA 0.5–2.0×, phase vocoder outside, 1.0× bit-exact bypass; survives seek/loop/reopen/pause), 4 repeat modes (off / all / one / shuffle), shuffle with history, ReplayGain-style normalization (user pre-gain plus track/album gain tags), device selection, **Windows WASAPI exclusive output** with shared fallback and status-bar 独占/共享 label (Linux ALSA `hw` exclusive with shared fallback, M6-09; macOS shared), sleep timer with **engine-level stop-after-queue** (stops at pass end in every repeat mode without rewriting repeat; PART-01) and stop-after-current, **streaming stall recovery** (10 s stall → keeps position + `StreamStalled`, cache-bypassing URL refetch with 3 retries/backoff and request-id identity guard, non-blocking incremental streaming seek, non-blocking crossfade prefetch with waiting/EOF distinction, deferred seeks keyed by `(key, attempt)`, configurable auto-next on failure), **multi-bucket resume** (30 s threshold, 5 s rewind, per album/playlist/artist online account-scoped buckets + detail hint `Shift+C`; missing saved track restarts at index 0 with a `missing_track` warning) |
| Equalizer | 31 peaking bands (20 Hz - 20 kHz, +-6 dB, Q 0.1-18), stereo / left / right / independent / mid-side, linear-phase mode, dynamic EQ, 23 effect sliders (21 audible plus output gain and stereo balance), 35 presets, custom presets, MEQ share codes |
| Master chain | DC high-pass -> 31-band EQ -> dynamic EQ -> effects bus -> loudness maximizer (with make-up) -> **local IR convolution spatial stage** (bypassed bit-exactly when disabled/wet=0) -> master limiter -> 4x true-peak limiter -> ceiling -> pan -> TPDF dither. The effects bus itself is 7 serial biquads -> dynamic enhancer -> crossfeed -> stereo widener -> loudness compensation -> de-esser -> output gain. **External C-ABI DSP providers** (`dsp-providers/`, `--list-dsp-providers` / `--inspect-dsp`) can replace the built-in main EQ/effects chain while the limiter/true-peak/dither safety tail remains; providers must declare `FLAG_REPLACES_MAIN_CHAIN` (flags=0 rejected), load/process failures disable the provider and fall back bit-exactly to the built-in chain with `ExternalDspFailed`, and sample-rate changes reload the host and resample the cached spatial IR; spatial preset rename/delete/apply are atomic (`apply_spatial_atomic`) |
| Library | Recursive scan with tag reading and cover extraction, incremental rescan, folder watch, FTS5 search, albums/artists/playlists, favourites, ratings, history (1000 plays), **backup v2** (scrubbed settings + `library.roots` + playlists/favourites/history/ratings; v1 backups still import; no index/cover cache), **single-file tag editor** (`E`: title/artist/album/album artist/track/year/genre/cover/embedded lyrics for MP3/FLAC/M4A/OGG with atomic replace and DB refresh), **CUE virtual tracks** (`.cue` sheets parsed into per-track rows; strict UTF-8 first, then GB18030/Shift-JIS fallback with scan warnings and lossy UTF-8 as last resort; image not duplicated as a single; segment playback from INDEX 01, exact `PREGAP`/`INDEX 00` pre-gap silence played before INDEX 01 (schema v8 `segment_pregap_ms`, PART-03), relative seek, gapless into the next track), **M3U/M3U8/PLS playlist import & export** (`i` / `O` dialogs, `--import-playlist FILE` or `--export-playlist NAME FILE` for `.m3u8`/`.m3u`/`.pls` with remote rows skipped) plus **external playlist link / plain-text import** (`Shift+I`, M6-04: NetEase/QQ/Kugou/Kuwo/Qishui public links & `歌名 - 歌手` lines, Kugou match preview, progress/cancel, conflict policy; Spotify/Apple return 不支持/需要凭据 and anti-bot Qishui pages degrade explicitly), **embedded-lyrics index** (`library.indexEmbeddedLyrics`: USLT/UNSYNCEDLYRICS cached in schema v5 and read first), **format matrix** (`mp3/flac/m4a/aac/ogg/wav/aiff` decodable and scanned; APE/DSF/WV/Opus rejected with a notice — see `docs/formats.md`; legacy unsupported rows are marked `⚠`, filterable with `x`, and can be removed from the index only with `X` without touching files) |
| Lyrics | LRC and KRC (word-level karaoke), sidecar or embedded, translation + **KRC romanization (音译)** sub-lines (`lyrics.showRomanization`), enhanced-LRC word timing, **OpenCC six profiles** (原文/简体/繁体/异体繁体/台湾正体/香港正体), global + **per-track offset** (`,`/`.`/`0`, persisted per track), **filter regex** (`lyrics.filterRegex`, validated), **manual lyric search modal** (`s`: editable title/artist, candidates with duration delta/format/source, live preview, apply & remember by track/account-safe identity, `Ctrl+R` restore auto), **copy** current line/full (`y`/`Y`, OSC52 with atomic `<root>/clipboard-fallback.txt` fallback), **export** `.lrc`/`.txt` (`e` → `lyrics-export/`; translation/romanization round-trip), four **lyric colour themes** (`lyrics.theme`: follow/high-contrast/warm/mono). **Online loading** — a track with no timed lyrics is looked up on Kugou by rendition hash (online tracks) or artist + title + duration (local tracks), KRC preferred over LRC, and written next to the file when `lyrics.saveOnline` is on (existing files are never overwritten); `r` re-fetches |
| Online | Kugou categorized search (综合/单曲/歌单/专辑/歌手/MV, paged; 综合 merges the five category endpoints after the complex endpoint's guest error, round-robin interleaved at up to 4 hits per category, deduped by kind/id, total = sum of category totals with breakdown and `has_more` consistent with real paging), eleven 探索发现 sections (排行榜 / 我的歌单 / 推荐 / 每日 / FM / 歌手 / 专辑 / 云盘 / 已购 / 免费听 / 刷歌, narrow terminals render a tab window around the active tab), artist pages (profile, hot songs, albums), album list + fully paged album detail, recommended playlists/songs, daily recommendations, personal FM as an independent playback source that never pollutes the ordinary queue (next / like / trash / exit restoring the saved queue), read-only comments modal (hot/newest, floor replies, paging, copy; newest tries HTTPS first and labels plaintext fallback as 未加密), MV metadata modal with copy/external open (`provider.mvOpener`, shell-free template tokenization, http/https validation, process grace monitoring, Windows `rundll32.exe url.dll,FileProtocolHandler`), and 酷狗红心同步 (`h`, optimistic heart with rollback; login required, separate from local `f`; write acks validate `status`/`error_code`/`error` and reject business failures). Guest endpoints verified live; logged-in red-heart write responses still need the env-gated release hand-check (`MOREMUSIC_KUGOU_TOKEN`/`MOREMUSIC_KUGOU_USERID`). **v0.7 P2-light**: 云盘 read-only list (AES/RSA `/v1/get_list` + `musicclound` tracker URL, login required), 已购单曲/专辑 (`get_goods` / `get_album_goods`, `w` switches, login required), 概念版免费听 (`/concepts/v1/ai/recommend_song`, guest-verified live, fixture) and 刷歌 (`home_discover_rec` with `clientver=20809`, guest-verified live, independent recommendation session reusing the FM queue-restore model: `n` next, `x` skip without faking dislike feedback, `Esc` exits and restores the ordinary queue). **Account playlists (云歌单)**: 我的歌单 tab lists the signed-in account's lists and Enter loads the selected one's songs (`/v7/get_all_list`, `POST /v4/get_list_all_file_v3`, public-original fallback) |
| Account | Kugou **concept version** login via QR, phone + SMS, **QQ QR** or **WeChat QR** (`/v6/login_by_openplat` exchange, M6-01) plus **experimental token/Cookie/JSON-file import** (`i`/`I`, verified online via profile before saving); **multi-account store** `accounts.json` v2 with per-account DPAPI, v1 migration (`account.json.v1.bak` kept), saved-account list switch (`Enter`) and remove (`d`), logout **保留账号** (`l`) vs **删除凭据** (`L`/`D`), full online-cache/channel/FM/epoch isolation on switch while local library/playlists/favourites/history stay shared; token refresh (server acceptance still unverified without a real account) |
| Listening stats | **Local real-listening ledger** (schema v7+ (now schema v8) `listening_daily`/`listening_hours`, no FK cascade so pruning never loses totals, account-shared): wall time counted only while playing, non-stalled and position advancing; effective play counted once at **30 s** audible time; History `Tab` 「听歌统计」 dashboard with total time/plays, 7d/all top tracks/artists/albums (`b` board, `←`/`→` range), 35-day heatmap, 24h clock and `.txt`/`.json` export (`x`/`X` to `stats-export/`) |
| System & casting | **Windows SMTC** and **Linux MPRIS** media controls with metadata/timeline/cover and media buttons routed through App transport (config toggles `integration.smtc`/`integration.mpris`, MPRIS degrades cleanly without a D-Bus session); **DLNA / UPnP casting** (`F6` picker + Settings rows: SSDP discovery, AVTransport/RenderingControl SOAP, local LAN HTTP relay with 128-bit path tokens & HTTP Range, only current/previous tokens exposed, local mute saved & restored on disconnect/exit, queue next follows once online cache completes); **update check** (`--check-update` exit 0 latest / 10 available / 1 failed, Settings 关于 row + startup toggle, never auto-replaces binaries); **Linux ALSA `hw` exclusive output** with EBUSY/shared CPAL fallback and distinct device labels |
| TUI | EchoMusic-style left sidebar (sections, local playlists, tool row) + main content + a 3-row player bar (square thumbnail, transport, progress, volume); 9 destinations on number keys, History 统计 sub-page, 6 account tabs, DLNA picker modal (`F6`) and external import modal (`Shift+I`); a merged now-playing page with square cover, lyrics and spectrum; keyboard **and mouse**, cover art (sixel/kitty/iTerm2/halfblocks), EQ curve, themes, configurable keys |

## Verified state

| Check | Result |
| --- | --- |
| `cargo test --offline --locked --workspace -- --test-threads=2` | **1,383 passed, 0 failed, 7 ignored** on Linux with Rust **1.100.1** on 2027-01-01. The 5,000-file scan test passed separately. The six live Kugou tests were skipped. See the [12 regression checks](docs/v0.7.0-bug-handoff.md). |
| `cargo clippy --workspace --all-targets -D warnings` | clean on Rust **1.100.1** and **1.101.0** (1.101.0 is the version CI/release workflows pin); `cargo fmt --all -- --check` clean on both |
| `scripts/smoke.sh` | **passes headless without ffmpeg** (Python-generated WAV fixtures, `python3` fallback when `python` is absent): selftest, scan, EQ JSON round-trip, playlist `.m3u8`/`.pls` export → re-import round-trip and `--list-devices`; reference capture skipped unless `MOREMUSIC_SMOKE_AUDIO=1` on a real audio output device (CI `smoke` job runs it on pinned Rust 1.101.0) |
| 31-band plugin parity | 5 golden tests against the plugin's own constants (frequencies, 35 presets, 23 effects, advanced defaults, JSON keys) |
| M6-03 / M6-04 / M6-02 offline suites | `ListeningTracker` pause/stall/seek/threshold tests, schema v6→v7 migration + pruning survival, conflict policies & remote-row playlist commit/playback tests; token import formats, migration `.bak` retention, no-leak delete `.bak`, switch isolation tests; 5-platform parser fixtures incl. Qishui `RENDER_DATA` and anti-bot fallback; cast HTTP relay real loopback Range/token/405/416 tests and mock SOAP sequence tests; update semver/exit-code fixtures |
| Linux MPRIS / ALSA hw | MPRIS exercised against a real local D-Bus session bus in tests (plus headless degradation path); ALSA pure logic (`hw:` filter, PCM mapping, EBUSY classification) tested — real PulseAudio/PipeWire `hw` grab & listening still need audio hardware |
| Windows WASAPI / SMTC & cross-compile | `mm-platform` cross-checked with `x86_64-pc-windows-gnu` (cargo check + clippy `-D warnings`); pure-Rust `mm-platform`/`mm-core`/`mm-ui` workspace cross-check passes. Full MSVC Windows build/test and real-device WASAPI/SMTC hand-test run on Windows (`windows-latest` CI for compile+test; **WASAPI 独占/SMTC 浮层仍未在真实 Windows 设备手测**). Full local GNU cross-link of mm-app unavailable here because sandbox lacks `x86_64-w64-mingw32-gcc` for `ring`/`zstd-sys` |
| Online / live account boundary | Kugou guest endpoints verified earlier live; logged-in red-heart writes, member tiers, token refresh acceptance and QQ/WeChat live phone scan / openplat exchange **not verified against real accounts** (QQ/WX cover fixtures & pure logic; token import verifies online when a real token is supplied) |

## Install

[![CI](https://github.com/System1145141/MoreMusic/actions/workflows/ci.yml/badge.svg)](https://github.com/System1145141/MoreMusic/actions/workflows/ci.yml)
[![Release](https://github.com/System1145141/MoreMusic/actions/workflows/release.yml/badge.svg)](https://github.com/System1145141/MoreMusic/actions/workflows/release.yml)

CI pins Rust `1.101.0` and runs `fmt` / `clippy` / `test` on Windows and Linux (plus a headless `smoke` job and explicit Windows platform integration test steps) and checks the changelog entry for the
workspace version (see `.github/workflows/ci.yml`); pushing a `v*` tag builds Windows and Linux
binaries and publishes a GitHub Release from the matching `CHANGELOG.md` section (see
`.github/workflows/release.yml`).

```powershell
cargo build --release -p mm-app
./target/release/moremusic.exe --selftest
./target/release/moremusic.exe            # start the TUI
./target/release/moremusic.exe D:\Music   # open a folder / files
```

Requires Rust 1.90+. Windows 10/11 is the primary target; Linux/macOS build from the same sources.

### Command line

| Flag | Effect |
| --- | --- |
| `-h, --help` / `-V, --version` | print the option summary / version and exit |
| `--scan [DIR...]` | index the given folders (or `library.roots`), print changes and reasons for skips or failures, then exit |
| `--play-online <QUERY or HASH>` | search Kugou, resolve the first hit, and play it headlessly from the growing cache file when the format allows (reports bytes-at-start and first-audio latency, then underruns) |
| `--seconds N` | how long `--play-online` plays (default 8) |
| `--fetch-lyric <QUERY or HASH>` | print the online lyrics of one track: a bare hash (or a full `TrackId` wire form) is fetched directly, anything else is searched and the first hit used. Prints the format, the matched title/artist and the duration difference, the line count and whether the timing is per word, then the first 20 lines. Exits 1 when there is nothing |
| `--capture [TRACK] [FILE.json]` | capture a 64-bin reference spectrum from a local file and exit; a trailing `.json` path also writes the raw FFT bins |
| `--export-eq / --import-eq FILE` | read/write the plugin's 21-key EQ JSON (not a data backup; see `y` in the key table for backup v2) |
| `--login-qr` | sign in to the Kugou concept version with a QR code (headless; prints the code as ASCII) |
| `--login-status` / `--whoami` | print the active stored account profile, then exit |
| `--logout` | delete the current account's saved credentials and legacy `account.json` (other saved accounts remain in `accounts.json`, none auto-activated), then exit |
| `--user-playlists` | print the signed-in account's playlists (云歌单), then exit |
| `--playlist-songs N\|ID` | print the songs of account playlist `N` (1-based, as printed by `--user-playlists`) or a playlist id, then exit |
| `--import-playlist FILE` | import an `.m3u` / `.m3u8` / `.pls` playlist file as a new local playlist and exit (repeatable; prints the summary with added/missing/duplicate counts) |
| `--export-playlist NAME FILE` | export a local playlist (by case-insensitive name or numeric id) to `.m3u8` / `.m3u` / `.pls` (format chosen by extension; online rows skipped and reported) and exit |
| `--no-mouse` | do not capture the mouse (terminal text selection keeps working) |
| `--list-devices` | list output devices (`*` marks the default) |
| `--list-dsp-providers` | list `.dll/.so/.dylib` libraries in `<config-dir>/dsp-providers/`, validating ABI v1/name/version/vendor or printing the rejection reason |
| `--inspect-dsp NAME\|PATH` | validate one external DSP provider and print its metadata/ABI (exit 1 with the Chinese error when invalid) |
| `--selftest` | print version, config dir, preset/band/effect counts |
| `--check-update` | query GitHub Releases latest without TUI: print Chinese status; exit **0** = already latest, **10** = update available, **1** = check failed (syntax errors stay 2) |
| `--config-dir DIR`, `--theme NAME`, `--device NAME`, `--no-restore`, `--log-level L` | overrides |

Logs from `--log-level` (and warnings such as unknown `config.toml` keys) are appended to
`<config-dir>/logs/moremusic.log`, rotating to `moremusic.log.1` past 2 MiB.

`scripts/smoke.sh` / `scripts/smoke.ps1` run the headless end-to-end check in an isolated
`MOREMUSIC_HOME`; `scripts/check.sh` runs fmt + clippy `-D warnings` + the full test suite.

### Concept-version account

Login targets the **Kugou concept version (概念版)**, the client EchoMusic itself runs as: appid
3116, clientver 11440, pid 411, page_id 967177915 and the lite signing salt. Open the account screen
with `U` (or the sidebar), then choose:

- **扫码登录** - a QR code is drawn in the terminal; scan it with the Kugou concept app. The status
  line walks 等待扫码 -> 已扫码，请在手机上确认登录 -> logged in, and the code refreshes with `r`.
- **手机号登录** - type the phone number, request an SMS code (60 s countdown), then the code.
- **退出登录** - press `l` on any of the three account tabs; a confirmation dialog asks first
  (取消 / 退出登录), so one stray keypress cannot sign you out.
- **我的歌单** - after login the online screen's 歌单 tab lists the account's playlists; Enter loads
  the selected playlist's songs onto the detail pane and `r` re-fetches the list. `--user-playlists`
  and `--playlist-songs N` print the list and one playlist's songs headlessly. Rows come from the
  concept build's `POST /v7/get_all_list` (`x-router: cloudlist.service.kugou.com`); songs come from
  `POST /v4/get_list_all_file_v3` with the account-scoped `listid`, 300 at a time. A collected
  playlist whose account copy is an empty shell falls back to the original public playlist named by
  `list_create_gid`, and the detail merges the two so a copy-only song is not lost.
  The detail pane uses the same title / artist / album table as 我喜欢, and its divider can be
  dragged with the mouse to change the split width.

Credentials (token, userid, t1, vip fields) are encrypted **per account** with Windows DPAPI under the
current user in `%APPDATA%\MoreMusic\accounts.json` (v2 store; `accounts.json.bak` is kept on non-delete
writes and removed on credential deletion so deleted tokens never linger). Legacy v0.5 `account.json`
migrates automatically once, keeping `account.json.v1.bak` and the untouched original for rollback.
A plaintext fallback is used (with a warning, mode `0600` on Unix) only on platforms without DPAPI.
Details on switching and 保留账号 vs 删除凭据退出: see `docs/login.md`. The device identity
(`device.json`) is stable across runs and produces the same `mid` the official client uses.

### Online playback and account tiers

Kugou resolves URLs per account tier. With no login the client receives the 128 kbit/s rendition and,
for member-only tracks, a ~60 s trial rendition - the request walks the same four shapes the official
client uses (`/v5/url` with album ids, with `IsFreePart=1`, and both again with bare ids) until one
returns a URL. After logging in the provider unlocks the higher qualities the account is entitled
to (this path is not verified against a real member account). The player reports the *delivered* quality rather than the requested one, and shows
`试听片段（N 秒）· 完整版需要会员` when the stream is shorter than the track.

### Playback under CPU load

After an underrun, MoreMusic temporarily buffers more audio and keeps the
current output active while it recovers. If you still hear gaps under load,
try increasing **设置 → 音频 → 缓冲 (ms)** from the default `40` to `80`
(`audio.bufferMs` in `config.toml`). A larger device buffer can delay controls
such as pause and seek.

### Scanning a library

Press `R` to add your first music folder or rescan configured folders. By default,
the scanner skips audio files shorter than five seconds. To include short clips,
set **设置 → 音乐库 → 最短时长 (秒)** to `0` (`library.minDurationSecs` in
`config.toml`) and rescan.

After a scan, press `F7` or choose **查看最近扫描报告** on Home. The report shows
added, updated and removed tracks, the duration limit used for that scan, and up
to ten examples per category. A duplicate means the same path was visited through
overlapping folders. CUE segments count as tracks, even when they share one file.
The latest report stays available until another scan finishes or the app exits.

If a folder or CUE image is unreadable, restore access and rescan. The scanner
keeps the affected tracks and their favourites, playlist entries and history.
With `library.pruneMissing` enabled, confirmed missing files within scanned folders
are still removed from the index.

## Keys

| Key | Action |
| --- | --- |
| space | play / pause |
| enter | play the selected track (keeps the queue; appends and jumps when it is not queued), jump to the line (now playing) |
| j / k, up / down | move (Help scrolls one line) |
| g / G | first / last (Help top / bottom) |
| ctrl-d / ctrl-u | page (library / queue; Help scrolls a page) |
| [ / ] | previous / next track (`n` / `p` are the rebindable next/prev defaults; screen-local `n`/`p` actions still take precedence) |
| left / right | seek -/+ 5 s (now playing; with shift 30 s) |
| + / - | volume |
| m / s / r / t / f | mute / shuffle / repeat / theme / toggle favourite for the selected local track, including local search results |
| R | with no music folders configured, ask for a folder to add; otherwise rescan (confirm); Settings `Shift-R` resets **all** settings (confirm) |
| F7 | open the latest scan report from this run, also available from Home. Use `↑`/`↓`, `PgUp`/`PgDn`, `Home`/`End` or the mouse wheel to scroll, and `Esc`, `F7` or `✕` to close |
| a / A | append the selected local track or insert it next, including from local search results. Shuffle puts it at the shuffle tail. During online playback, press Enter on a local track to switch to a local queue first. |
| p | add the selected track to a playlist chosen from a picker (↑↓ or j/k, Enter; mouse-clickable) |
| Enter / F2 | 自建歌单: open the selected playlist's tracks (or double-click the row) / rename the playlist; Esc returns to the playlist list |
| d / J / K / o | delete a selected playlist or remove a track from the open playlist or queue (all require confirmation) / reorder the queue or an open playlist / cycle sort |
| x / X | library tracks tab: `x` toggles the “only unsupported-format legacy rows” filter; `X` opens the confirm dialog to remove those rows from the index only (files on disk are untouched) |
| O | 自建歌单: export the selected or open playlist to `.m3u8`/`.pls` (default target `<config>/playlists-export/`) |
| n / i / y | 自建歌单: create a playlist (`n`) / **import an M3U/M3U8/PLS file** (`i`, library and playlists screens; path dialog) / export a backup v2 JSON to `<config-dir>/backups/` (`y`; scrubbed settings + `library.roots` + playlists/favourites/history/ratings; v1 backups still restore in Settings) |
| E | **tag editor modal** on the selected local track (title / artist / album / album artist / track no / year / genre / cover / embedded lyrics). `↑↓`/`j k` (or click) a row, `Enter` edits / confirms, `Ctrl+S` saves, `Esc` reverts an edit or closes; cover/lyrics fields: empty = keep, `-` = remove, otherwise a local PNG/JPEG path or lyric text. CUE virtual tracks and online tracks are rejected |
| z / Z | rating +1 / −1 for the selected local track, including local search results (both wrap around 0–5) |
| / | search (online results: `n` / `p` page forward / back; `←`/`→` switch 综合/单曲/歌单/专辑/歌手/MV; `c`/`v`/`h`/`e` comments / MV / heart / enqueue on track hits) |
| 1-9 | 推荐 / 探索发现 / 我最喜爱 / 本地音乐 / 播放历史 / 自建歌单 / 播放队列（浮窗） / 均衡器（浮窗） / 设置（浮窗） |
| 0 / ? | help window (either key toggles it; `j`/`k`, `PgUp`/`PgDn`, `g`/`G`, Home/End scroll) |
| e / l | equalizer window / merged now-playing page |
| U | account window (login / profile) |
| floating windows | 六个工具入口（搜索 / 队列 / 均衡 / 设置 / 账号 / 帮助）开在内容区浮窗里，不遮挡侧栏和播放栏；再次触发已聚焦的浮窗会关闭它，已开但失焦则置顶聚焦；拖标题栏移动，点 `✕` 或按 `esc` 关闭（输入框里的 `esc` 先退出编辑）；窗口位置和大小会记住 |
| tab / shift-tab | inner tabs of the active section: 本地音乐 (曲目/专辑/艺术家/文件夹), 探索发现 (排行榜/我的歌单/推荐/每日/FM/歌手/专辑/云盘/已购/免费听/刷歌; `w` toggles 推荐 sub-strip 推荐歌单/推荐歌曲 or 已购 单曲/专辑; `n`/`p` page on 云盘/已购/免费听), 搜索 (本地/在线), EQ (频段/效果/高级/空间音效），Settings sections, Account tabs |
| lyrics / now-playing keys | `j`/`k` browse (leaves follow mode), `Enter` seek to line, `←`/`→` seek ∓5 s (Shift 30 s), `t` translation, `r` re-fetch, `s` manual lyric search modal (Tab fields/candidates, ↑↓/j/k select + live preview, Enter search/apply, Ctrl+R restore auto, Esc close), `,`/`.` per-track lyric offset −/+100 ms, `0` reset per-track offset, `y` copy current line, `Y` copy all, `e` export `.lrc`/`.txt`, `Esc` back |
| online keys | 探索发现 / online details / search track rows: `enter` play (detail rows play the whole list as a remote context queue), `e` enqueue, `h` online heart sync into 我喜欢, `c` read-only comments, `v` MV metadata/external link, `r` refresh current tab, `esc` back (pops artist → album, or exits FM to the saved ordinary queue on the FM tab). FM: `enter`/`r` start or next, `n` next, `x` trash/dislike, `h` like, `esc` exit. Comments modal: `j`/`k`, `n`/`p`, `tab` hot/newest, `enter` floor replies, `c` copy, `esc` back/close. MV modal: `j`/`k`, `enter` detail, `o` external open, `c` copy link, `esc` back/close |
| esc | back |
| q | quit (confirm) |
| sidebar | click a section or a local playlist; the tool row toggles the search / queue / EQ / settings / account / help floating windows |
| EQ keys | `tab` tabs (now incl. 空间音效); `h l` band, `H L` +-5 bands, `u d` gain +-0.5 dB, `y t` Q, `p P` preset, `x X` reset band / all, `b` bypass (Effects: effects bypass), `o` / `s` export share code, `i` import, `c` capture reference, `v` / `M` match, `m` channel mode, `C` edit channel, `F2`-`F5` custom presets |
| account keys | 6 tabs (`扫码登录` / `手机号登录` / `QQ登录` / `微信登录` / `账号信息` / `账号列表`), `tab`/`shift-tab` switch; `r` fetch/refresh QR or send SMS; `enter` fetch on QR tabs or switch selected account on `账号列表`; `c` cancel QQ/WeChat QR; `i`/`I` token import dialog; `j`/`k` select in `账号列表`; `d` remove selected saved credentials (confirm); `l` 退出并保留账号 (confirm); `L`/`D` 删除凭据退出 (confirm); digits type on the phone tab |
| History stats keys | on `5` 播放历史: `tab` switches 最近播放 / 听歌统计; on 听歌统计 `←`/`→` (or `h`/`l`) switch 近 7 天 / 全部, `b` cycles 曲目/歌手/专辑, `r` reloads, `x` exports `.txt`, `X` exports `.json` |
| DLNA cast keys | global `F6` toggles cast picker (or Settings `扫描并选择投放设备`); in picker `j`/`k` select, `enter` connect, `r` re-scan, `+`/`-` volume ±5, `d` disconnect, `esc` close; while casting Play/Pause/Toggle/Stop/Seek route to renderer and Next/Prev follow the playing queue |
| External import modal keys | `Shift+I` on 本地音乐 / 自建歌单 opens it (plain URL / promo text with URL / multi-line `歌名 - 歌手` / file path); `tab` focus fields & buttons, chars edit input, `enter` newline in Text mode or trigger focused button, `Ctrl+S`/`F5` start matching, `f` filter unmatched only, `esc` cancel running task or close |
| settings keys | `j`/`k` row, `h`/`l` or arrows cycle value, `enter` edit / toggle / run, `1`-`8` jump to a section, `s` save, `r` reset section (confirm), `shift-R` reset all (confirm), `tab`/`shift-tab` section |
| queue / now playing keys | `j`/`k` move, `enter` jump to the queue entry / seek to a lyric line, `d` remove the queue entry (confirm), `J`/`K` reorder, `c` clear queue (queue), `t` translation, `r` re-fetch lyrics, `esc` back |
| mouse | click sidebar sections / playlists / tools, Home quick actions, content tabs and rows, floating windows and their title-bar drag / `✕` close button, dialog buttons and chooser options; double-click to play; clicking outside a window blurs it without closing; the player-bar cover/title opens the now-playing page; drag progress / volume / EQ sliders; wheel scrolls (see [docs/mouse.md](docs/mouse.md)) |

## Equalizer parity

The plugin's behaviour is reproduced bug-for-bug where it is observable (see
[docs/research/moekoe-31band-eq-spec.md](docs/research/moekoe-31band-eq-spec.md) and
[docs/contracts.md](docs/contracts.md)): the summing-bus effects segment, the linear-phase gain
zeroing and compensation threshold, the decorative dynamic-EQ attack/release, the "missing dither
block means enabled" rule, and the exact ordering of the master chain. Documented deviations: the
Web Audio 4x `WaveShaper` true-peak clipper is implemented as a polyphase halfband oversampler with
the same Hermite soft-clip transfer curve, and the plugin's `ConvolverNode` reverb/brickwall
kernels are rendered with the same impulse responses using an FFT convolver (including the
browser's default equal-power `normalize = true` scaling on the reverb impulse).

Presets and share codes are interchangeable with the browser extension: EQ settings are stored as
the plugin's 21-key camelCase JSON, and `--export-eq` / `--import-eq` read and write that format.

## Layout

```
crates/mm-core      domain model: tracks, commands, events, config, EQ/preset definitions
crates/mm-audio     output stream (cpal shared / mm-platform exclusive), symphonia decoding,
                    pitch-preserving tempo stretch, resampling, queue, fade/gapless/crossfade engine
crates/mm-platform  Windows WASAPI exclusive + SMTC, Linux ALSA hw exclusive + MPRIS (WinRT/unsafe in windows/smtc; safe alsa/zbus wrappers) behind cross-platform facades/stubs
crates/mm-dsp       31-band EQ, 23 effects, dynamics, linear phase, dynamic EQ, dither, meters,
                    local IR spatial convolver + spatial preset helpers
crates/mm-dsp-host  unsafe-isolated C-ABI DSP provider host (ABI v1, loader/inspector, DspHost);
                    header + docs/dsp-provider-abi.md; fixture cdylibs in tests/
crates/mm-library   SQLite schema v8 + FTS5, scanner (CUE virtual tracks), tag editor, M3U/PLS
                    import, embedded-lyrics index, playlists, backup v2, folder watcher,
                    listening_daily/listening_hours ledger & stats aggregates
crates/mm-lyrics    LRC/KRC parsing (romanization, word timing), OpenCC 5-profile + original
                    conversion (opencc-fmmseg + bundled Apache-2.0 reverse-variant dicts),
                    regex lyric filter, plain-text/LRC export helpers
crates/mm-provider  Kugou client: request signing, RSA/AES payloads, endpoint wrappers, login
crates/mm-secret    DPAPI secret storage (Win32 exception, isolated single call site)
crates/mm-ui        ratatui screens, widgets, themes, keymap
crates/mm-app       binary: CLI (incl. --list-dsp-providers/--inspect-dsp), event loop, wiring,
                    stream recovery state machine, multi-bucket resume tracker,
                    app_v060 integrations (multi-account, stats, cast, media sessions, updates)

docs/feature-plan.md   milestone plan (v0.2.1 … v0.7.0) and status
docs/parity.md         EchoMusic / MoeKoe parity status and known deviations
docs/settings.md       config option ↔ Settings row / control ↔ consumer checklist
docs/formats.md        decode / scan / progressive playback format matrix
docs/research/kugou-capabilities-2026.md   v0.4.0 Kugou endpoint spike, fixtures and degradation notes
```

## Changelog and releases

All notable changes are recorded in [CHANGELOG.md](CHANGELOG.md), following
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

1. Record user-visible changes under `## [Unreleased]` as you work, using the Keep a Changelog
   groups (`Added`, `Changed`, `Deprecated`, `Removed`, `Fixed`, `Security`).
2. To cut a release, rename `## [Unreleased]` to `## [X.Y.Z] - YYYY-MM-DD`, add a fresh
   `## [Unreleased]` section above it, update the comparison links at the bottom of the file and
   bump `[workspace.package].version` in `Cargo.toml` (every crate inherits it).
3. Merge, then tag and push the release commit (`git tag -a vX.Y.Z -m "MoreMusic vX.Y.Z"` and
   `git push origin vX.Y.Z`).

The `changelog` CI job fails when the workspace version has no non-empty changelog section or
the `[Unreleased]` section is missing. The release workflow fails when the pushed tag is not
`v<workspace version>`, and otherwise publishes the changelog section as the release notes.

## Licence

GPL-3.0-or-later. Behavioural reference: EchoMusic (GPL-3.0) and the MoeKoe 31-band equalizer
plugin (GPL-3.0). No code is copied from either; the Rust implementation is original.
