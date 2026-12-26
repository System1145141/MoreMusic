//! Modal overlays for read-only track comments and MV metadata.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use crate::state::{CommentsModal, MvModal, scroll_window};
use crate::theme::Theme;
use crate::widgets::{self, text};

/// Geometry of one online modal.
#[derive(Debug, Clone, Copy)]
pub struct ModalLayout {
    pub rect: Rect,
    pub inner: Rect,
    pub header: Rect,
    pub body: Rect,
    pub footer: Rect,
}

/// Shared modal layout: bordered box with header, body and footer rows.
pub fn layout(area: Rect) -> ModalLayout {
    let rect = widgets::modal(area, 88, 34);
    let inner = widgets::inner(rect);
    if inner.width == 0 || inner.height < 3 {
        return ModalLayout {
            rect,
            inner,
            header: inner,
            body: inner,
            footer: inner,
        };
    }
    let header = Rect::new(inner.x, inner.y, inner.width, 1);
    let footer = Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1);
    let body = Rect::new(
        inner.x,
        inner.y.saturating_add(1),
        inner.width,
        inner.height.saturating_sub(2),
    );
    ModalLayout {
        rect,
        inner,
        header,
        body,
        footer,
    }
}

/// Rectangle occupied by the comments modal.
pub fn comments_rect(area: Rect) -> Rect {
    layout(area).rect
}

/// Rectangle occupied by the MV modal.
pub fn mv_rect(area: Rect) -> Rect {
    layout(area).rect
}

/// Visible comment rows and their rectangles (0-based row index within the
/// active comments/replies list).
pub fn comment_row_rects(area: Rect, modal: &CommentsModal) -> Vec<(usize, Rect)> {
    let body = layout(area).body;
    if body.height == 0 || body.width == 0 {
        return Vec::new();
    }
    let len = modal.active_len();
    if len == 0 {
        return Vec::new();
    }
    let visible = usize::from(body.height);
    let selection = modal.active_selection().min(len - 1);
    let offset = scroll_window(modal.active_offset(), selection, visible, len);
    (0..visible)
        .map_while(|row| {
            let index = offset + row;
            if index >= len {
                return None;
            }
            Some((
                index,
                Rect::new(
                    body.x,
                    body.y + u16::try_from(row).unwrap_or(u16::MAX),
                    body.width,
                    1,
                ),
            ))
        })
        .collect()
}

/// Visible MV rows and their rectangles (only while the list is showing).
pub fn mv_row_rects(area: Rect, modal: &MvModal) -> Vec<(usize, Rect)> {
    if modal.detail.is_some() {
        return Vec::new();
    }
    let body = layout(area).body;
    if body.height == 0 || body.width == 0 || modal.items.is_empty() {
        return Vec::new();
    }
    let visible = usize::from(body.height);
    let selection = modal.selection.min(modal.items.len() - 1);
    let offset = scroll_window(modal.offset, selection, visible, modal.items.len());
    (0..visible)
        .map_while(|row| {
            let index = offset + row;
            if index >= modal.items.len() {
                return None;
            }
            Some((
                index,
                Rect::new(
                    body.x,
                    body.y + u16::try_from(row).unwrap_or(u16::MAX),
                    body.width,
                    1,
                ),
            ))
        })
        .collect()
}

fn one_line(text_in: &str, width: usize, style: Style) -> Line<'static> {
    Line::from(Span::styled(text::truncate(text_in, width.max(1)), style))
}

