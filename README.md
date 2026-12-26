# MoreMusic

A terminal (TUI) music player in Rust, built to cover most of **EchoMusic**'s feature set and to
reproduce the **MoeKoe 31-band equalizer plugin** exactly - all 31 bands, all 23 effects, all 35
presets, the share-code format and the plugin's quirks.

![status](https://img.shields.io/badge/status-v0.5.0-brightgreen) ![tests](https://img.shields.io/badge/tests-passing-brightgreen)

## What it does

| Area | Features |
| --- | --- |
| Playback | Local library + Kugou online (mp3/flac/ogg/wav start playing from the growing cache file once 384 KiB arrived; m4a/mp4/aac still download whole because their index sits at the end; `MOREMUSIC_NO_STREAMING=1` forces the old whole-file behaviour), gapless, equal-power crossfade, **natural transition** (energy-envelope guided overlap, no BPM analysis), **parameterised start/pause fades** (`audio.startFadeMs`/`pauseFadeMs`, 0 = immediate), **pitch-preserving speed 0.1–5.0×** (WSOLA 0.5–2.0×, phase vocoder outside, 1.0× bit-exact bypass; survives seek/loop/reopen/pause), 4 repeat modes (off / all / one / shuffle), shuffle with history, ReplayGain-style normalization (user pre-gain plus track/album gain tags), device selection, **Windows WASAPI exclusive output** with shared fallback and status-bar 独占/共享 label (non-Windows shared; Linux ALSA exclusive planned v0.6.0), sleep timer with **engine-level stop-after-queue** (stops at pass end in every repeat mode without rewriting repeat; PART-01) and stop-after-current, **streaming stall recovery** (10 s stall → keeps position + `StreamStalled`, cache-bypassing URL refetch with 3 retries/backoff and request-id identity guard, non-blocking incremental streaming seek, non-blocking crossfade prefetch with waiting/EOF distinction, deferred seeks keyed by `(key, attempt)`, configurable auto-next on failure), **multi-bucket resume** (30 s threshold, 5 s rewind, per album/playlist/artist online account-scoped buckets + detail hint `Shift+C`; missing saved track restarts at index 0 with a `missing_track` warning) |
| Equalizer | 31 peaking bands (20 Hz - 20 kHz, +-6 dB, Q 0.1-18), stereo / left / right / independent / mid-side, linear-phase mode, dynamic EQ, 23 effect sliders (21 audible plus output gain and stereo balance), 35 presets, custom presets, MEQ share codes |
| Master chain | DC high-pass -> 31-band EQ -> dynamic EQ -> effects bus -> loudness maximizer (with make-up) -> **local IR convolution spatial stage** (bypassed bit-exactly when disabled/wet=0) -> master limiter -> 4x true-peak limiter -> ceiling -> pan -> TPDF dither. The effects bus itself is 7 serial biquads -> dynamic enhancer -> crossfeed -> stereo widener -> loudness compensation -> de-esser -> output gain. **External C-ABI DSP providers** (`dsp-providers/`, `--list-dsp-providers` / `--inspect-dsp`) can replace the built-in main EQ/effects chain while the limiter/true-peak/dither safety tail remains; providers must declare `FLAG_REPLACES_MAIN_CHAIN` (flags=0 rejected), load/process failures disable the provider and fall back bit-exactly to the built-in chain with `ExternalDspFailed`, and sample-rate changes reload the host and resample the cached spatial IR; spatial preset rename/delete/apply are atomic (`apply_spatial_atomic`) |
| Library | Recursive scan with tag reading and cover extraction, incremental rescan, folder watch, FTS5 search, albums/artists/playlists, favourites, ratings, history (1000 plays), **backup v2** (scrubbed settings + `library.roots` + playlists/favourites/history/ratings; v1 backups still import; no index/cover cache), **single-file tag editor** (`E`: title/artist/album/album artist/track/year/genre/cover/embedded lyrics for MP3/FLAC/M4A/OGG with atomic replace and DB refresh), **CUE virtual tracks** (`.cue` sheets parsed into per-track rows; strict UTF-8 first, then GB18030/Shift-JIS fallback with scan warnings and lossy UTF-8 as last resort; image not duplicated as a single; segment playback, relative seek, gapless into the next track), **M3U/M3U8/PLS playlist import** (`i` dialog or `--import-playlist FILE`; export is optional v0.6), **embedded-lyrics index** (`library.indexEmbeddedLyrics`: USLT/UNSYNCEDLYRICS cached in schema v5 and read first), **format matrix** (`mp3/flac/m4a/aac/ogg/wav/aiff` decodable and scanned; APE/DSF/WV/Opus rejected with a notice — see `docs/formats.md`; legacy unsupported rows are marked `⚠`, filterable with `x`, and can be removed from the index only with `X` without touching files) |
| Lyrics | LRC and KRC (word-level karaoke), sidecar or embedded, translation + **KRC romanization (音译)** sub-lines (`lyrics.showRomanization`), enhanced-LRC word timing, **OpenCC six profiles** (原文/简体/繁体/异体繁体/台湾正体/香港正体), global + **per-track offset** (`,`/`.`/`0`, persisted per track), **filter regex** (`lyrics.filterRegex`, validated), **manual lyric search modal** (`s`: editable title/artist, candidates with duration delta/format/source, live preview, apply & remember by track/account-safe identity, `Ctrl+R` restore auto), **copy** current line/full (`y`/`Y`, OSC52 with atomic `<root>/clipboard-fallback.txt` fallback), **export** `.lrc`/`.txt` (`e` → `lyrics-export/`; translation/romanization round-trip), four **lyric colour themes** (`lyrics.theme`: follow/high-contrast/warm/mono). **Online loading** — a track with no timed lyrics is looked up on Kugou by rendition hash (online tracks) or artist + title + duration (local tracks), KRC preferred over LRC, and written next to the file when `lyrics.saveOnline` is on (existing files are never overwritten); `r` re-fetches |
| Online | Kugou categorized search (综合/单曲/歌单/专辑/歌手/MV, paged; 综合 merges the five category endpoints after the complex endpoint's guest error, round-robin interleaved at up to 4 hits per category, deduped by kind/id, total = sum of category totals with breakdown and `has_more` consistent with real paging), seven 探索发现 sections (排行榜 / 我的歌单 / 推荐 / 每日 / FM / 歌手 / 专辑), artist pages (profile, hot songs, albums), album list + fully paged album detail, recommended playlists/songs, daily recommendations, personal FM as an independent playback source that never pollutes the ordinary queue (next / like / trash / exit restoring the saved queue), read-only comments modal (hot/newest, floor replies, paging, copy; newest tries HTTPS first and labels plaintext fallback as 未加密), MV metadata modal with copy/external open (`provider.mvOpener`, shell-free template tokenization, http/https validation, process grace monitoring, Windows `rundll32.exe url.dll,FileProtocolHandler`), and 酷狗红心同步 (`h`, optimistic heart with rollback; login required, separate from local `f`; write acks validate `status`/`error_code`/`error` and reject business failures). Guest endpoints verified live; logged-in red-heart write responses still need the env-gated release hand-check (`MOREMUSIC_KUGOU_TOKEN`/`MOREMUSIC_KUGOU_USERID`). **Account playlists (云歌单)**: 我的歌单 tab lists the signed-in account's lists and Enter loads the selected one's songs (`/v7/get_all_list`, `POST /v4/get_list_all_file_v3`, public-original fallback) |
| Account | Kugou **concept version** (概念版) login: QR code or phone + SMS, DPAPI-protected credentials, profile/VIP display, token refresh when the token expires (whether the server accepts a refreshed token is not verified - needs a real account) |
| TUI | EchoMusic-style left sidebar (sections, local playlists, tool row) + main content + a 3-row player bar (square thumbnail, transport, progress, volume); 9 destinations on number keys; a merged now-playing page with square cover, lyrics and spectrum; keyboard **and mouse**, cover art (sixel/kitty/iTerm2/halfblocks), EQ curve, themes, configurable keys |

## Verified state

| Check | Result |
| --- | --- |
| `cargo test --workspace` | **1202 passed, 0 failed** (5 ignored: 4 live-network tests in mm-provider and the 5 000-track perf gate); mm-ui alone has **345 unit tests** — measured 2026-12-26 after v0.5.0 remediation |
| `cargo clippy --workspace --all-targets -D warnings` | clean |
| `scripts/smoke.sh` | **headless mode without ffmpeg** (Python-generated WAV fixtures) runs selftest, scan (indexes 2 files), EQ JSON round-trip and `--list-devices`; reference capture is skipped unless `MOREMUSIC_SMOKE_AUDIO=1` is set with a real audio output device (CI job `smoke` runs the headless path; `smoke.ps1` mirrors it on Windows) |
| 31-band plugin parity | 5 golden tests against the plugin's own constants (frequencies, 35 presets, 23 effects, advanced defaults, JSON keys) |
| Local playback (historical) | 44.1 kHz WAV + 48 kHz FLAC via Bluetooth WASAPI, 0 underruns (earlier build; not re-run in v0.3.0) |
| Online playback | `--play-online 晴天 --seconds 5` -> signed with the concept-version profile (appid 3116, pid 411), 0 underruns |
| Login | `--login-qr` fetches a real Kugou concept QR ticket and renders it; `--login-status` reports `未登录` without a stored account |
| Mouse | 41 hit-testing tests through a `TestBackend` (sidebar sections/playlists/tools, content tabs incl. seven online sections/recommend sub-tabs/search category strip, library/home/now-playing lyrics/settings rows, EQ slider + drag, EQ effect/advanced targets, player-bar cover/transport/progress/volume, dialog, tag editor rows/save/cancel, comments/MV modal rows + outside-click close, wheel, modal/help, floating windows) |
| Windows WASAPI exclusive | `cargo check`/`clippy` on `x86_64-pc-windows-gnu` pass; format negotiation, busy-fallback and status-bar 独占/共享 wiring covered by pure-logic/Linux tests. **Not run on a Windows audio device yet** — hand-test on Windows is the remaining release check |

## Install

[![CI](https://github.com/System1145141/MoreMusic/actions/workflows/ci.yml/badge.svg)](https://github.com/System1145141/MoreMusic/actions/workflows/ci.yml)
[![Release](https://github.com/System1145141/MoreMusic/actions/workflows/release.yml/badge.svg)](https://github.com/System1145141/MoreMusic/actions/workflows/release.yml)

CI runs `fmt` / `clippy` / `test` on Windows and Linux and checks the changelog entry for the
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
| `--scan [DIR...]` | index the given folders (or `library.roots`) and exit |
| `--play-online <QUERY or HASH>` | search Kugou, resolve the first hit, and play it headlessly from the growing cache file when the format allows (reports bytes-at-start and first-audio latency, then underruns) |
| `--seconds N` | how long `--play-online` plays (default 8) |
| `--fetch-lyric <QUERY or HASH>` | print the online lyrics of one track: a bare hash (or a full `TrackId` wire form) is fetched directly, anything else is searched and the first hit used. Prints the format, the matched title/artist and the duration difference, the line count and whether the timing is per word, then the first 20 lines. Exits 1 when there is nothing |
| `--capture [TRACK] [FILE.json]` | capture a 64-bin reference spectrum from a local file and exit; a trailing `.json` path also writes the raw FFT bins |
| `--export-eq / --import-eq FILE` | read/write the plugin's 21-key EQ JSON (not a data backup; see `y` in the key table for backup v2) |
| `--login-qr` | sign in to the Kugou concept version with a QR code (headless; prints the code as ASCII) |
| `--login-status` / `--whoami` | print the stored account profile, then exit |
| `--logout` | forget the stored account, then exit |
| `--user-playlists` | print the signed-in account's playlists (云歌单), then exit |
| `--playlist-songs N\|ID` | print the songs of account playlist `N` (1-based, as printed by `--user-playlists`) or a playlist id, then exit |
| `--import-playlist FILE` | import an `.m3u` / `.m3u8` / `.pls` playlist file as a new local playlist and exit (repeatable; prints the summary with added/missing/duplicate counts) |
| `--no-mouse` | do not capture the mouse (terminal text selection keeps working) |
| `--list-devices` | list output devices (`*` marks the default) |
| `--list-dsp-providers` | list `.dll/.so/.dylib` libraries in `<config-dir>/dsp-providers/`, validating ABI v1/name/version/vendor or printing the rejection reason |
| `--inspect-dsp NAME\|PATH` | validate one external DSP provider and print its metadata/ABI (exit 1 with the Chinese error when invalid) |
| `--selftest` | print version, config dir, preset/band/effect counts |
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

Credentials (token, userid, t1, vip fields) are encrypted with Windows DPAPI under the current user
in `%APPDATA%\MoreMusic\account.json`; the previous file is kept as `account.json.bak`, and a
plaintext fallback is used (with a warning) only on platforms without DPAPI. The device identity
(`device.json`) is stable across runs and produces the same `mid` the official client uses.

### Online playback and account tiers

Kugou resolves URLs per account tier. With no login the client receives the 128 kbit/s rendition and,
for member-only tracks, a ~60 s trial rendition - the request walks the same four shapes the official
client uses (`/v5/url` with album ids, with `IsFreePart=1`, and both again with bare ids) until one
returns a URL. After logging in the provider unlocks the higher qualities the account is entitled
to (this path is not verified against a real member account). The player reports the *delivered* quality rather than the requested one, and shows
`试听片段（N 秒）· 完整版需要会员` when the stream is shorter than the track.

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
| m / s / r / t / f | mute / shuffle / repeat / theme / favourite |
| R | with no music folders configured, ask for a folder to add; otherwise rescan (confirm); Settings `Shift-R` resets **all** settings (confirm) |
| a / A | enqueue / insert right after the currently playing entry (shuffle puts it at the shuffle tail; the toast says so) |
| p | add the selected track to a playlist chosen from a picker (↑↓ or j/k, Enter; mouse-clickable) |
| Enter / F2 | 自建歌单: open the selected playlist's tracks (or double-click the row) / rename the playlist; Esc returns to the playlist list |
| d / J / K / o | remove (confirm; the queue asks too) / reorder the queue or an open playlist / cycle sort |
| x / X | library tracks tab: `x` toggles the “only unsupported-format legacy rows” filter; `X` opens the confirm dialog to remove those rows from the index only (files on disk are untouched) |
| n / i / y | 自建歌单: create a playlist (`n`) / **import an M3U/M3U8/PLS file** (`i`, library and playlists screens; path dialog) / export a backup v2 JSON to `<config-dir>/backups/` (`y`; scrubbed settings + `library.roots` + playlists/favourites/history/ratings; v1 backups still restore in Settings) |
| E | **tag editor modal** on the selected local track (title / artist / album / album artist / track no / year / genre / cover / embedded lyrics). `↑↓`/`j k` (or click) a row, `Enter` edits / confirms, `Ctrl+S` saves, `Esc` reverts an edit or closes; cover/lyrics fields: empty = keep, `-` = remove, otherwise a local PNG/JPEG path or lyric text. CUE virtual tracks and online tracks are rejected |
| z / Z | rating +1 / −1 (both wrap around 0–5) |
| / | search (online results: `n` / `p` page forward / back; `←`/`→` switch 综合/单曲/歌单/专辑/歌手/MV; `c`/`v`/`h`/`e` comments / MV / heart / enqueue on track hits) |
| 1-9 | 推荐 / 探索发现 / 我最喜爱 / 本地音乐 / 播放历史 / 自建歌单 / 播放队列（浮窗） / 均衡器（浮窗） / 设置（浮窗） |
| 0 / ? | help window (either key toggles it; `j`/`k`, `PgUp`/`PgDn`, `g`/`G`, Home/End scroll) |
| e / l | equalizer window / merged now-playing page |
| U | account window (login / profile) |
| floating windows | 六个工具入口（搜索 / 队列 / 均衡 / 设置 / 账号 / 帮助）开在内容区浮窗里，不遮挡侧栏和播放栏；再次触发已聚焦的浮窗会关闭它，已开但失焦则置顶聚焦；拖标题栏移动，点 `✕` 或按 `esc` 关闭（输入框里的 `esc` 先退出编辑）；窗口位置和大小会记住 |
| tab / shift-tab | inner tabs of the active section: 本地音乐 (曲目/专辑/艺术家/文件夹), 探索发现 (排行榜/我的歌单/推荐/每日/FM/歌手/专辑; `w` or mouse toggles the 推荐 sub-strip 推荐歌单/推荐歌曲), 搜索 (本地/在线), EQ (频段/效果/高级/空间音效），Settings sections, Account tabs |
| lyrics / now-playing keys | `j`/`k` browse (leaves follow mode), `Enter` seek to line, `←`/`→` seek ∓5 s (Shift 30 s), `t` translation, `r` re-fetch, `s` manual lyric search modal (Tab fields/candidates, ↑↓/j/k select + live preview, Enter search/apply, Ctrl+R restore auto, Esc close), `,`/`.` per-track lyric offset −/+100 ms, `0` reset per-track offset, `y` copy current line, `Y` copy all, `e` export `.lrc`/`.txt`, `Esc` back |
| online keys | 探索发现 / online details / search track rows: `enter` play (detail rows play the whole list as a remote context queue), `e` enqueue, `h` online heart sync into 我喜欢, `c` read-only comments, `v` MV metadata/external link, `r` refresh current tab, `esc` back (pops artist → album, or exits FM to the saved ordinary queue on the FM tab). FM: `enter`/`r` start or next, `n` next, `x` trash/dislike, `h` like, `esc` exit. Comments modal: `j`/`k`, `n`/`p`, `tab` hot/newest, `enter` floor replies, `c` copy, `esc` back/close. MV modal: `j`/`k`, `enter` detail, `o` external open, `c` copy link, `esc` back/close |
| esc | back |
| q | quit (confirm) |
| sidebar | click a section or a local playlist; the tool row toggles the search / queue / EQ / settings / account / help floating windows |
| EQ keys | `tab` tabs (now incl. 空间音效); `h l` band, `H L` +-5 bands, `u d` gain +-0.5 dB, `y t` Q, `p P` preset, `x X` reset band / all, `b` bypass (Effects: effects bypass), `o` / `s` export share code, `i` import, `c` capture reference, `v` / `M` match, `m` channel mode, `C` edit channel, `F2`-`F5` custom presets |
| account keys | `tab` / `shift-tab` tabs; `r` new QR or send SMS; `i` / `enter` fetch QR; `l` logout (confirm); digits type on the phone tab |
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
crates/mm-platform  Windows WASAPI exclusive output behind a safe API (unsafe only in windows.rs); stub elsewhere
crates/mm-dsp       31-band EQ, 23 effects, dynamics, linear phase, dynamic EQ, dither, meters,
                    local IR spatial convolver + spatial preset helpers
crates/mm-dsp-host  unsafe-isolated C-ABI DSP provider host (ABI v1, loader/inspector, DspHost);
                    header + docs/dsp-provider-abi.md; fixture cdylibs in tests/
crates/mm-library   SQLite schema v6 + FTS5, scanner (CUE virtual tracks), tag editor, M3U/PLS
                    import, embedded-lyrics index, playlists, backup v2, folder watcher
crates/mm-lyrics    LRC/KRC parsing (romanization, word timing), OpenCC 5-profile + original
                    conversion (opencc-fmmseg + bundled Apache-2.0 reverse-variant dicts),
                    regex lyric filter, plain-text/LRC export helpers
crates/mm-provider  Kugou client: request signing, RSA/AES payloads, endpoint wrappers, login
crates/mm-secret    DPAPI secret storage (Win32 exception, isolated single call site)
crates/mm-ui        ratatui screens, widgets, themes, keymap
crates/mm-app       binary: CLI (incl. --list-dsp-providers/--inspect-dsp), event loop, wiring,
                    stream recovery state machine, multi-bucket resume tracker

docs/feature-plan.md   milestone plan (v0.2.1 … v0.6.0) and status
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
