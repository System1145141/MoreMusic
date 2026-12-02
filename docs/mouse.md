# Mouse support

The TUI is keyboard-first, but the mouse works everywhere a pointer makes sense. Mouse capture is
enabled from `ui.mouse` (default `true`); `--no-mouse` and `ui.mouse = false` turn capture off so
the terminal keeps its native text selection. Keys keep working in both modes.

## Model

`mm_ui::handle_mouse(&mut AppState, MouseEvent) -> Vec<Action>` does the work:

1. `build_hit_map(area, &AppState)` computes the rectangles that are clickable on the current
   screen from the same geometry helpers the widgets render with (`tab_rects`, `row_rects`,
   `slider_rects`, `bar_rect`, `button_rects`, `list_rows`, `overlay_rect`), so a click never
   drifts from what is drawn.
2. The hit map returns `(Rect, Target)` pairs, where `Target` is one of:
   `Sidebar(Screen)`, `TabStrip { kind, index }` (`TabKind::Library | Eq | Online | Search | Account`),
   `ListRow { pane, index }` (`Pane::Library | Favorites | History | LibraryGrouped | Queue | Online |
   OnlineDetail | Search | SearchOnline`), `EqSlider { band }`, `Progress`, `DialogButton(index)`,
   `DialogInput`, `Dialog`, `HelpPanel`, `StatusBar`.
3. `handle_mouse` applies the target's behaviour and returns the same `Action` values the keyboard
   would produce; `mm-app` dispatches them through the normal action handler.

`AppState.viewport` is set by `render()` each frame and is the coordinate space for hit-testing.
Terminals smaller than 30x8 produce an empty hit map.

## Gestures

| Gesture | Effect |
| --- | --- |
| click sidebar row | open that screen (`Action::Navigate`) |
| click screen tab strip | switch tab in place |
| click list row | select it |
| double-click list row (within 400 ms) | activate it exactly like Enter: play the queue entry, jump to a queue row, open a playlist/album, play an online/search result |
| click / drag EQ slider | set that band's gain from the vertical position (=6..-6 dB, 0.5 dB steps); dragging keeps updating |
| click / drag progress bar | seek; updates are throttled to ~30 ms so a drag does not flood the player |
| click dialog 取消 / 确定 | `Action::Back` / `Action::Confirm` |
| click outside a dialog or help overlay | ignored (the layer below does not receive the click) |
| wheel over a list | move the selection by 3 rows (and scroll the window) |
| wheel over the EQ | nudge the focused band by one gain step |

## Deliberately not covered

- Account form fields (mobile number, SMS code) are keyboard only; there are no text-input hit
  targets yet.
- Scrollbar dragging, window resize by mouse, and drag-and-drop.
- The account QR code is not clickable (press `r` to refresh).
- Mouse capture is a terminal-wide switch: when it is on, selecting text requires Shift (or
  `--no-mouse`).

## Tests

`crates/mm-ui/src/mouse.rs` builds a real `TestBackend` frame and asserts the geometry and emitted
actions for: sidebar navigation, tab switching, row select + double-click play, EQ click and drag,
progress seek, dialog buttons, and wheel scrolling.
