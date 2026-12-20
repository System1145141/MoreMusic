# Changelog

All notable changes to MoreMusic are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **First-run folder setup** — with no library folders configured, `R` (or the Home
  扫描快捷操作) opens an 添加音乐目录 dialog and reopens it with the typed text on a
  missing path; confirming saves, watches and scans the folders immediately. Empty
  Home and Library states point at this flow instead of reporting a zero-file scan.
- **Playlist picker** — `p` on a track opens a chooser listing every local playlist
  (↑↓ / j/k, Enter, mouse-clickable options + 添加) instead of always adding to the
  first playlist; the toast names the destination playlist.
- **Search paging controls** — online search gains `p` for the previous page (the
  online tab claims `n`/`p`; on the local tab they remain next/prev track), and a
  truncated local search (200-row cap) now says so in the header and toast.

### Changed

- **Home shelves** — 最近播放 now reads the play history, de-duplicates repeated plays
  and updates live when a local track starts; 我的收藏 mirrors the favourites table
  instead of `rating >= 4`. 快捷操作 rows show the real (rebindable) key labels and
  can be clicked.
- **Online screen** — `s` / `/` opens the Search screen's 在线 tab with the query box
  focused (the old hidden `online.editing` input never rendered); the empty 专辑 tab
  is hidden; footer hints say `Tab 切换`; online pagination ignores `has_more = false`
  and in-flight requests, and the search header shows 加载中.
- **Settings & queue** — `1`-`8` jump between settings sections; rebinding a key
  updates the Help overlay and Home quick-action labels immediately; `d` in the queue
  now asks for confirmation like playlist removal; `Shift-Z` steps a rating down.
- **Narrow terminals** — 80×24 keeps the player-bar thumbnail and a 24-cell cover on
  the now-playing page (previously no cover appeared below 80 content columns / 26 rows).

### Fixed

- **Home data sources** — 最近播放 was the tail of the sorted library and 我的收藏 was
  rating-filtered, so both disagreed with the library views.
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