/// Render the read-only comments modal.
pub fn render_comments(frame: &mut Frame, area: Rect, modal: &CommentsModal, theme: &Theme) {
    let lay = layout(area);
    if lay.rect.width == 0 || lay.rect.height == 0 {
        return;
    }
    frame.render_widget(Clear, lay.rect);
    let title = if modal.floor.is_some() {
        format!("评论回复 · {} ", modal.track_title)
    } else {
        format!("评论 · {} ", modal.track_title)
    };
    let block = Block::bordered()
        .title(title)
        .border_style(Style::default().fg(theme.accent));
    let inner = block.inner(lay.rect);
    frame.render_widget(
        Paragraph::new("").block(block).style(theme.base()),
        lay.rect,
    );
    if inner.width == 0 || inner.height < 3 {
        return;
    }
    let lay = ModalLayout {
        rect: lay.rect,
        inner,
        header: Rect::new(inner.x, inner.y, inner.width, 1),
        footer: Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1),
        body: Rect::new(
            inner.x,
            inner.y + 1,
            inner.width,
            inner.height.saturating_sub(2),
        ),
    };
    let width = usize::from(lay.body.width.max(1));
    let header = if let Some(floor) = &modal.floor {
        format!(
            "回复 {}：{}  第 {} 页{}",
            floor.root.user,
            text::truncate(
                &floor.root.content.replace('\n', " "),
                width.saturating_sub(18)
            ),
            floor.page.max(1),
            if floor.loading { " · 加载中" } else { "" }
        )
    } else {
        format!(
            "顺序 {} · 第 {} 页 · 共 {} 条{}{}",
            modal.sort.title(),
            modal.page.max(1),
            modal.total,
            if modal.loading { " · 加载中" } else { "" },
            if modal.unencrypted {
                " · 未加密"
            } else {
                ""
            }
        )
    };
    frame.render_widget(
        Paragraph::new(one_line(
            &header,
            width,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )),
        lay.header,
    );
    let (items, selection, offset, loading, message) = match &modal.floor {
        Some(floor) => (
            floor.items.as_slice(),
            floor.selection,
            floor.offset,
            floor.loading,
            floor.message.as_deref(),
        ),
        None => (
            modal.items.as_slice(),
            modal.selection,
            modal.offset,
            modal.loading,
            modal.message.as_deref(),
        ),
    };
    let visible = usize::from(lay.body.height);
    if items.is_empty() {
        let msg = if loading {
            "正在加载评论…".to_string()
        } else if let Some(message) = message {
            message.to_string()
        } else if modal.floor.is_some() {
            "该评论暂无回复".to_string()
        } else {
            "暂无评论".to_string()
        };
        frame.render_widget(
            Paragraph::new(one_line(&msg, width, theme.dim_style())),
            lay.body,
        );
    } else {
        let selection = selection.min(items.len() - 1);
        let offset = scroll_window(offset, selection, visible, items.len());
        let mut lines: Vec<Line<'static>> = Vec::new();
        for (index, comment) in items.iter().enumerate().skip(offset).take(visible) {
            let selected = index == selection;
            let body_text = comment.content.replace(['\n', '\r'], " ");
            let meta = format!(
                "  {} · ♥{} · 回复{}",
                comment.user, comment.likes, comment.replies
            );
            let meta_width = text::width(&meta).min(width / 2);
            let room = width.saturating_sub(meta_width);
            let content = format!("{}: {}", comment.user, body_text);
            let line = Line::from(vec![
                Span::styled(
                    text::truncate(&content, room),
                    Style::default().fg(if selected {
                        theme.highlight_fg
                    } else {
                        theme.fg
                    }),
                ),
                Span::styled(meta, theme.dim_style()),
            ])
            .style(if selected {
                theme.row_style(true)
            } else {
                Style::default()
            });
            let _ = comment.time.as_str();
            lines.push(line);
        }
        frame.render_widget(Paragraph::new(lines), lay.body);
    }
    let hints = if modal.floor.is_some() {
        "j/k 移动 · n/p 翻页 · c 复制 · Esc 返回评论列表"
    } else {
        "j/k 移动 · n/p 翻页 · Tab 热门/最新 · Enter 回复 · c 复制 · Esc 关闭"
    };
    frame.render_widget(
        Paragraph::new(one_line(hints, width, theme.dim_style())),
        lay.footer,
    );
}

/// Render the MV list / metadata modal.
pub fn render_mv(frame: &mut Frame, area: Rect, modal: &MvModal, theme: &Theme) {
    let lay = layout(area);
    if lay.rect.width == 0 || lay.rect.height == 0 {
        return;
    }
    frame.render_widget(Clear, lay.rect);
    let block = Block::bordered()
        .title(format!("MV · {} ", modal.track_title))
        .border_style(Style::default().fg(theme.accent));
    let inner = block.inner(lay.rect);
    frame.render_widget(
        Paragraph::new("").block(block).style(theme.base()),
        lay.rect,
    );
    if inner.width == 0 || inner.height < 3 {
        return;
    }
    let lay = ModalLayout {
        rect: lay.rect,
        inner,
        header: Rect::new(inner.x, inner.y, inner.width, 1),
        footer: Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1),
        body: Rect::new(
            inner.x,
            inner.y + 1,
            inner.width,
            inner.height.saturating_sub(2),
        ),
    };
    let width = usize::from(lay.body.width.max(1));
    if let Some(detail) = &modal.detail {
        let header = format!("MV 详情 · {}", detail.title);
        frame.render_widget(
            Paragraph::new(one_line(
                &header,
                width,
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            )),
            lay.header,
        );
        let duration = if detail.duration_ms > 0 {
            mm_core::format_duration_ms(detail.duration_ms)
        } else {
            "—".to_string()
        };
        let lines = vec![
            format!("标题：{}", detail.title),
            format!("歌手：{}", detail.artist),
            format!("时长：{duration}"),
            format!("发行：{}", detail.publish_date.as_deref().unwrap_or("—")),
            format!("链接：{}", detail.web_url()),
            format!(
                "简介：{}",
                if detail.description.trim().is_empty() {
                    "—"
                } else {
                    detail.description.trim()
                }
            ),
        ];
        let mut rendered = Vec::new();
        for line in lines.into_iter().take(usize::from(lay.body.height)) {
            rendered.push(one_line(
                &line.replace(['\n', '\r'], " "),
                width,
                Style::default().fg(theme.fg),
            ));
        }
        frame.render_widget(Paragraph::new(rendered), lay.body);
        frame.render_widget(
            Paragraph::new(one_line(
                "o 外部打开 · c 复制链接 · Esc 返回列表",
                width,
                theme.dim_style(),
            )),
            lay.footer,
        );
        return;
    }
    let header = format!(
        "歌曲关联 MV · {} 个{}",
        modal.items.len(),
        if modal.loading { " · 加载中" } else { "" }
    );
    frame.render_widget(
        Paragraph::new(one_line(
            &header,
            width,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )),
        lay.header,
    );
    if modal.items.is_empty() {
        let msg = if modal.loading {
            "正在查找 MV…".to_string()
        } else {
            modal
                .message
                .clone()
                .unwrap_or_else(|| "该歌曲没有关联 MV".to_string())
        };
        frame.render_widget(
            Paragraph::new(one_line(&msg, width, theme.dim_style())),
            lay.body,
        );
    } else {
        let visible = usize::from(lay.body.height);
        let selection = modal.selection.min(modal.items.len() - 1);
        let offset = scroll_window(modal.offset, selection, visible, modal.items.len());
        let mut lines = Vec::new();
        for (index, mv) in modal.items.iter().enumerate().skip(offset).take(visible) {
            let selected = index == selection;
            let meta = if mv.duration_ms > 0 {
                format!(
                    "  {} · {}",
                    mv.artist,
                    mm_core::format_duration_ms(mv.duration_ms)
                )
            } else {
                format!("  {}", mv.artist)
            };
            let meta_width = text::width(&meta).min(width / 2);
            let room = width.saturating_sub(meta_width);
            lines.push(
                Line::from(vec![
                    Span::styled(
                        text::pad_right(&text::truncate(&mv.title, room), room),
                        Style::default().fg(if selected {
                            theme.highlight_fg
                        } else {
                            theme.fg
                        }),
                    ),
                    Span::styled(meta, theme.dim_style()),
                ])
                .style(if selected {
                    theme.row_style(true)
                } else {
                    Style::default()
                }),
            );
        }
        frame.render_widget(Paragraph::new(lines), lay.body);
    }
    frame.render_widget(
        Paragraph::new(one_line(
            "j/k 移动 · Enter 查看详情 · o 外部打开 · c 复制链接 · Esc 关闭",
            width,
            theme.dim_style(),
        )),
        lay.footer,
    );
}

