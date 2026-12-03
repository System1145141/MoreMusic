//! Help overlay: every binding grouped by screen.

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use crate::theme::Theme;
use crate::widgets::{self, text};

/// One group of bindings.
pub struct Group {
    /// Group heading, e.g. "全局".
    pub title: String,
    /// Key/label pairs.
    pub rows: Vec<(String, String)>,
}

/// Draw the help screen.
pub fn render(frame: &mut Frame, area: Rect, groups: &[Group], theme: &Theme, version: &str) {
    let block = theme.block("帮助", false);
    let inner = block.inner(area);
    frame.render_widget(Paragraph::new("").block(block).style(theme.base()), area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let columns = if inner.width >= 110 { 2 } else { 1 };
    let col_w = inner.width / columns;
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut flat: Vec<(String, String)> = Vec::new();
    for group in groups {
        flat.push((group.title.clone(), String::new()));
        flat.extend(group.rows.iter().cloned());
    }
    let per_col = flat.len().div_ceil(usize::from(columns));
    let mut rows_count = 0u16;
    for (i, chunk) in flat.chunks(per_col.max(1)).enumerate() {
        rows_count = rows_count.max(chunk.len() as u16);
        let _ = i;
    }
    let _ = rows_count;
    let mut result: Vec<Line<'static>> = Vec::new();
    let _ = &mut lines;
    for row_idx in 0..per_col {
        let mut spans: Vec<Span<'static>> = Vec::new();
        for col in 0..usize::from(columns) {
            let idx = col * per_col + row_idx;
            match flat.get(idx) {
                Some((key, label)) if label.is_empty() => {
                    spans.push(Span::styled(
                        format!("{} ", text::truncate(key, 28)),
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                    ));
                }
                Some((key, label)) => {
                    let key_col = format!("{:<12}", text::truncate(key, 12));
                    spans.push(Span::styled(key_col, Style::default().fg(theme.fg)));
                    spans.push(Span::styled(
                        format!("{:<18}", text::truncate(label, 18)),
                        theme.dim_style(),
                    ));
                }
                None => spans.push(Span::raw(" ".repeat(usize::from(col_w)))),
            }
        }
        result.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(result), inner);
    let footer = format!("MoreMusic {version} · ? 或 Esc 关闭帮助");
    let y = inner.bottom().saturating_sub(1);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            text::truncate(&footer, usize::from(inner.width)),
            theme.dim_style(),
        )))
        .alignment(Alignment::Center),
        Rect::new(inner.x, y, inner.width, 1),
    );
}

/// The rectangle occupied by the in-place help overlay.
pub fn overlay_rect(area: Rect) -> Rect {
    widgets::modal(
        area,
        area.width.saturating_sub(8),
        area.height.saturating_sub(2),
    )
}

/// A small in-place overlay used from any screen.
pub fn overlay(frame: &mut Frame, area: Rect, groups: &[Group], theme: &Theme, version: &str) {
    let rect = overlay_rect(area);
    frame.render_widget(Clear, rect);
    render(frame, rect, groups, theme, version);
}

/// Build groups from "action -> keys" bindings.
pub fn groups_from(bindings: &[(String, String)]) -> Vec<Group> {
    let mut global = Group {
        title: "全局".to_string(),
        rows: Vec::new(),
    };
    let mut other = Group {
        title: "其它".to_string(),
        rows: Vec::new(),
    };
    for (action, keys) in bindings {
        let row = (keys.clone(), action.clone());
        if is_global(action) {
            global.rows.push(row);
        } else {
            other.rows.push(row);
        }
    }
    let mut out = Vec::new();
    if !global.rows.is_empty() {
        out.push(global);
    }
    if !other.rows.is_empty() {
        out.push(other);
    }
    out
}

fn is_global(action: &str) -> bool {
    matches!(
        action,
        "quit"
            | "help"
            | "back"
            | "search"
            | "eq"
            | "lyrics"
            | "playPause"
            | "next"
            | "prev"
            | "volumeUp"
            | "volumeDown"
            | "mute"
            | "shuffle"
            | "repeat"
            | "theme"
            | "favourite"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn renders_groups_and_footer() {
        let theme = Theme::dark();
        let groups = vec![Group {
            title: "全局".to_string(),
            rows: vec![
                ("空格".to_string(), "播放/暂停".to_string()),
                ("?".to_string(), "帮助".to_string()),
            ],
        }];
        let backend = TestBackend::new(100, 20);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), &groups, &theme, "0.1.0"))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let text: String = (0..20u16)
            .map(|y| {
                (0..100u16)
                    .filter_map(|x| {
                        buffer
                            .cell((x, y))
                            .and_then(|c| c.symbol().chars().next())
                            .filter(|ch| *ch != ' ')
                            .map(|ch| ch.to_string())
                    })
                    .collect::<String>()
            })
            .collect();
        assert!(text.contains("全局"));
        assert!(text.contains("播放/暂停"));
        assert!(text.contains("MoreMusic"));
    }

    #[test]
    fn bindings_are_split_into_global_and_other() {
        let groups = groups_from(&[
            ("quit".to_string(), "q".to_string()),
            ("eqBandDown".to_string(), "u".to_string()),
        ]);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].title, "全局");
        assert_eq!(groups[1].title, "其它");
    }
}
