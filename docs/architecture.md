# MoreMusic architecture

## Process and threads

```
main thread                     audio thread                worker threads
-----------                     ------------                --------------
crossterm event loop   --cmd-->  cpal output callback        library scan
ratatui render loop    <--evt--  (decode feeder thread)      tag parsing pool
keymap -> Action                DSP chain (in callback)      provider HTTP
                                spectrum tap -> UI           lyrics fetch
```

- `mm-app` owns the `PlayerHandle` (command sender) and drains a
  `crossbeam_channel` of `PlayerEvent` once per tick.
- The cpal callback never allocates, never locks, never logs. It reads a
  lock-free settings snapshot (`arc-swap`) and a decoded-sample ring buffer
  (`rtrb`).
- Track loading (open file, probe metadata, resolve provider URL) happens on the
  feeder thread; the callback only sees a ready `Source`.
- Library and provider work run on dedicated workers; results come back as
  events, so the UI never blocks on I/O.

## Runtime flow

1. `--selftest` path: no audio, no TUI, just linkage/config checks.
2. Normal start: load config -> open DB -> restore session -> create player ->
   enter alternate screen -> loop { draw, poll key (timeout = tick), drain events }.
3. Playback: UI sends `PlayerCommand`; player thread loads, decoded PCM flows
   through `mm_dsp::Chain`, output goes to cpal; metering/spectrum events go back.

## Screens

| key | screen | contents |
|---|---|---|
| `1` | Home | recently played, favourites, quick actions, library stats |
| `2` | Library | tabs: Tracks / Favourites / History / Albums / Artists / Playlists / Folders |
| `3` | Search | local search (FTS) + online provider tab |
| `4` | Queue | current queue, reorder, remove, jump |
| `5` | Player | big cover, progress, spectrum, transport |
| `6` | Lyrics | synced LRC/KRC, karaoke highlight, translation toggle |
| `7` | EQ | tabs: 31-band / effects / advanced (mirrors the plugin panel) |
| `8` | Online | provider browse: ranks, playlists, albums, account |
| `9` | Settings | all config sections, keymap editor, backup/restore |
| `U` | Account | concept-version QR / phone login, profile and VIP panel |
| `?` | Help | keymap cheatsheet, about, licences |

Every screen renders into a shared frame: left sidebar (screens), main pane,
right now-playing pane (cover + spectrum), bottom status/transport bar. The same
frame geometry feeds `mm_ui::mouse`, so clicks hit exactly what is drawn
(sidebar, tabs, rows, EQ sliders, progress bar, dialog buttons; wheel scrolls).

## Keymap (defaults)

Global: `space` play/pause, `←/→` seek ±5 s (`Shift` ±30 s), `[`/`]` prev/next,
`+`/`-` volume, `m` mute, `s` shuffle, `r` repeat, `f` favourite, `l` lyrics,
`e` EQ, `U` account, `/` search, `Tab`/`Shift-Tab` cycle screens, `Esc` back, `?` help,
`q` quit (with confirm).

Lists: `j/k` or `↑/↓` move, `g/G` top/bottom, `Ctrl-d/u` page, `Enter` play,
`a` enqueue, `A` play next, `d` remove, `J/K` move queue entry, `o` sort menu.

EQ screen: `1/2/3` tab, `h/l` band, `H/L` band ±5, `u/d` gain ±0.5 dB,
`y/t` Q ∓0.1, `p` preset picker, `x` reset band, `X` reset all, `b` bypass,
`i` import share code, `o` export share code, `c` capture reference,
`v` match reference, `Space` toggle effect/advanced switch.

All bindings are rebindable in `config.toml` under `[keys]`.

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

Deviations are documented in `docs/eq-parity.md` (WaveShaper 4x kernel replaced
by a polyphase halfband oversampler with the same transfer curve).
