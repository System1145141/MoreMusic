# MoreMusic

A terminal (TUI) music player in Rust, built to cover most of **EchoMusic**'s feature set and to
reproduce the **MoeKoe 31-band equalizer plugin** exactly - all 31 bands, all 23 effects, all 35
presets, the share-code format and the plugin's quirks.

![status](https://img.shields.io/badge/status-M0--M5%20complete-brightgreen) ![tests](https://img.shields.io/badge/tests-667%20passing-brightgreen)

## What it does

| Area | Features |
| --- | --- |
| Playback | Local library + Kugou online (mp3/flac/ogg/wav start playing from the growing cache file once 384 KiB arrived; m4a/mp4/aac still download whole because their index sits at the end; `MOREMUSIC_NO_STREAMING=1` forces the old whole-file behaviour), gapless, equal-power crossfade, seek, speed 0.1-5x, 4 repeat modes (off / all / one / shuffle), shuffle with history, ReplayGain-style normalization (user pre-gain plus track/album gain tags), device selection |
| Equalizer | 31 peaking bands (20 Hz - 20 kHz, +-6 dB, Q 0.1-18), stereo / left / right / independent / mid-side, linear-phase mode, dynamic EQ, 23 effect sliders (21 audible plus output gain and stereo balance), 35 presets, custom presets, MEQ share codes |
| Master chain | DC high-pass -> 31-band EQ -> dynamic EQ -> effects bus -> loudness maximizer (with make-up) -> master limiter -> 4x true-peak limiter -> ceiling -> pan -> TPDF dither. The effects bus itself is 7 serial biquads -> dynamic enhancer -> crossfeed -> stereo widener -> loudness compensation -> de-esser -> output gain |
| Library | Recursive scan with tag reading and cover extraction, incremental rescan, folder watch, FTS5 search, albums/artists/playlists, favourites, ratings, history (1000 plays), backup/restore |
| Lyrics | LRC and KRC (word-level karaoke), sidecar or embedded, translation, offset, Simplified/Traditional conversion; **online loading** — a track with no timed lyrics is looked up on Kugou by rendition hash (online tracks) or artist + title + duration (local tracks), KRC preferred over LRC, and written next to the file when `lyrics.saveOnline` is on (existing files are never overwritten). `r` on the lyrics screen re-fetches |
| Online | Kugou search, albums, playlists, ranks, stream URL resolution with quality selection; **account playlists (云歌单)** - the online screen's 歌单 tab becomes 我的歌单 once signed in (`/v7/get_all_list`; request shape from the reference client, response shape not yet verified against a live account) |
| Account | Kugou **concept version** (概念版) login: QR code or phone + SMS, DPAPI-protected credentials, profile/VIP display, token refresh when the token expires (whether the server accepts a refreshed token is not verified - needs a real account) |
| TUI | 11 screens (9 on number keys, plus account and help), keyboard **and mouse**, cover art (sixel/kitty/iTerm2/halfblocks), 64-bar spectrum, EQ curve, themes, configurable keys |

## Verified state

| Check | Result |
| --- | --- |
| `cargo test --workspace` | 667 passing, 0 failing, 2 ignored (live-network, 5 000-track perf gate) — measured at `ba724e3` |
| `cargo clippy --workspace --all-targets -D warnings` | clean |
| `scripts/smoke.sh` | indexes 2 files, EQ JSON round-trip, captures a 64-bin reference, lists devices |
| 31-band plugin parity | 5 golden tests against the plugin's own constants (frequencies, 35 presets, 23 effects, advanced defaults, JSON keys) |
| Local playback | 44.1 kHz WAV + 48 kHz FLAC via Bluetooth WASAPI, 0 underruns |
| Online playback | `--play-online 晴天 --seconds 5` -> signed with the concept-version profile (appid 3116, pid 411), 0 underruns |
| Login | `--login-qr` fetches a real Kugou concept QR ticket and renders it; `--login-status` reports `未登录` without a stored account |
| Mouse | 23 hit-testing tests through a `TestBackend` (sidebar, tabs, library/home/lyrics/settings rows, EQ slider + drag, EQ effect/advanced targets, progress, status bar, dialog, wheel, modal/help) |

## Install

<!-- Once this repository has a GitHub remote, replace OWNER/REPO and uncomment:

![CI](https://github.com/OWNER/REPO/actions/workflows/ci.yml/badge.svg)

-->

CI runs `fmt` / `clippy` / `test` on Windows and Linux (see `.github/workflows/ci.yml`);
pushing a `v*` tag publishes prebuilt binaries (see `.github/workflows/release.yml`).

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
| `--scan [DIR...]` | index the given folders (or `library.roots`) and exit |
| `--play-online <QUERY or HASH>` | search Kugou, resolve the first hit, and play it headlessly from the growing cache file when the format allows (reports bytes-at-start and first-audio latency, then underruns) |
| `--seconds N` | how long `--play-online` plays (default 8) |
| `--fetch-lyric <QUERY or HASH>` | print the online lyrics of one track: a bare hash (or a full `TrackId` wire form) is fetched directly, anything else is searched and the first hit used. Prints the format, the matched title/artist and the duration difference, the line count and whether the timing is per word, then the first 20 lines. Exits 1 when there is nothing |
| `--capture [FILE]` | capture a 64-bin reference spectrum while a track plays |
| `--export-eq / --import-eq FILE` | read/write the plugin's 21-key EQ JSON |
| `--login-qr` | sign in to the Kugou concept version with a QR code (headless; prints the code as ASCII) |
| `--login-status` / `--whoami` | print the stored account profile, then exit |
| `--logout` | forget the stored account, then exit |
| `--user-playlists` | print the signed-in account's playlists (云歌单), then exit |
| `--no-mouse` | do not capture the mouse (terminal text selection keeps working) |
| `--list-devices` | list output devices (`*` marks the default) |
| `--selftest` | print version, config dir, preset/band/effect counts |
| `--config-dir DIR`, `--theme NAME`, `--device NAME`, `--no-restore`, `--log-level L` | overrides |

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
- **我的歌单** - after login the online screen's 歌单 tab lists the account's playlists (Enter opens
  one, `r` re-fetches), and `--user-playlists` prints them headlessly. The request is the concept
  build's `POST /v7/get_all_list` (`x-router: cloudlist.service.kugou.com`); the response keys are
  decoded tolerantly because this repository has no live capture of that endpoint yet.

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
| space | play / pause (every screen, including EQ; EQ bypass is `b`) |
| enter | play selection (lists; keeps the queue and jumps to the track, appending it when it is not queued yet), jump to the line (lyrics) |
| j / k, up / down | move (on Help: scroll one line) |
| g / G | first / last (on Help: top / bottom) |
| ctrl-d / ctrl-u, PgDn / PgUp | page down / up (library; Help scrolls a page) |
| [ / ] | previous / next track (`n` / `p` are the rebindable aliases) |
| left / right | seek -/+ 5 s (player screen; with shift 30 s) |
| h / l | seek -5 s / open lyrics (player); previous / next tab (library); on Account `l` asks to confirm logout |
| + / - | volume |
| m | mute, s shuffle, r repeat (outside Settings), t theme, f favourite |
| R | rescan library (with confirm); on Settings screen `Shift-R` resets **all** settings (with confirm) |
| a / A | enqueue / insert right after the currently playing entry (with shuffle on it is queued at the shuffle tail, not guaranteed next — the toast says so) |
| d / J / K / o | remove the selected track from its playlist (with confirm); on the Playlists tab `d` deletes the selected playlist instead (with confirm); `J` / `K` move the queue entry down / up; `o` cycles sort |
| / | search (`s` also opens search on the online screen) |
| 1-9 | screens: home, library, search, queue, player, lyrics, eq, online, settings |
| 0 / ? | help screen (either key opens it; on it, `0` / `?` / `q` / esc return; `j`/`k`, `PgUp`/`PgDn`, `g`/`G`, Home/End scroll) |
| e / l | equalizer / lyrics (from the player screen) |
| U | account (login / profile) |
| tab / shift-tab, esc | next / previous screen (tabs on EQ and account, sections on settings), back (queue and player screens also honour `esc`) |
| q | quit (with confirm) |
| EQ keys | `1 2 3` tab, `h l` band, `H L` +-5 bands, `u d` gain +-0.5 dB, `y t` Q, `p P` preset, `x X` reset band / all, `b` EQ bypass (on Effects: effects bypass), `o` / `s` export share code, `i` import share code, `c` capture reference, `v` / `M` match reference, `m` channel mode, `C` edit channel, `F2`-`F5` custom presets |
| account keys | `tab` / `shift-tab` tabs, `r` new QR code or send the SMS code, `i` / `enter` fetch the QR code, `l` logout (opens a confirmation dialog) |
| settings keys | `j`/`k` move row, `h`/`l` or left/right cycle value, `enter` edit / toggle / run action, `s` save, `r` reset the current section (with confirm), `shift-R` reset all settings (with confirm), `tab`/`shift-tab` switch section |
| queue / player keys | `j`/`k` move, `enter` jump to the queue entry, `d` remove the queue entry, `J`/`K` reorder, `c` clear queue (queue) or open queue (player), `esc` back |
| lyrics keys | `enter` jump to the line, `t` translation, `r` re-fetch (local read + online lookup), `esc` back |
| mouse | click sidebar / tabs / rows, double-click to play, drag EQ sliders and the progress bar, wheel to scroll (see [docs/mouse.md](docs/mouse.md)) |

## Equalizer parity

The plugin's behaviour is reproduced bug-for-bug where it is observable (see
[docs/research/moekoe-31band-eq-spec.md](docs/research/moekoe-31band-eq-spec.md) and
[docs/contracts.md](docs/contracts.md)): the summing-bus effects segment, the linear-phase gain
zeroing and compensation threshold, the decorative dynamic-EQ attack/release, the "missing dither
block means enabled" rule, and the exact ordering of the master chain. Documented deviations: the
Web Audio 4x `WaveShaper` true-peak clipper is implemented as a polyphase halfband oversampler with
the same Hermite soft-clip transfer curve, and the plugin's `ConvolverNode` reverb/brickwall
kernels are rendered with the same impulse responses using an FFT convolver.

Presets and share codes are interchangeable with the browser extension: EQ settings are stored as
the plugin's 21-key camelCase JSON, and `--export-eq` / `--import-eq` read and write that format.

## Layout

```
crates/mm-core      domain model: tracks, commands, events, config, EQ/preset definitions
crates/mm-audio     cpal output, symphonia decoding, resampling, queue, gapless/crossfade engine
crates/mm-dsp       31-band EQ, 23 effects, dynamics, linear phase, dynamic EQ, dither, meters
crates/mm-library   SQLite schema + FTS5, scanner, playlists, backup, folder watcher
crates/mm-lyrics    LRC/KRC parsing, karaoke timing, Simplified/Traditional conversion
crates/mm-provider  Kugou client: request signing, RSA/AES payloads, endpoint wrappers, login
crates/mm-secret    DPAPI secret storage (the only crate allowed to call Win32)
crates/mm-ui        ratatui screens, widgets, themes, keymap
crates/mm-app       binary: CLI, event loop, wiring
```

## Licence

GPL-3.0-or-later. Behavioural reference: EchoMusic (GPL-3.0) and the MoeKoe 31-band equalizer
plugin (GPL-3.0). No code is copied from either; the Rust implementation is original.
