//! Help page and overlay: every binding, grouped and scrollable.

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

/// Chinese labels for the rebindable action ids.
///
/// Every id from [`crate::keymap::DEFAULT_BINDINGS`] must appear here; the test
/// at the bottom of this file fails when a new action id is added without one.
pub const ACTION_LABELS: &[(&str, &str)] = &[
    ("playPause", "播放 / 暂停"),
    ("next", "下一首"),
    ("prev", "上一首"),
    ("volumeUp", "音量 +"),
    ("volumeDown", "音量 -"),
    ("mute", "静音"),
    ("shuffle", "随机播放"),
    ("repeat", "循环模式"),
    ("theme", "切换主题"),
    ("favorite", "收藏"),
    ("search", "搜索"),
    ("lyrics", "歌词"),
    ("eq", "均衡器"),
    ("help", "帮助"),
    ("quit", "退出"),
    ("rescan", "重新扫描"),
];

/// The label to show for one action id.
pub fn action_label(action: &str) -> String {
    ACTION_LABELS
        .iter()
        .find(|(id, _)| *id == action)
        .map(|(_, label)| (*label).to_string())
        .unwrap_or_else(|| action.to_string())
}

/// Draw the help page.
///
/// Returns the offset actually used and the largest scroll offset, so the
/// screen can clamp the value it keeps in the state.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    groups: &[Group],
    theme: &Theme,
    version: &str,
    offset: usize,
) -> (usize, usize) {
    let block = theme.block("帮助", false);
    let inner = block.inner(area);
    frame.render_widget(Paragraph::new("").block(block).style(theme.base()), area);
    if inner.width == 0 || inner.height == 0 {
        return (0, 0);
    }
    let body = Rect {
        height: inner.height.saturating_sub(1),
        ..inner
    };
    let mut flat: Vec<(String, String)> = Vec::new();
    for group in groups {
        flat.push((group.title.clone(), String::new()));
        flat.extend(group.rows.iter().cloned());
    }
    let total = flat.len();
    let columns = if body.width >= 110 { 2 } else { 1 };
    let page = usize::from(body.height).max(1) * columns;
    let max_offset = total.saturating_sub(page);
    let offset = offset.min(max_offset);
    let end = (offset + page).min(total);
    let window = &flat[offset..end];
    let per_col = window.len().div_ceil(columns).max(1);
    let scrollbar = total > page && body.height > 0;
    let text_width = if scrollbar {
        body.width.saturating_sub(1)
    } else {
        body.width
    };
    let col_w = text_width / columns as u16;
    let mut result: Vec<Line<'static>> = Vec::new();
    for row_idx in 0..per_col {
        if row_idx as u16 >= body.height {
            break;
        }
        let mut spans: Vec<Span<'static>> = Vec::new();
        for col in 0..columns {
            let idx = col * per_col + row_idx;
            match window.get(idx) {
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
    frame.render_widget(
        Paragraph::new(result),
        Rect {
            width: text_width,
            ..body
        },
    );
    if scrollbar {
        draw_scrollbar(frame, body, offset, page, total, max_offset, theme);
    }
    let shown_to = end.min(total);
    let footer = format!(
        "{}-{} / {} · 滚轮/j/k PgUp PgDn Home End 滚动 · MoreMusic {version} · ? 或 Esc 关闭帮助",
        (offset + 1).min(total.max(1)),
        shown_to.max((offset + 1).min(total)),
        total
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            text::truncate(&footer, usize::from(inner.width)),
            theme.dim_style(),
        )))
        .alignment(Alignment::Center),
        Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1),
    );
    (offset, max_offset)
}

