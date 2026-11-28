# MoreMusic

A terminal (TUI) music player in Rust, built to cover most of **EchoMusic**'s feature set and to
reproduce the **MoeKoe 31-band equalizer plugin** exactly - all 31 bands, all 23 effects, all 35
presets, the share-code format and the plugin's quirks.

![status](https://img.shields.io/badge/status-M0--M5%20complete-brightgreen) ![tests](https://img.shields.io/badge/tests-383%20passing-brightgreen)

## What it does

| Area | Features |
| --- | --- |
| Playback | Local library + Kugou online streaming, gapless, equal-power crossfade, seek, speed 0.1-5x, 4 repeat modes, shuffle with history, ReplayGain-style normalization, device selection |
| Equalizer | 31 peaking bands (20 Hz - 20 kHz, +-6 dB, Q 0.1-18), stereo / left / right / independent / mid-side, linear-phase mode, dynamic EQ, 23 effects, 35 presets, custom presets, MEQ share codes |
| Master chain | DC filter, effects bus, crossfeed, stereo widener, loudness compensation, de-esser, true-peak limiter with 4x oversampling, TPDF dither, output gain, channel balance |
| Library | Recursive scan with tag reading and cover extraction, incremental rescan, folder watch, FTS5 search, albums/artists/playlists, favourites, ratings, history (1000 plays), backup/restore |
| Lyrics | LRC and KRC (word-level karaoke), sidecar or embedded, translation, offset, Simplified/Traditional conversion |
| Online | Kugou search, albums, playlists, ranks, account, stream URL resolution with quality selection |
| TUI | 10 screens, mouse-free keyboard flow, cover art (sixel/kitty/iTerm2/halfblocks), 64-bar spectrum, EQ curve, themes, configurable keys |

## Verified state

| Check | Result |
| --- | --- |
| `cargo test --workspace` | 383 passing, 0 failing (2 ignored: live-network, 5 000-track perf gate) |
| `cargo clippy --workspace --all-targets -D warnings` | clean |
| `scripts/smoke.sh` | indexes 2 files, EQ JSON round-trip, captures a 64-bin reference, lists devices |
| 31-band plugin parity | 5 golden tests against the plugin's own constants (frequencies, 35 presets, 23 effects, advanced defaults, JSON keys) |
| Local playback | 44.1 kHz WAV + 48 kHz FLAC via Bluetooth WASAPI, 0 underruns |
| Online playback | `--play-online 晴天 --seconds 5` -> trial rendition, 0 underruns, spectrum peak 0.86 |

## Install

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
| `--play-online <QUERY or HASH>` | search Kugou, resolve + download the first hit, play it headlessly, report underruns |
| `--seconds N` | how long `--play-online` plays (default 8) |
| `--capture [FILE]` | capture a 64-bin reference spectrum while a track plays |
| `--export-eq / --import-eq FILE` | read/write the plugin's 24-key EQ JSON |
| `--list-devices` | list output devices (`*` marks the default) |
| `--selftest` | print version, config dir, preset/band/effect counts |
| `--config-dir DIR`, `--theme NAME`, `--device NAME`, `--no-restore`, `--log-level L` | overrides |

`scripts/smoke.sh` / `scripts/smoke.ps1` run the headless end-to-end check in an isolated
`MOREMUSIC_HOME`; `scripts/check.sh` runs fmt + clippy `-D warnings` + the full test suite.

### Online playback and account tiers

Kugou resolves URLs per account tier. With no login the client receives the 128 kbit/s rendition and,
for member-only tracks, a ~60 s trial rendition - the request walks the same four shapes the official
client uses (`/v5/url` with album ids, with `IsFreePart=1`, and both again with bare ids) until one
returns a URL. The player reports the *delivered* quality rather than the requested one, and shows
`试听片段（N 秒）· 完整版需要会员` when the stream is shorter than the track.

## Keys

| Key | Action |
| --- | --- |
| space | play / pause |
| enter | play selection |
| j / k, arrows | move |
| h / l, left / right | seek -/+ 5 s (player), switch tab (library) |
| g / G | first / last |
| / | search |
| 1-9, 0 | screens: home, library, search, queue, player, lyrics, eq, online, settings, help |
| e | equalizer |
| l | lyrics |
| a | add to queue, s toggle shuffle, r cycle repeat, +/- volume, m mute |
| t | cycle theme, ? help, q quit |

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
the plugin's 24-key camelCase JSON, and `--export-eq` / `--import-eq` read and write that format.

## Layout

```
crates/mm-core      domain model: tracks, commands, events, config, EQ/preset definitions
crates/mm-audio     cpal output, symphonia decoding, resampling, queue, gapless/crossfade engine
crates/mm-dsp       31-band EQ, 23 effects, dynamics, linear phase, dynamic EQ, dither, meters
crates/mm-library   SQLite schema + FTS5, scanner, playlists, backup, folder watcher
crates/mm-lyrics    LRC/KRC parsing, karaoke timing, Simplified/Traditional conversion
crates/mm-provider  Kugou client: request signing, RSA/AES payloads, endpoint wrappers
crates/mm-ui        ratatui screens, widgets, themes, keymap
crates/mm-app       binary: CLI, event loop, wiring
```

## Licence

GPL-3.0-or-later. Behavioural reference: EchoMusic (GPL-3.0) and the MoeKoe 31-band equalizer
plugin (GPL-3.0). No code is copied from either; the Rust implementation is original.
