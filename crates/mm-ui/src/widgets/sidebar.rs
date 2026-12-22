//! Left navigation sidebar: EchoMusic-style sections, the local playlist list
//! and a compact tool row. The same layout feeds the mouse hit map.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::state::{AppState, Screen};
use crate::widgets::text;

/// Width of the full sidebar.
pub const WIDTH: u16 = 24;
/// Width of the icon-only sidebar used between 80 and 99 columns.
pub const COMPACT_WIDTH: u16 = 4;

/// The six content sections, in sidebar order.
pub const SECTIONS: [(&str, &[(Screen, &str)]); 2] = [
    (
        "常用功能",
        &[(Screen::Home, "推荐"), (Screen::Online, "探索发现")],
    ),
    (
        "我的音乐",
        &[
            (Screen::Favorites, "我最喜爱"),
            (Screen::Library, "本地音乐"),
            (Screen::History, "播放历史"),
            (Screen::Playlists, "自建歌单"),
        ],
    ),
];

/// The six utility tools, rendered as a two-row grid at the bottom.
pub const TOOLS: [(Screen, &str, &str); 6] = [
    (Screen::Search, "⌕", "搜索"),
    (Screen::Queue, "≡", "队列"),
    (Screen::Eq, "≋", "均衡"),
    (Screen::Settings, "⚙", "设置"),
    (Screen::Account, "☺", "账号"),
    (Screen::Help, "?", "帮助"),
];

/// One clickable or decorative sidebar row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    /// A group label such as 常用功能.
    Label(&'static str),
    /// A content section.
    Section(Screen),
    /// A local playlist row; the index addresses LibraryView::playlists.
    Playlist(usize),
    /// A utility tool.
    Tool(Screen),
    /// The scan/status line at the bottom.
    Status,
}

/// A laid-out sidebar row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarRow {
    /// What the row represents.
    pub kind: RowKind,
    /// Its rectangle.
    pub rect: Rect,
    /// Its label text.
    pub label: String,
}

/// Old entry helper kept for the small render tests.
pub fn entry(screen: Screen, active: bool) -> (&'static str, &'static str, bool) {
    (screen.icon(), screen.title(), active)
}

/// The six sections shown as a one-row strip when the sidebar is hidden
/// (80 columns or fewer).
pub const BAR_SECTIONS: [Screen; 6] = [
    Screen::Home,
    Screen::Online,
    Screen::Favorites,
    Screen::Library,
    Screen::History,
    Screen::Playlists,
];

/// Rectangles for the one-row section strip used below 80 columns.
pub fn section_bar(area: Rect) -> Vec<(Screen, Rect)> {
    if area.width == 0 || area.height == 0 {
        return Vec::new();
    }
    let cell = (area.width / BAR_SECTIONS.len() as u16).max(1);
    let mut out = Vec::new();
    for (index, screen) in BAR_SECTIONS.iter().enumerate() {
        let x = area.x + index as u16 * cell;
        let width = area.right().saturating_sub(x).min(cell).max(1);
        out.push((*screen, Rect::new(x, area.y, width, 1)));
    }
    out
}

/// Draw the one-row section strip.
pub fn render_section_bar(frame: &mut Frame, area: Rect, state: &AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = &state.theme;
    frame.render_widget(Paragraph::new("").style(theme.base()), area);
    for (screen, rect) in section_bar(area) {
        let active = state.screen == screen;
        let label = format!("{}{}", screen.icon(), screen.title());
        let text = text::truncate(&label, usize::from(rect.width));
        let style = if active {
            Style::default()
                .fg(theme.highlight_fg)
                .bg(theme.highlight_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            theme.dim_style()
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(text, style))).style(if active {
                theme.row_style(true)
            } else {
                theme.base()
            }),
            rect,
        );
    }
}

