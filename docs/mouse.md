# Mouse support

The TUI is keyboard-first, but the mouse works everywhere a pointer makes sense. Mouse capture is
enabled from `ui.mouse` (default `true`); `--no-mouse` and `ui.mouse = false` turn capture off so
the terminal keeps its native text selection. Keys keep working in both modes.

## Model

`mm_ui::handle_mouse(&mut AppState, MouseEvent) -> Vec<Action>` does the work:

1. `build_hit_map(area, &AppState)` computes the rectangles that are clickable on the current
   screen from the same geometry helpers the widgets render with (`tab_rects`, `row_rects`,
   `slider_rects`, `bar_rect`, `button_rects`, `sidebar::layout`, `player_bar::hits`,
   `now_playing::layout`, `lyrics::window`), so a click never drifts from what is drawn.
2. The hit map returns `(Rect, Target)` pairs, where `Target` is one of:
   `Sidebar(Screen)`, `TabStrip { kind, index }` (`TabKind::Library | Eq | Online | Search |
   SearchCategory | Recommend | Account`),
   `ListRow { pane, index }` (`Pane::Library | Favorites | History | LibraryGrouped | Queue | Online |
   OnlineDetail | Search | SearchOnline | Home | Lyrics | Settings | SettingsSection`),
   `CommentRow(index)` / `MvRow(index)` (online comments and MV modals),
   `OnlineDivider` (the draggable divider between the online list and detail panes),
   `EqSlider { band }`, `EqEffect { index }`, `EqPreset { index }` /
   `EqCustomPreset { index }` (click a built-in or custom preset chip on the Bands tab to apply it),
   `AdvancedRow(AdvancedKey)`, `Progress`,
   `NowPlaying`, `SidebarPlaylist(index)`, `QuickAction(index)`, `DialogButton(index)`,
   `DialogOption(index)`, `DialogInput`, `Dialog`, `TagEditorRow(index)`,
   `TagEditorButton(index)` (0 = 保存, 1 = 取消), `HelpPanel`, `Status`, `Transport`,
   `Volume`, `Blocked`.
3. `handle_mouse` applies the target's behaviour and returns the same `Action` values the keyboard
   would produce; `mm-app` dispatches them through the normal action handler.

`AppState.viewport` is set by `render()` each frame and is the coordinate space for hit-testing.
Terminals smaller than 30x8 produce an empty hit map.

### Modality

A dialog, the scan report, the tag editor modal, the online comments/MV modals or the in-place help overlay owns
every click and wheel event while it is open. When any is open the map ends with a full-frame
`Target::Blocked` beneath the overlay's own targets,
so anything the modal does not claim itself (sidebar rows, tabs, lists, the status bar) lands on
the blocker and is ignored — it can never reach the screen underneath.

## Gestures

