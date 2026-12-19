# Changelog

All notable changes to MoreMusic are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Fixed

- **Equalizer reverb** — the 2 s convolution impulse is now scaled by Web Audio's
  `ConvolverNode` equal-power normalisation (`normalize = true`, which the plugin never
  disables). Without it the wet branch ran at the raw impulse energy (~+30 dB broadband and
  far higher on the impulse's 1.5 kHz comb peaks), and the master limiter turned enabling the
  reverb slider into the reported piercing squeal.

- **Lyrics after a loop** — a repeat (single-track, a list wrap or a gapless restart)
  re-emits the track, and that `Track` event cleared the lyric pane while the
  remembered lookup stopped a second online request, so the lyrics never came back.
  Resolved online documents are now remembered per track (bounded, oldest evicted)
  and restored instantly on a restart; only a failed lookup stays unretried.

## [0.1.0] - 2026-12-18

First public release: milestones M0–M5 are complete.

### Added

- **Playback** — local library and Kugou online playback via `cpal` and `symphonia`
  (mp3, flac, ogg/vorbis, wav, m4a/mp4/aac, alac), gapless transitions, equal-power
  crossfade, seek, 0.1–5x speed, four repeat modes (off / all / one / shuffle) with shuffle
  history, ReplayGain-style loudness normalization (pre-gain plus track/album gain tags) and
  output device selection.
- **Progressive online playback** — mp3/flac/ogg/wav start playing from the growing cache
  file once 384 KiB have arrived; m4a/mp4/aac still download in full because their index sits
  at the end (`MOREMUSIC_NO_STREAMING=1` disables progressive playback).
- **31-band equalizer** — MoeKoe plugin parity: 31 peaking bands (20 Hz–20 kHz, ±6 dB,
  Q 0.1–18), stereo / left / right / independent / mid-side channel modes, linear-phase mode,
  dynamic EQ, 23 effect sliders (21 audible plus output gain and stereo balance), 35 presets,
  custom presets, MEQ share codes and the plugin's 21-key EQ JSON import/export.
- **Master chain** — DC high-pass → 31-band EQ → dynamic EQ → effects bus → loudness
  maximizer → master limiter → 4x true-peak limiter → ceiling → pan → TPDF dither.
- **Library** — recursive scan with tag reading and cover extraction, incremental rescan,
  folder watching, SQLite FTS5 search (including CJK), albums / artists / playlists,
  favourites, ratings, history (1000 plays), prune-missing and backup/restore.
- **Lyrics** — LRC and KRC (word-level karaoke), sidecar or embedded, translation, offset,
  Simplified/Traditional conversion, and online Kugou lookup (rendition hash or
  artist + title + duration; KRC preferred; optional save alongside the file) with `r` to
  re-fetch.
- **Online** — Kugou search, albums, playlists, ranks, stream URL resolution with quality
  selection, and account playlists (云歌单) with public-original fallback for collected copies.
- **Account** — Kugou concept-version login via QR code or phone + SMS, DPAPI-protected
  credentials, profile/VIP display and token refresh.
- **TUI** — EchoMusic-style shell (sidebar, main content, three-row player bar), nine
  destinations on number keys, merged now-playing page with cover, lyrics and spectrum,
  keyboard and mouse input, sixel/kitty/iTerm2/halfblock cover art, EQ curve, themes and a
  configurable keymap.
- **CLI** — `--scan`, `--play-online`, `--fetch-lyric`, `--capture`, `--export-eq`,
  `--import-eq`, `--login-qr`, `--login-status`, `--whoami`, `--logout`, `--user-playlists`,
  `--playlist-songs`, `--list-devices`, `--selftest` and configuration overrides.
- **Tooling and docs** — GitHub Actions CI (fmt, clippy and tests on Windows and Linux),
  tag-triggered release workflow with prebuilt Windows/Linux binaries, changelog-driven
  release notes, and architecture, contract, parity, mouse and login documentation.

[Unreleased]: https://github.com/System1145141/MoreMusic/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/System1145141/MoreMusic/releases/tag/v0.1.0
