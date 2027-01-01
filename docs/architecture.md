# MoreMusic architecture

## Process and threads

```
main thread                     player thread (feeder)         audio thread
-----------                     ----------------------         ------------
crossterm event loop   --cmd-->  decode -> time-stretch -> resample -> DSP   cpal / WASAPI-exclusive callback
ratatui render loop    <--evt--  ring push (rtrb)         --->  ring pop + gain
keymap -> Action                meters / spectrum events       (no DSP, no locks)

worker threads: library scan, tag parsing, provider HTTP, lyrics fetch
```

- `mm-app` owns the `PlayerHandle` (command sender) and drains a
  `crossbeam_channel` of `PlayerEvent` once per tick.
- The output callback never allocates, never locks, never logs. It pops decoded
  frames from the lock-free ring (`rtrb`), applies the smoothed volume/mute
  gain and the parameterised fade gate (`FadeEnvelope`; `audio.pauseFadeMs` for
  pause/resume/stop, `audio.startFadeMs` for start-of-track, default 12 ms, 0 =
  immediate), counts underruns and acknowledges the flush epoch. Everything it reads is a plain
  atomic (`AtomicU32` gain bits, `AtomicBool` mute/flush flags, `AtomicU64`
  frame counter); there is no `arc-swap` snapshot. On Windows with
  `audio.exclusive` on, the stream comes from `mm-platform`'s WASAPI exclusive
  backend; a busy/unsupported device falls back to the cpal shared stream with
  a warning, and the status bar shows 独占/共享.
- The feeder publishes whole stereo blocks. A short read silences the missing
  tail and leaves any newly published frames for the next callback. CPAL
  underruns keep the current device and decoder. On Linux the same recovery
  applies to ALSA I/O errors from `snd_pcm_avail_delay`. The player waits for
  a data callback for up to two device periods or 500 ms, whichever is longer.
  Repeated errors without progress share one deadline. A disconnected device
  or invalidated stream triggers immediate fallback to the default output.
- The feeder normally queues 200 ms and reserves room for two device buffers
  when that takes more, up to 96,000 stereo frames. A backend underrun or a
  dry playback ring raises the target to at least 400 ms within that limit.
  After 10 seconds without another underrun the extra audio drains naturally.
  Waiting for more download data and draining the end of a track do not count
  as missed refills. Playback time advances only for consumed audio frames.
- The DSP chain (`mm_dsp::Chain`) runs on the player thread, normally 200 ms ahead
  of the audible position, so the 31 cascaded biquads and the FFT analysers
  never run in the callback. Playback speed is time-stretched before sample-rate
  conversion (`mm-audio::tempo`: WSOLA 0.5–2.0×, phase vocoder outside, 1.0×
  bypass), so pitch is preserved; gapless/crossfade/natural transition (energy-
  envelope guided overlap) happen in the feeder before the ring; the segment
  window of CUE virtual tracks is clipped at the decoder. A local IR convolution
  spatial stage sits after the loudness maximizer and before the master limiter
  (bypassed bit-exactly when disabled/wet=0); an optional external C-ABI DSP
  provider (`mm-dsp-host`, loaded from `<config-dir>/dsp-providers/`) runs before
  the limiter/true-peak/dither safety tail and falls back to the built-in chain
  on failure. This is a deliberate deviation from the earlier
  "chain inside the callback" wording: the audible result and the pre/post-EQ
  spectrum taps are identical.
- Track loading (open file, probe metadata, resolve provider URL) happens on the
  feeder thread; the callback only sees ready samples.
- Library and provider work run on dedicated workers; results come back as
  events, so the UI never blocks on I/O.
- Lyrics have their own pipeline on top of the provider worker: a track whose
  local document has no timing (or an online track) spawns one detached thread
  that builds a `LyricRequest` — the rendition hash from the encoded `TrackId`
  for online tracks, artist + title + duration for local ones — calls
  `lyric_for`, parses the answer with `parse_online` (KRC wins over LRC), applies
  the `lyrics.*` settings and optionally writes `<stem>.krc`/`<stem>.lrc` next
  to the file. The result comes back as `ProviderEvent::Lyrics(LyricsResult)`
  and is dropped when its key no longer matches the track on screen
  (`App::lyrics_pending`), so a slow answer cannot overwrite newer lyrics.
  `lyrics.fetchOnline` gates the whole path and `lyrics.saveOnline` the write;
  `r` on the lyrics screen re-runs it for the current track. A manually chosen
  lyric version (lyrics search modal, `s`) is stored per track identity in the
  library kv store and preferred over automatic matching until `Ctrl+R` clears
  it; per-track lyric offsets live in the same kv store and stack with the
  global offset, and `lyrics.filterRegex` hides matching lines. Conversion uses
  the six OpenCC profiles and is always re-derived from the untouched source
  document, including for copy/export. Streaming stalls are detected in
  `GrowableFile` (10 s timeout), reported as `PlayerEvent::StreamStalled` without
  failing the track, and retried by `mm-app::stream_recovery` with a
  cache-bypassing URL refresh; multi-bucket resume positions are tracked per
  album/playlist/artist context and persisted separately from `session.json`.

