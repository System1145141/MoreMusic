//! Scrollable details for the most recent library scan.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Clear, Paragraph};
use unicode_width::UnicodeWidthChar;

use crate::theme::Theme;
use crate::widgets;

/// The report text and its scroll position when open.
pub struct ScanReportView {
    rows: Vec<String>,
    offset: Option<usize>,
}

impl ScanReportView {
    /// Store a report for the user to open on demand.
    pub fn new(rows: Vec<String>) -> Self {
        Self { rows, offset: None }
    }

    /// Whether the report currently owns input.
    pub fn is_open(&self) -> bool {
        self.offset.is_some()
    }

    /// Open the report at the top.
    pub fn open(&mut self) {
        self.offset = Some(0);
    }

    pub(crate) fn close(&mut self) {
        self.offset = None;
    }

    pub(crate) fn scroll(&mut self, delta: isize) {
        if let Some(offset) = self.offset.as_mut() {
            *offset = offset.saturating_add_signed(delta);
        }
    }

    pub(crate) fn jump_to(&mut self, end: bool) {
        self.offset = Some(if end { usize::MAX } else { 0 });
    }
}

pub(crate) fn rect(area: Rect) -> Rect {
    let body = Rect {
        height: area
            .height
            .saturating_sub(widgets::player_bar::bar_height(area.height)),
        ..area
    };
    widgets::modal(body, 100, body.height.saturating_sub(2))
}

pub(crate) fn close_rect(area: Rect) -> Rect {
    crate::window::close_rect(rect(area))
}

pub(crate) fn page_height(area: Rect) -> usize {
    usize::from(rect(area).height.saturating_sub(3).max(1))
}

pub(crate) fn render(frame: &mut Frame, area: Rect, report: &mut ScanReportView, theme: &Theme) {
    let Some(offset) = report.offset.as_mut() else {
        return;
    };
    let area = rect(area);
    frame.render_widget(Clear, area);
    let block = theme.block("最近扫描报告", true);
    let inner = block.inner(area);
    frame.render_widget(block.style(theme.base()), area);
    let close = crate::window::close_rect(area);
    frame.render_widget(Paragraph::new(" ✕ ").style(theme.dim_style()), close);
    if inner.width < 2 || inner.height < 2 {
        return;
    }

    let body = Rect {
        height: inner.height - 1,
        ..inner
    };
    let width = usize::from(body.width);
    let lines = wrapped_rows(&report.rows, width);
    let page = usize::from(body.height);
    *offset = (*offset).min(lines.len().saturating_sub(page));
    let visible: Vec<_> = lines
        .iter()
        .skip(*offset)
        .take(page)
        .map(|line| Line::raw(*line))
        .collect();
    frame.render_widget(Paragraph::new(visible), body);
    let footer = format!(
        "{}–{}/{}  ↑↓ PgUp/PgDn  Esc 关闭",
        (*offset + 1).min(lines.len()),
        (*offset + page).min(lines.len()),
        lines.len()
    );
    frame.render_widget(
        Paragraph::new(widgets::text::truncate(&footer, width)).style(theme.dim_style()),
        Rect::new(inner.x, body.bottom(), inner.width, 1),
    );
}

fn wrapped_rows(rows: &[String], width: usize) -> Vec<&str> {
    let mut lines = Vec::new();
    for row in rows.iter().flat_map(|row| row.split('\n')) {
        let mut start = 0;
        let mut columns = 0;
        for (index, ch) in row.char_indices() {
            let cells = ch.width().unwrap_or(0);
            if columns + cells > width {
                lines.push(&row[start..index]);
                start = index;
                columns = 0;
            }
            columns += cells;
        }
        lines.push(&row[start..]);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mouse::Target;
    use crate::{Action, AppState, Keymap, Screen, build_hit_map, handle_key, handle_mouse};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };

    fn report() -> ScanReportView {
        ScanReportView::new(
            (0..50)
                .map(|index| format!("scan item {index:02}"))
                .collect(),
        )
    }

    fn draw(state: &mut AppState) -> String {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| crate::render(frame, state)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    fn key(state: &mut AppState, code: KeyCode) -> Vec<Action> {
        handle_key(
            state,
            KeyEvent::new(code, KeyModifiers::NONE),
            &Keymap::default(),
        )
    }

    fn mouse(state: &mut AppState, kind: MouseEventKind, area: Rect) -> Vec<Action> {
        handle_mouse(
            state,
            MouseEvent {
                kind,
                column: area.x + area.width / 2,
                row: area.y,
                modifiers: KeyModifiers::NONE,
            },
        )
    }

    #[test]
    fn scan_report_keyboard_opens_scrolls_closes_and_reopens() {
        let mut state = AppState::default();
        key(&mut state, KeyCode::F(7));
        assert!(
            state
                .toast
                .as_ref()
                .is_some_and(|(text, _)| text.contains("还没有扫描报告"))
        );
        assert!(!state.scan_report_open());

        state.scan_report = Some(report());
        key(&mut state, KeyCode::F(7));
        assert!(draw(&mut state).contains("scan item 00"));
        key(&mut state, KeyCode::PageDown);
        assert!(!draw(&mut state).contains("scan item 00"));
        key(&mut state, KeyCode::End);
        assert!(draw(&mut state).contains("scan item 49"));
        key(&mut state, KeyCode::Home);
        assert!(draw(&mut state).contains("scan item 00"));

        assert!(matches!(
            key(&mut state, KeyCode::Char(' ')).as_slice(),
            [Action::None]
        ));
        key(&mut state, KeyCode::Esc);
        assert!(!state.scan_report_open());
        key(&mut state, KeyCode::F(7));
        assert!(state.scan_report_open());
        key(&mut state, KeyCode::F(7));
        assert!(!state.scan_report_open());
    }

    #[test]
    fn scan_report_mouse_uses_home_shortcut_and_blocks_player_bar() {
        let mut state = AppState {
            screen: Screen::Home,
            ..AppState::default()
        };
        draw(&mut state);
        let index = crate::QUICK_ACTIONS.len() - 1;
        let shortcut = Target::QuickAction(index);
        let find_rect = |state: &AppState, target| {
            build_hit_map(state.viewport, state)
                .into_iter()
                .find_map(|(rect, candidate)| (candidate == target).then_some(rect))
        };
        assert!(find_rect(&state, shortcut).is_none());

        state.scan_report = Some(report());
        let rendered = draw(&mut state);
        assert!(rendered.contains("F7"));
        let open = find_rect(&state, shortcut).expect("visible Home shortcut");
        let volume = find_rect(&state, Target::Volume).expect("player volume target");
        mouse(&mut state, MouseEventKind::Down(MouseButton::Left), open);
        assert!(state.scan_report_open());

        let panel = find_rect(&state, Target::ScanReport).expect("report panel");
        mouse(&mut state, MouseEventKind::ScrollDown, panel);
        let rendered = draw(&mut state);
        assert!(rendered.contains("scan item 03"));
        assert!(!rendered.contains("scan item 00"));
        assert!(matches!(
            mouse(&mut state, MouseEventKind::ScrollUp, volume).as_slice(),
            [Action::None]
        ));
        assert!(state.scan_report_open());

        let close = find_rect(&state, Target::ScanReportClose).expect("report close button");
        mouse(&mut state, MouseEventKind::Down(MouseButton::Left), close);
        assert!(!state.scan_report_open());
    }

    #[test]
    fn scan_report_wraps_long_path_by_display_width() {
        let rows = ["目录/wav-file\n下一行".to_string()];
        assert_eq!(wrapped_rows(&rows, 6), ["目录/w", "av-fil", "e", "下一行"]);
    }
}