| Gesture | Effect |
| --- | --- |
| click a sidebar section or tool | open that destination (`Action::Navigate`) |
| click a local playlist in the sidebar | open 自建歌单 with that playlist selected |
| click a content tab strip | switch the section's inner tab in place (including the seven 探索发现 sections, the 推荐 sub-strip and the search category strip; clicking a search category re-runs the current query) |
| click a comments modal row / double-click it | select the comment / open its floor replies and request page 1 |
| click an MV modal row / double-click it | select the MV / load its metadata detail |
| click outside the comments or MV modal | close that modal (`Target::Blocked`) |
| click a Home quick action | run the same action as its displayed key (folder/rescan prompt, EQ, search, help, or latest scan report after a scan) |
| wheel over the scan report / click `✕` | scroll the report / close it |
| click a chooser option (playlist picker) | select that playlist; click 添加 (or press Enter) to confirm |
| click the player-bar cover or title | open the merged now-playing page |
| click the player-bar loop glyph | cycle 顺序 → 列表循环 → 单曲循环 → 随机 (`r` walks the same cycle) |
| click list row | select it. Clicking a search result also moves keyboard focus out of the text field. |
| double-click list row (within 400 ms) | activate it exactly like Enter: play the queue entry, jump to a queue row, open a playlist/album, play an online/search result |
| click a lyric line | select it, seek to its timestamp and leave follow mode (manual browsing) |
| click / drag EQ band slider | set that band's gain from the vertical position (=6..-6 dB, 0.5 dB steps); dragging keeps updating |
| click / drag EQ effect bar | set that effect slider (0-100) from the horizontal position of its bar; dragging keeps updating |
| click an advanced row / double-click (within 400 ms) | select the row / activate it like Enter (toggle, open, reset) |
| click / drag the progress bar in the player bar | seek; updates are throttled to ~30 ms so a drag does not flood the player. A stream with no known duration (`duration_ms == 0`) ignores the click instead of jumping to 0:00 |
| click / drag the divider between the 探索发现 list and detail panes | move the split live. Both panes keep at least a quarter of the body width, so dragging cannot collapse either pane; the chosen position lasts until the app exits |
| click the transport glyphs in the player bar | play / pause (`PlayerCommand::Toggle`) |
| click the loop button in the player bar | cycle the repeat mode exactly like `r` (顺序 → 列表循环 → 单曲循环 → 随机), show the new mode as a toast and persist it to `playback.repeat`; the button is painted with the current glyph (dim when looping is off) and keeps the same rect for every mode |
| click / drag the volume readout in the player bar | set the volume from the horizontal position; dragging keeps updating |
| wheel over the player bar | volume ±5% (`PlayerCommand::SetVolume`) — over any part of the bar |
| wheel over a list | move the selection by 3 rows (and scroll the window) |
| wheel over the lyrics | leave follow mode and move the selection by 3 lines |
| wheel over the EQ bands / effects | nudge the focused band by one gain step / the effect row under the wheel by 5 points |
| wheel over the help panel | scroll the help page by 3 rows |
| click dialog 取消 / 确定 | `Action::Back` / `Action::Confirm` |
| click anywhere outside a dialog | ignored (the dialog is modal; nothing below receives it) |
| click outside the in-place help overlay | closes the overlay without clicking through |
| click a dialog's text input | ignored (the field is always the keyboard focus while a dialog is open) |
| click a tag editor row / double-click it | select that field row / start editing it (Enter commits; typing edits) |
| click tag editor 保存 / 取消 | emit `Action::SubmitTagEdit(Box<TagEditSubmission>)` (the modal stays open until the app answers) / close the modal |
| click anywhere on the Help screen | closes it (`Esc`-like `back()`); the in-place overlay instead stays open on a click on its panel |

## Deliberately not covered

- Account form fields (mobile number, SMS code) are keyboard only; there are no text-input hit
  targets yet.
- Scrollbar dragging, window resize by mouse, and drag-and-drop.
- The account QR code is not clickable (press `r` to refresh).
- Clicking inside a dialog's text field does not move the caret; Left/Right/Home/End and Backspace
  work on the keyboard and the caret is drawn inside the field.
- Mouse capture is a terminal-wide switch: when it is on, selecting text requires Shift (or
  `--no-mouse`).

## Tests

`crates/mm-ui/src/mouse.rs` builds a real `TestBackend` frame and asserts the geometry and emitted
actions for: sidebar section/playlist/tool navigation, content tab switching, row select +
double-click play, EQ band click and drag, EQ effect bar click and drag, EQ advanced row select
and activate, player-bar progress seek (and the no-duration guard plus a stable bar rect while
the position label grows), the bar split into cover / transport / loop / progress / volume targets
with volume click, drag and wheel, the loop button cycling every repeat mode with a fixed rect, the online divider
dragging with minimum/maximum clamping and updated detail-row hit targets, Home quick-action clicks, playlist-chooser option selection + confirm, dialog buttons, modal dialog and help swallowing outside clicks and
wheel events, now-playing lyric click-to-seek with follow/unfollow and footer-row exclusion,
and the tag editor modal's row selection + 保存/取消 buttons.