## Runtime flow

1. `--selftest` path: no audio, no TUI, just linkage/config checks.
2. Normal start: load config -> open DB -> restore session -> create player ->
   enter alternate screen -> loop { draw, poll key (timeout = tick), drain events }.
3. Playback: UI sends `PlayerCommand`; player thread loads, decoded PCM flows
   through `mm_dsp::Chain`, output goes to cpal; metering/spectrum events go back.

## Screens

| key | destination | contents |
|---|---|---|
| `1` | 推荐 (Home) | greeting, quick actions, recent tracks |
| `2` | 探索发现 (Online) | tabs: 排行榜 / 我的歌单 (专辑 is hidden until an album listing source exists; `s`/`/` opens the Search screen's 在线 tab) |
| `3` | 我最喜爱 (Favorites) | favourite tracks |
| `4` | 本地音乐 (Library) | tabs: 曲目 / 专辑 / 艺术家 / 文件夹 |
| `5` | 播放历史 (History) | recently played |
| `6` | 自建歌单 (Playlists) | local playlists and their tracks |
| `7` | 播放队列 (Queue, floating window) | current queue, reorder, remove, jump |
| `8` | 均衡器 (EQ, floating window) | tabs: 31-band / effects / advanced (mirrors the plugin panel) / 空间音效 (local IR spatial effect, v0.5.0) |
| `9` | 设置 (Settings, floating window) | 8 sections: 音频 / 播放 / 音乐库 / 界面 / 歌词 / 在线服务 / 快捷键 / 关于; keymap editor; backup v2 export/restore (scrubbed settings + `library.roots` + playlists/favourites/history/ratings; v1 still imports; no index/cover cache). The focused row's hint is drawn at the bottom of the pane; `library.indexEmbeddedLyrics` has its row back (M3-08), `library.writeTags` was removed in favour of the tag editor. See [settings.md](settings.md) |
| `l` / bar | 正在播放 (NowPlaying) | square cover, lyrics, full-width spectrum |
| `U` | 账号 (Account, floating window) | concept-version QR / phone login, profile and VIP panel |
| `?` / `0` | 帮助 (Help, floating window) | keymap cheatsheet, about, licences |

The shell is EchoMusic-style: a left sidebar (24 columns at ≥100 columns, a 4-column
icon rail at 80-99, and a one-row section strip below 80), a full-width content area,
and a bottom player bar (3 rows at ≥26 terminal rows, 2 rows below that; the
square thumbnail stays in both forms at ≥70 columns). The old right "now playing"
pane is gone. The sidebar shows the six sections, the local playlist list and a
two-row tool grid (search / queue / EQ / settings / account / help). Section tabs are
the only tab strips inside the content area: 本地音乐 has four, 探索发现 has two.

The merged now-playing page is the only surface with the big cover: a pixel-square
cover (computed from the picker's cell size) on the left, the lyrics pane on the right
and a full-width spectrum strip above the player bar. At 80 columns (76 content cells
beside the compact sidebar) the cover shrinks to at most 24 cells so the lyrics keep
at least half the width; a pane narrower than 76 cells omits the cover. `Screen::Player` and
`Screen::Lyrics` stay as legacy render aliases of this page and are no longer
navigation targets; `Screen::Scan` is still unused.

The six sidebar tools (search, queue, EQ, settings, account, help) open as floating
windows over the content area instead of replacing the page: they never cover the
sidebar or player bar, one instance per tool can be open at once alongside others,
and the focused window owns the keyboard while unconsumed global playback keys keep
working. A second trigger of the focused tool closes it; a trigger of a window that
is open but unfocused raises and focuses it; `Esc` closes the focused window first
(leaving an inline text edit first), then falls through to the normal back stack.
Clicking a window raises/focuses it, clicking elsewhere blurs it without closing.
The title bar drags a window inside the content area and its `✕` closes it. Default
sizes are percentages of the content area (search 70%×70%, queue 45%×75%, EQ
85%×85%, settings 80%×80%, account 65%×75%, help 70%×80%), centred and cascaded by
two columns / one row when they overlap; a rect that no longer fits is clamped or
filled to the content area. Only each tool's last `{x, y, width, height}` is saved
in `session.windows`; which windows were open is not restored, and an old saved
screen or `ui.startScreen` naming a tool falls back to Home. Stacking order, focus
and geometry live in `AppState::{windows, window_focus, window_rects}` with the
math in `mm_ui::window`.

Every screen renders into the shared frame: sidebar, content, player bar. The same
geometry feeds `mm_ui::mouse`, so clicks hit exactly what is drawn (sidebar sections
and playlists, content tabs and rows, floating window chrome and content, the bar's
cover/transport/progress/volume, dialog buttons; wheel scrolls).

## Keymap (defaults)

Global (outside a text field or dialog): `space` play/pause, `[`/`]` prev/next
(`n`/`p` are the rebindable defaults; screen-local actions still take precedence),
`+`/`-` volume, `m` mute, `s` shuffle, `r` repeat, `t` theme, `f` favourite,
`l` now-playing page, `e` EQ, `U` account, `/` search, `1`-`9` the nine
destinations above (`7`/`8`/`9` toggle their windows), `0`/`?` Help, `R` rescans when library roots exist (otherwise opens the add-folder
dialog), `Esc` closes the focused window or goes back, `q` quit (confirm).
`Tab`/`Shift-Tab` switch the active section's inner tabs; they no longer cycle
screens. Screen-local actions that still own a global letter keep precedence
(pending consolidation).

Now playing (`l` or the player-bar cover/title): `j`/`k` or `↑`/`↓` browse the
lyrics, `Enter` seek to the line, `t` translation, `r` re-fetch (re-read the local
document, then ask the provider again even if the earlier lookup failed), `Esc`
back. The player bar owns transport; legacy `Screen::Player` still accepts
`←`/`→` seek and `c` queue when set directly.

Lists: `j/k` or `↑/↓` move, `g/G` top/bottom, `Ctrl-d/u` page (library),
`Enter` play, `a` enqueue, `A` play next, `d` remove (confirm), `J/K` move a queue
entry or an open-playlist track, `o` cycles the sort key (direction flips on the
active key), `n` new playlist, `p` adds the selected track to a playlist chosen from
the picker, `z`/`Z` rating up/down, `r` reloads playlists (on 我最喜爱 it reloads
我喜欢), `y` exports a backup v2 JSON into `<config-dir>/backups/` (settings +
library roots + user data), `i` opens the M3U/M3U8/PLS import dialog (library and
playlists screens), `E` opens the single-file tag editor modal on a local track
(↑↓/j/k or mouse rows, Enter edits/saves, Ctrl+S saves, Esc cancels; CUE virtual
and remote tracks are rejected). CUE sheets found while scanning become virtual
tracks right after their INDEX 01 and stop at the next track's INDEX 01; the
image is not listed as a standalone single and the detail pane shows
`[CUE start–end]`. See [formats.md](formats.md) for the decode/scan matrix.

EQ screen: `Tab` tabs, `h/l` band, `H/L` band ±5, `u/d` gain ±0.5 dB,
`y/t` Q ∓0.1, `p/P` preset, `x` reset band, `X` reset all, `b`/space bypass,
`o`/`s` export share code, `i` import share code, `c` capture reference,
`v`/`M` match reference, `m` channel mode, `C` editing channel, `F2`-`F5`
custom presets, `Enter` apply the current preset. On the effects tab `h/l`
(also arrows, `u/d`) nudge the focused slider, `x` resets it and `p` cycles it;
on the advanced tab `h/l` nudge the row, `space`/`Enter` activate it and `r`
resets the whole EQ.

Account screen: `Tab`/`Shift-Tab` switch tabs, `r` refreshes the QR code or
sends the SMS code, `i`/`Enter` fetches a QR code, `l` logs out.

All of the ids in `DEFAULT_BINDINGS` (`playPause`, `next`, `prev`, `volumeUp`,
`volumeDown`, `mute`, `shuffle`, `repeat`, `theme`, `favorite`, `search`,
`lyrics`, `eq`, `help`, `quit`, `rescan`) are rebindable in `config.toml` under
`[keys]`; the screen-local keys above are fixed.

## EQ UI parity targets (from the plugin)

- 31 vertical sliders, logarithmic frequency axis, ±6 dB with 0.5 dB steps,
  Q editable per band (0.1–18.0).
- Preset dropdown with all 35 factory presets + user presets (create, rename,
  delete, duplicate-name rejection with the plugin's error text).
- Channel mode selector (stereo / left / right / independent) with per-channel
  gain+Q editing in independent mode; mid/side mode with separate mid/side gains.
- Effects tab: 4 categories, 23 sliders 0–100, per-slider reset, master toggle.
- Advanced tab: dynamic EQ (threshold/ratio/attack/release + enable), linear
  phase (with the plugin's refusal inside mid/side), DC filter, dither, true-peak
  limiter, reference capture/match, share-code import/export, full reset.
- Spectrum display: 64 log bars plus the 31-point EQ curve.

Deviations are documented in `docs/parity.md` (WaveShaper 4x kernel replaced
by a polyphase halfband oversampler with the same transfer curve).
