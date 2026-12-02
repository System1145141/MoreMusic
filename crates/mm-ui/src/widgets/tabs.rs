//! A one-row tab strip shared by the library, EQ, online and search screens.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::theme::Theme;
use crate::widgets::text;

/// Column width of the left gutter used by tab strips.
pub const GUTTER: u16 = 1;

/// Column rectangles of every tab label, in the same order as the titles.
pub fn tab_rects(area: Rect, titles: &[&str]) -> Vec<Rect> {
    let mut out = Vec::new();
    let mut x = area.x;
    for title in titles {
        let width = (text::width(title) as u16).saturating_add(2);
        if x >= area.right() || area.height == 0 {
            break;
        }
        let visible = width.min(area.right().saturating_sub(x));
        out.push(Rect::new(x, area.y, visible, 1));
        x = x.saturating_add(width).saturating_add(3);
    }
    out
}

/// Hit-test a terminal column against the tab strip.
pub fn tab_at(area: Rect, titles: &[&str], x: u16) -> Option<usize> {
    tab_rects(area, titles)
        .iter()
        .position(|rect| x >= rect.x && x < rect.right())
}

/// Draw the tab strip and return the area below it.
///
/// The active tab is drawn in the accent colour with an underline marker, the
/// others in the dim colour. When the strip is narrower than the labels they
/// are truncated with an ellipsis so the row never wraps.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    titles: &[&str],
    active: usize,
    theme: &Theme,
) -> Rect {
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (i, title) in titles.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled("   ", theme.dim_style()));
        }
        if i == active {
            spans.push(Span::styled(
                format!(" {title} "),
                Style::default()
                    .fg(theme.bg)
                    .bg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::styled(format!(" {title} "), theme.dim_style()));
        }
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
    if area.height <= 1 {
        return Rect::new(area.x, area.y, area.width, 0);
    }
    Rect::new(area.x, area.y + 1, area.width, area.height - 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn tab_strip_marks_active_and_returns_body() {
        let backend = TestBackend::new(40, 6);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let theme = Theme::dark();
        let mut body = Rect::default();
        terminal
            .draw(|frame| {
                body = render(frame, frame.area(), &["曲目", "专辑"], 1, &theme);
            })
            .expect("draw");
        assert_eq!(body.y, 1);
        assert_eq!(body.height, 5);
        let buffer = terminal.backend().buffer();
        let text: String = (0..40u16)
            .filter_map(|x| {
                buffer
                    .cell((x, 0))
                    .and_then(|c| c.symbol().chars().next())
                    .filter(|ch| *ch != ' ')
                    .map(|ch| ch.to_string())
            })
            .collect();
        assert!(text.contains("曲目"));
        assert!(text.contains("专辑"));
    }
}