/// Lay out the full sidebar. Returns an empty vector for compact sidebars;
/// use compact_rows for those.
pub fn layout(area: Rect, state: &AppState) -> Vec<SidebarRow> {
    if area.width == 0 || area.height == 0 || area.width < 8 {
        return Vec::new();
    }
    let inner = Block::bordered().inner(area);
    if inner.width == 0 || inner.height == 0 {
        return Vec::new();
    }
    let tool_top = inner.bottom().saturating_sub(3);
    let mut out = Vec::new();
    let mut y = inner.y;
    for (title, items) in SECTIONS {
        if y >= tool_top {
            break;
        }
        out.push(SidebarRow {
            kind: RowKind::Label(title),
            rect: Rect::new(inner.x, y, inner.width, 1),
            label: title.to_string(),
        });
        y += 1;
        for &(screen, label) in items {
            if y >= tool_top {
                break;
            }
            out.push(SidebarRow {
                kind: RowKind::Section(screen),
                rect: Rect::new(inner.x, y, inner.width, 1),
                label: label.to_string(),
            });
            y += 1;
        }
        y = y.saturating_add(1);
    }
    let available = usize::from(tool_top.saturating_sub(y));
    if available > 0 {
        for (index, playlist) in state.library.playlists.iter().enumerate().take(available) {
            out.push(SidebarRow {
                kind: RowKind::Playlist(index),
                rect: Rect::new(inner.x, y, inner.width, 1),
                label: playlist.name.clone(),
            });
            y += 1;
        }
    }
    let cell = inner.width / 3;
    for (index, &(screen, _, label)) in TOOLS.iter().enumerate() {
        let row = (index / 3) as u16;
        let column = (index % 3) as u16;
        out.push(SidebarRow {
            kind: RowKind::Tool(screen),
            rect: Rect::new(inner.x + column * cell, tool_top + row, cell, 1),
            label: label.to_string(),
        });
    }
    if inner.height > 1 {
        out.push(SidebarRow {
            kind: RowKind::Status,
            rect: Rect::new(inner.x, inner.bottom() - 1, inner.width, 1),
            label: String::new(),
        });
    }
    out
}

/// Rows of the icon-only sidebar (80-99 columns).
pub fn compact_rows(area: Rect) -> Vec<SidebarRow> {
    if area.width == 0 || area.height == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut y = area.y;
    for &(screen, label) in SECTIONS.iter().flat_map(|(_, items)| items.iter()) {
        if y >= area.bottom() {
            break;
        }
        out.push(SidebarRow {
            kind: RowKind::Section(screen),
            rect: Rect::new(area.x, y, area.width, 1),
            label: label.to_string(),
        });
        y += 1;
    }
    for (screen, _, label) in TOOLS {
        if y >= area.bottom() {
            break;
        }
        out.push(SidebarRow {
            kind: RowKind::Tool(screen),
            rect: Rect::new(area.x, y, area.width, 1),
            label: label.to_string(),
        });
        y += 1;
    }
    out
}

/// Draw the sidebar.
pub fn render(frame: &mut Frame, area: Rect, state: &AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = &state.theme;
    if area.width < 8 {
        frame.render_widget(Paragraph::new("").style(theme.base()), area);
        for row in compact_rows(area) {
            let active = match row.kind {
                RowKind::Section(screen) => state.screen == screen,
                RowKind::Tool(screen) => state.window_focused(screen),
                _ => false,
            };
            let icon = match row.kind {
                RowKind::Section(screen) | RowKind::Tool(screen) => screen.icon(),
                _ => "",
            };
            let style = if active {
                Style::default()
                    .fg(theme.highlight_fg)
                    .bg(theme.highlight_bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.fg)
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(format!(" {icon} "), style)))
                    .alignment(ratatui::layout::Alignment::Center)
                    .style(style),
                row.rect,
            );
        }
        return;
    }
    let block = theme.block("MoreMusic", false);
    let inner = block.inner(area);
    frame.render_widget(Paragraph::new("").block(block).style(theme.base()), area);
    for row in layout(area, state) {
        let active = match row.kind {
            RowKind::Section(screen) => state.screen == screen,
            RowKind::Tool(screen) => state.window_focused(screen),
            RowKind::Playlist(index) => {
                state.screen == Screen::Playlists && state.library.selection == index
            }
            _ => false,
        };
        let line = match row.kind {
            RowKind::Label(label) => {
                Line::from(Span::styled(format!(" {label}"), theme.dim_style()))
            }
            RowKind::Status => Line::from(Span::styled(
                if state
                    .scan
                    .as_ref()
                    .map(|scan| scan.is_busy())
                    .unwrap_or(false)
                {
                    format!(
                        " 扫描 {}%",
                        state.scan.as_ref().map(|scan| scan.percent()).unwrap_or(0)
                    )
                } else {
                    " 就绪".to_string()
                },
                theme.dim_style(),
            )),
            RowKind::Playlist(_) => Line::from(Span::styled(
                format!(
                    "  {}",
                    text::truncate(&row.label, usize::from(inner.width.saturating_sub(3)))
                ),
                Style::default().fg(theme.fg),
            )),
            RowKind::Section(screen) | RowKind::Tool(screen) => Line::from(Span::styled(
                format!(" {} {}", screen.icon(), row.label),
                Style::default().fg(theme.fg),
            )),
        };
        let style = if active {
            theme.row_style(true)
        } else {
            theme.base()
        };
        frame.render_widget(Paragraph::new(line).style(style), row.rect);
    }
}