/// A one-column thumb on the right edge of the page.
fn draw_scrollbar(
    frame: &mut Frame,
    body: Rect,
    offset: usize,
    page: usize,
    total: usize,
    max_offset: usize,
    theme: &Theme,
) {
    if body.height == 0 || total == 0 {
        return;
    }
    let bar = Rect::new(body.right().saturating_sub(1), body.y, 1, body.height);
    frame.render_widget(
        Paragraph::new("│".repeat(usize::from(body.height))).style(theme.dim_style()),
        bar,
    );
    let thumb_h = ((page * usize::from(body.height)) / total)
        .max(1)
        .min(usize::from(body.height)) as u16;
    let travel = body.height.saturating_sub(thumb_h);
    let progress = (offset * usize::from(travel))
        .checked_div(max_offset)
        .unwrap_or(0)
        .min(usize::from(travel));
    let thumb_y = body.y + progress as u16;
    frame.render_widget(
        Paragraph::new("█".repeat(usize::from(thumb_h))).style(Style::default().fg(theme.accent)),
        Rect::new(bar.x, thumb_y, 1, thumb_h),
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
    render(frame, rect, groups, theme, version, 0);
}

/// Build groups from "action -> keys" bindings.
pub fn groups_from(bindings: &[(String, String)]) -> Vec<Group> {
    let mut global = Group {
        title: "全局（可在 [keys] 中自定义）".to_string(),
        rows: Vec::new(),
    };
    let mut other = Group {
        title: "其它".to_string(),
        rows: Vec::new(),
    };
    for (action, keys) in bindings {
        let row = (keys.clone(), action_label(action));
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

/// True for the action ids that work on every screen.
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
            | "favorite"
            | "rescan"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn paint(groups: &[Group], width: u16, height: u16, offset: usize) -> (String, usize, usize) {
        let theme = Theme::dark();
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let mut used = 0;
        let mut max = 0;
        terminal
            .draw(|frame| {
                let result = render(frame, frame.area(), groups, &theme, "0.1.0", offset);
                used = result.0;
                max = result.1;
            })
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..height {
            for x in 0..width {
                if let Some(symbol) = buffer.cell((x, y)).map(|cell| cell.symbol())
                    && !symbol.is_empty()
                    && symbol != " "
                {
                    text.push_str(symbol);
                }
            }
        }
        (text, used, max)
    }

    #[test]
    fn renders_groups_and_footer() {
        let groups = vec![Group {
            title: "全局".to_string(),
            rows: vec![
                ("空格".to_string(), "播放/暂停".to_string()),
                ("?".to_string(), "帮助".to_string()),
            ],
        }];
        let (text, offset, max) = paint(&groups, 100, 20, 0);
        assert!(text.contains("全局"));
        assert!(text.contains("播放/暂停"));
        assert!(text.contains("MoreMusic"));
        assert_eq!((offset, max), (0, 0));
    }

    #[test]
    fn bindings_are_split_into_global_and_other() {
        let groups = groups_from(&[
            ("quit".to_string(), "q".to_string()),
            ("eqBandDown".to_string(), "u".to_string()),
        ]);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].title, "全局（可在 [keys] 中自定义）");
        assert_eq!(groups[1].title, "其它");
        // The old raw-id row is now a readable label.
        assert_eq!(groups[0].rows[0].1, "退出");
        assert_eq!(groups[1].rows[0].1, "eqBandDown");
    }

    #[test]
    fn every_default_binding_is_global_and_labelled() {
        for (action, _) in crate::keymap::DEFAULT_BINDINGS {
            assert!(is_global(action), "{action} should be a global binding");
            assert_ne!(
                action_label(action),
                *action,
                "{action} has no readable label for the help page"
            );
        }
    }

    #[test]
    fn offset_windows_through_the_page_and_clamps_at_the_end() {
        let rows: Vec<(String, String)> = (0..100)
            .map(|i| (format!("键{i:02}"), format!("动作{i:02}")))
            .collect();
        let groups = vec![Group {
            title: "全部".to_string(),
            rows,
        }];
        let (start, offset, _) = paint(&groups, 80, 20, 0);
        assert_eq!(offset, 0);
        assert!(start.contains("动作00"), "first page should start at 0");
        assert!(!start.contains("动作99"));

        let (later, offset, _) = paint(&groups, 80, 20, 60);
        assert_eq!(offset, 60);
        assert!(later.contains("动作60"), "offset should window forward");
        assert!(!later.contains("动作00"));

        let (end, offset, max) = paint(&groups, 80, 20, usize::MAX);
        assert_eq!(offset, max, "an oversized offset clamps to the end");
        assert!(end.contains("动作99"), "the last row must be reachable");
        assert!(end.contains("/101"), "footer should count the rows: {end}");
    }

    #[test]
    fn narrow_page_still_paints() {
        let groups = groups_from(
            &crate::keymap::DEFAULT_BINDINGS
                .iter()
                .map(|(action, key)| ((*action).to_string(), (*key).to_string()))
                .collect::<Vec<_>>(),
        );
        for (width, height) in [(40u16, 8u16), (80, 24), (160, 48)] {
            let (text, _, _) = paint(&groups, width, height, 0);
            assert!(!text.is_empty(), "nothing painted at {width}x{height}");
        }
    }
}
