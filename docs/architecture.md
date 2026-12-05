# MoreMusic architecture

## Process and threads

```
main thread                     player thread (feeder)         audio thread
-----------                     ----------------------         ------------
crossterm event loop   --cmd-->  decode -> resample -> DSP     cpal output callback
ratatui render loop    <--evt--  ring push (rtrb)         --->  ring pop + gain
keymap -> Action                meters / spectrum events       (no DSP, no locks)

worker threads: library scan, tag parsing, provider HTTP, lyrics fetch
```

- `mm-app` owns the `PlayerHandle` (command sender) and drains a
  `crossbeam_channel` of `PlayerEvent` once per tick.
- The cpal callback never allocates, never locks, never logs. It pops decoded
  frames from the lock-free ring (`rtrb`), applies the smoothed volume/mute
  gain, counts underruns and acknowledges the flush epoch. Everything it reads
  is a plain atomic (`AtomicU32` gain bits, `AtomicBool` mute/flush flags,
  `AtomicU64` frame counter); there is no `arc-swap` snapshot.
- The DSP chain (`mm_dsp::Chain`) runs on the player thread, about 200 ms ahead
  of the audible position, so the 31 cascaded biquads and the FFT analysers
  never run in the callback. This is a deliberate deviation from the earlier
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
  `r` on the lyrics screen re-runs it for the current track.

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
| `6` | Lyrics | synced LRC/KRC, karaoke highlight, translation toggle, load state (loading / no lyrics / failed + `r` re-fetch), origin label (local embedded / sidecar / online) in the footer |
| `7` | EQ | tabs: 31-band / effects / advanced (mirrors the plugin panel) |
| `8` | Online | provider browse: ranks, playlists, albums, account |
| `9` | Settings | all config sections, keymap editor, backup/restore |
| `U` | Account | concept-version QR / phone login, profile and VIP panel |
| `?` / `0` | Help | keymap cheatsheet, about, licences |

Eleven screens are reachable: the nine above on `1`-`9`, the account screen on
`U`/the sidebar, and help on `?` or `0` (both open the Help screen). `Screen::Scan` is an
unused variant - nothing navigates to it.

Every screen renders into a shared frame: left sidebar (screens), main pane,
right now-playing pane (cover + spectrum), bottom status/transport bar. The same
frame geometry feeds `mm_ui::mouse`, so clicks hit exactly what is drawn
(sidebar, tabs, rows, EQ sliders, progress bar, dialog buttons; wheel scrolls).

## Keymap (defaults)

Global (where the active screen does not claim the key): `space` play/pause,
`[`/`]` prev/next (`n`/`p` are the rebindable aliases), `+`/`-` volume,
`m` mute, `s` shuffle, `r` repeat, `t` theme, `f` favourite, `l` lyrics,
`e` EQ, `U` account, `/` search, `1`-`9` screens, `0`/`?` help screen,
`R` rescan, `Tab`/`Shift-Tab` cycle screens, `Esc` back, `q` quit (with confirm).

Player screen: `←`/`→` seek ±5 s (`Shift` ±30 s), `h` seek −5 s, `l` lyrics,
`↑`/`↓` volume, `c` queue. Seek is screen-local: `←`/`→` do not seek on the
other screens.

Lyrics screen: `j`/`k` or `↑`/`↓` browse, `Enter` jump to the line, `t`
translation, `r` re-fetch (re-read the local document, then ask the provider
again even if the earlier lookup failed), `Esc` back.

Lists: `j/k` or `↑/↓` move, `g/G` top/bottom, `Ctrl-d/u` page (library),
`Enter` play, `a` enqueue, `A` play next, `d` remove, `J/K` move queue entry,
`o` sort menu, `n` new playlist, `p` add to the first playlist, `z` rating,
`r` reload playlists, `y` backup.

EQ screen: `1/2/3` tab, `h/l` band, `H/L` band ±5, `u/d` gain ±0.5 dB,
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