#[cfg(test)]
mod tests {
    use crate::state::{AppState, CommentsModal, MvModal};
    use mm_core::{Comment, CommentSort, MvDetail, MvSummary};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn draw(state: &mut AppState) -> String {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| crate::render(frame, state))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..24 {
            for x in 0..80 {
                out.push_str(buffer[(x, y)].symbol());
            }
        }
        out.chars().filter(|ch| !ch.is_whitespace()).collect()
    }

    #[test]
    fn comments_modal_renders_rows_and_reply_header() {
        let mut state = AppState::demo();
        let mut modal = CommentsModal::new("t1", "晴天", "32100650");
        modal.sort = CommentSort::Newest;
        modal.total = 12;
        modal.loading = false;
        modal.items = vec![Comment {
            id: "c1".to_string(),
            user: "乐迷".to_string(),
            content: "第一条评论".to_string(),
            time: "2026-12-24".to_string(),
            likes: 3,
            replies: 2,
            special_id: "20505418".to_string(),
        }];
        state.online.comments = Some(modal);
        let text = draw(&mut state);
        assert!(text.contains("评论·晴天"), "{text}");
        assert!(text.contains("第一条评论"));
        assert!(text.contains("最新"));
        let modal = state.online.comments.as_mut().expect("modal");
        modal.floor = Some(crate::state::CommentFloor {
            root: modal.items[0].clone(),
            items: vec![Comment {
                id: "r1".to_string(),
                user: "回复者".to_string(),
                content: "楼层回复内容".to_string(),
                ..Comment::default()
            }],
            page: 1,
            total: 1,
            has_more: false,
            selection: 0,
            offset: 0,
            loading: false,
            message: None,
        });
        let text = draw(&mut state);
        assert!(text.contains("评论回复·晴天"), "{text}");
        assert!(text.contains("楼层回复内容"));
    }

    #[test]
    fn mv_modal_renders_list_and_detail() {
        let mut state = AppState::demo();
        let mut modal = MvModal::new("t1", "晴天");
        modal.loading = false;
        modal.items = vec![MvSummary {
            id: "117613".to_string(),
            title: "晴天".to_string(),
            artist: "周杰伦".to_string(),
            duration_ms: 317_000,
            ..MvSummary::default()
        }];
        state.online.mv = Some(modal);
        let text = draw(&mut state);
        assert!(text.contains("MV·晴天"), "{text}");
        assert!(text.contains("晴天"));
        let modal = state.online.mv.as_mut().expect("modal");
        modal.detail = Some(MvDetail {
            id: "117613".to_string(),
            title: "晴天".to_string(),
            artist: "周杰伦".to_string(),
            duration_ms: 317_400,
            publish_date: Some("2003-07-31".to_string()),
            description: "MV 简介".to_string(),
            ..MvDetail::default()
        });
        let text = draw(&mut state);
        assert!(text.contains("MV详情"), "{text}");
        assert!(text.contains("https://www.kugou.com/mv/117613.html"));
        assert!(text.contains("MV简介"));
    }
}
