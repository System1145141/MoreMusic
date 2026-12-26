//! External playlist import modal widget (M6-04).
//!
//! All geometry helpers are pure functions of `(parent, modal)` and shared by
//! `render` and `mouse.rs`, so a click always lands on the drawn control.

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use crate::state::{
    ImportConflictPolicy, ImportItemStatus, ImportSourceKind, PlaylistImportFocus,
    PlaylistImportModal, PlaylistImportStage, clamp_index, scroll_window,
};
use crate::theme::Theme;
use crate::widgets::text;

/// Fixed vertical geometry of the modal inside `inner` (the bordered area's content).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// Outer bordered modal rectangle.
    pub rect: Rect,
    /// Inner content rectangle inside the border.
    pub inner: Rect,
    /// Top-right `✕` close button rectangle.
    pub close: Rect,
    /// Source kind selector row (Input stage) or summary row (other stages).
    pub source_row: Rect,
    /// Source text input area (Input stage).
    pub input_rect: Rect,
    /// Target playlist selector row.
    pub target_row: Rect,
    /// New playlist name row (Input stage; combined into target row on Preview).
    pub name_row: Rect,
    /// Conflict policy row (visible when creating a new playlist).
    pub policy_row: Rect,
    /// Status/progress bar row (Working/Committing/Preview) or format hint row.
    pub status_row: Rect,
    /// Preview list column header row.
    pub list_header: Rect,
    /// Preview item rows area.
    pub list_rect: Rect,
    /// Status / error message row above the buttons.
    pub message_row: Rect,
    /// Bottom button row.
    pub buttons_row: Rect,
}

/// Outer modal rectangle centred inside `parent` (~76x22 at 80x24, clamped).
pub fn area_for(parent: Rect) -> Rect {
    if parent.width == 0 || parent.height == 0 {
        return Rect {
            height: 0,
            width: 0,
            ..parent
        };
    }
    let width = parent
        .width
        .saturating_sub(4)
        .clamp(20, 78)
        .min(parent.width);
    let height = parent
        .height
        .saturating_sub(2)
        .clamp(8, 22)
        .min(parent.height);
    crate::widgets::centered(parent, width, height)
}

/// Top-right close button rectangle (` ✕`).
pub fn close_rect(parent: Rect) -> Rect {
    let rect = area_for(parent);
    if rect.width < 3 || rect.height == 0 {
        return Rect {
            width: 0,
            height: 0,
            ..rect
        };
    }
    Rect::new(rect.right().saturating_sub(3), rect.y, 3, 1)
}

/// Compute the modal's full layout for the current stage.
pub fn layout(parent: Rect, modal: &PlaylistImportModal) -> Layout {
    let rect = area_for(parent);
    let inner = Block::bordered().inner(rect);
    let close = close_rect(parent);
    let buttons_row = if inner.height > 0 {
        Rect::new(inner.x, inner.bottom() - 1, inner.width, 1)
    } else {
        inner
    };
    let message_row = if inner.height > 1 {
        Rect::new(inner.x, inner.bottom() - 2, inner.width, 1)
    } else {
        buttons_row
    };
    if inner.width == 0 || inner.height < 4 {
        return Layout {
            rect,
            inner,
            close,
            source_row: inner,
            input_rect: Rect { height: 0, ..inner },
            target_row: inner,
            name_row: Rect { height: 0, ..inner },
            policy_row: Rect { height: 0, ..inner },
            status_row: inner,
            list_header: Rect { height: 0, ..inner },
            list_rect: Rect { height: 0, ..inner },
            message_row,
            buttons_row,
        };
    }

    let avail_bottom = message_row.y;
    let make_range = |y: u16, h: u16| {
        if y >= avail_bottom {
            Rect::new(inner.x, avail_bottom, inner.width, 0)
        } else {
            Rect::new(inner.x, y, inner.width, h.min(avail_bottom - y))
        }
    };

    let (input_rect, target_row, name_row, policy_row, status_row, list_header) = match modal.stage
    {
        PlaylistImportStage::Input => (
            make_range(inner.y + 1, 4),
            make_range(inner.y + 5, 1),
            make_range(inner.y + 6, 1),
            make_range(inner.y + 7, 1),
            make_range(inner.y + 8, 1),
            make_range(inner.y + 9, 0),
        ),
        _ => (
            Rect { height: 0, ..inner },
            make_range(inner.y + 1, 1),
            make_range(inner.y + 2, 1),
            make_range(inner.y + 3, 1),
            make_range(inner.y + 2, 0),
            make_range(inner.y + 4, 1),
        ),
    };
    let list_top = if modal.stage == PlaylistImportStage::Input {
        inner.y + 9
    } else {
        inner.y + 5
    };
    let list_rect = make_range(list_top, avail_bottom.saturating_sub(list_top));

    Layout {
        rect,
        inner,
        close,
        source_row: Rect::new(inner.x, inner.y, inner.width, 1.min(inner.height)),
        input_rect,
        target_row,
        name_row,
        policy_row,
        status_row,
        list_header,
        list_rect,
        message_row,
        buttons_row,
    }
}

/// Scroll offset into the filtered list for the currently drawn window height.
pub fn list_offset(modal: &PlaylistImportModal, visible: usize) -> (usize, usize) {
    let len = modal.visible_indices().len();
    if visible == 0 || len == 0 {
        return (0, 0);
    }
    let selected = clamp_index(modal.selected, len);
    let offset = scroll_window(modal.offset, selected, visible, len);
    (selected, offset)
}

/// Rectangles of the currently visible preview rows, paired with their
/// position **in the filtered list** (the same coordinate space as `modal.selected`).
pub fn preview_row_rects(parent: Rect, modal: &PlaylistImportModal) -> Vec<(usize, Rect)> {
    if modal.stage != PlaylistImportStage::Preview
        && modal.stage != PlaylistImportStage::Working
        && modal.stage != PlaylistImportStage::Done
    {
        return Vec::new();
    }
    let laid = layout(parent, modal);
    let area = laid.list_rect;
    if area.width == 0 || area.height == 0 {
        return Vec::new();
    }
    let indices = modal.visible_indices();
    if indices.is_empty() {
        return Vec::new();
    }
    let visible = usize::from(area.height);
    let (_, offset) = list_offset(modal, visible);
    indices
        .iter()
        .enumerate()
        .skip(offset)
        .take(visible)
        .enumerate()
        .map(|(row, (position, _))| {
            (
                position,
                Rect::new(area.x, area.y + row as u16, area.width, 1),
            )
        })
        .collect()
}

/// Button labels for the current stage: `(button_index, label, enabled)`.
///
/// Button index `0` is always cancel/close; index `1` (Input/Preview only) is
/// the primary confirm/start button.
fn button_specs(modal: &PlaylistImportModal) -> Vec<(usize, &'static str, bool)> {
    match modal.stage {
        PlaylistImportStage::Input => vec![
            (0, "取消", true),
            (1, "开始解析与匹配", !modal.input.trim().is_empty()),
        ],
        PlaylistImportStage::Working => vec![(0, "取消任务", true)],
        PlaylistImportStage::Preview => vec![
            (0, "关闭", true),
            (
                1,
                "确认写入歌单",
                modal.matched_count > 0 && !modal.cancel_requested,
            ),
        ],
        PlaylistImportStage::Committing => vec![(0, "取消", true)],
        PlaylistImportStage::Done => vec![(0, "关闭", true)],
    }
}

/// Rectangles of the modal's buttons, paired with their `button_index`.
pub fn button_rects(parent: Rect, modal: &PlaylistImportModal) -> Vec<(usize, Rect)> {
    let row = layout(parent, modal).buttons_row;
    if row.width == 0 || row.height == 0 {
        return Vec::new();
    }
    let specs = button_specs(modal);
    let widths: Vec<u16> = specs
        .iter()
        .map(|(_, label, _)| (text::width(label) as u16).saturating_add(4))
        .collect();
    let total: u16 = widths.iter().sum::<u16>() + 2 * (specs.len().saturating_sub(1) as u16);
    let mut x = row.x + row.width.saturating_sub(total.min(row.width)) / 2;
    let mut out = Vec::new();
    for ((index, _, _), width) in specs.iter().zip(widths) {
        let visible = width.min(row.right().saturating_sub(x));
        if visible > 0 {
            out.push((*index, Rect::new(x, row.y, visible, 1)));
        }
        x = x.saturating_add(width).saturating_add(2);
    }
    out
}

fn field_style(focused: bool, theme: &Theme) -> Style {
    if focused {
        Style::default()
            .fg(theme.highlight_fg)
            .bg(theme.highlight_bg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.fg)
    }
}

fn cycle_labels(labels: &[&str], active: usize, w: usize) -> String {
    let mut s = String::from(" ");
    for (i, label) in labels.iter().enumerate() {
        if i > 0 {
            s.push_str("  ");
        }
        if i == active {
            s.push_str(&format!("[{label}]"));
        } else {
            s.push(' ');
            s.push_str(label);
            s.push(' ');
        }
    }
    text::truncate(&s, w)
}

fn source_kind_index(kind: ImportSourceKind) -> usize {
    match kind {
        ImportSourceKind::Url => 0,
        ImportSourceKind::Text => 1,
        ImportSourceKind::FilePath => 2,
    }
}

fn conflict_index(policy: ImportConflictPolicy) -> usize {
    match policy {
        ImportConflictPolicy::AppendExisting => 0,
        ImportConflictPolicy::RenameNew => 1,
    }
}

fn target_spans(
    modal: &PlaylistImportModal,
    w: usize,
    theme: &Theme,
    focused_target: bool,
) -> Vec<Span<'static>> {
    let label = format!(" ◂ {} ▸", modal.target_display());
    vec![
        Span::styled("目标 ", theme.dim_style()),
        Span::styled(
            text::truncate(&label, w.saturating_sub(4)),
            field_style(focused_target, theme),
        ),
    ]
}

/// Draw the modal centered over `area`.
pub fn render(frame: &mut Frame, area: Rect, modal: &PlaylistImportModal, theme: &Theme) {
    let laid = layout(area, modal);
    if laid.rect.width < 4 || laid.rect.height < 4 {
        return;
    }
    frame.render_widget(Clear, laid.rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" 外部歌单导入（酷狗匹配） ")
        .border_style(Style::default().fg(theme.accent))
        .style(theme.base());
    frame.render_widget(block, laid.rect);
    if laid.inner.width == 0 || laid.inner.height == 0 {
        return;
    }
    frame.render_widget(
        Paragraph::new(Span::styled("✕", Style::default().fg(theme.error)))
            .alignment(Alignment::Right),
        Rect::new(
            laid.close.x,
            laid.close.y,
            laid.close.width,
            laid.close.height,
        ),
    );

    let w = usize::from(laid.inner.width);
    let f = modal.focus;

    if modal.stage == PlaylistImportStage::Input {
        let labels = ["分享链接", "纯文本", "文件路径"];
        let selector = cycle_labels(&labels, source_kind_index(modal.source_kind), w);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("来源 ", theme.dim_style()),
                Span::styled(
                    selector,
                    field_style(f == PlaylistImportFocus::SourceKind, theme),
                ),
            ])),
            laid.source_row,
        );

        // Input preview shows the tail of the buffer so the end-of-buffer
        // cursor (simple append/backspace model) is always on screen.
        let raw_lines: Vec<&str> = modal.input.split('\n').collect();
        let max_lines = usize::from(laid.input_rect.height).max(1);
        let skip = raw_lines.len().saturating_sub(max_lines);
        let mut input_lines: Vec<Line<'static>> = Vec::new();
        if modal.input.is_empty() {
            let placeholder = match modal.source_kind {
                ImportSourceKind::Url => "https://music.163.com/playlist?id=... 或酷狗歌单链接",
                ImportSourceKind::Text => "每行一首：歌名 - 歌手（支持直接粘贴多行文本）",
                ImportSourceKind::FilePath => "/home/me/playlist.txt 或 .m3u 文件路径",
            };
            input_lines.push(Line::from(Span::styled(
                text::truncate(placeholder, w.saturating_sub(2)),
                theme.dim_style(),
            )));
        } else {
            for (idx, line) in raw_lines.iter().skip(skip).enumerate() {
                let is_last = skip + idx + 1 == raw_lines.len();
                let suffix = if is_last && modal.focus == PlaylistImportFocus::Input {
                    "█"
                } else {
                    ""
                };
                input_lines.push(Line::from(Span::styled(
                    text::truncate(&format!("{line}{suffix}"), w.saturating_sub(2)),
                    field_style(modal.focus == PlaylistImportFocus::Input, theme),
                )));
            }
        }
        frame.render_widget(Paragraph::new(input_lines), laid.input_rect);

        frame.render_widget(
            Paragraph::new(Line::from(target_spans(
                modal,
                w,
                theme,
                f == PlaylistImportFocus::Target,
            ))),
            laid.target_row,
        );
        if modal.target_existing_id.is_none() {
            let name_label = if f == PlaylistImportFocus::PlaylistName {
                "█"
            } else {
                ""
            };
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled("名称 ", theme.dim_style()),
                    Span::styled(
                        text::truncate(
                            &format!(" {}{name_label} ", modal.playlist_name),
                            w.saturating_sub(4),
                        ),
                        field_style(f == PlaylistImportFocus::PlaylistName, theme),
                    ),
                ])),
                laid.name_row,
            );
            let policies = ["追加到同名歌单", "自动重命名新建"];
            let policy_line = cycle_labels(&policies, conflict_index(modal.conflict_policy), w);
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled("冲突 ", theme.dim_style()),
                    Span::styled(
                        policy_line,
                        field_style(f == PlaylistImportFocus::ConflictPolicy, theme),
                    ),
                ])),
                laid.policy_row,
            );
        }
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                text::truncate(
                    " 格式示例：歌名 - 歌手 · Ctrl+S 直接开始 · Ctrl+U 清空输入",
                    w,
                ),
                theme.dim_style(),
            ))),
            laid.status_row,
        );
    } else {
        let total_label = if modal.total > 0 {
            modal.total
        } else {
            modal.items.len()
        };
        let summary = format!(
            " 共 {total_label} 项 · 匹配 {} · 未匹配 {}",
            modal.matched_count, modal.unmatched_count
        );
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(summary, Style::default().fg(theme.fg)),
                if modal.show_unmatched_only {
                    Span::styled("  [只看未匹配 f]", Style::default().fg(theme.warning))
                } else {
                    Span::styled("  [全部 f 过滤]", theme.dim_style())
                },
            ])),
            laid.source_row,
        );
        frame.render_widget(
            Paragraph::new(Line::from(target_spans(
                modal,
                w,
                theme,
                f == PlaylistImportFocus::Target,
            ))),
            laid.target_row,
        );
        if modal.target_existing_id.is_none() {
            if modal.stage == PlaylistImportStage::Preview {
                // Show name + conflict policy compactly on the name row in preview.
                let policies = ["追加到同名歌单", "自动重命名新建"];
                let policy_text = policies[conflict_index(modal.conflict_policy)];
                let name_cur = if f == PlaylistImportFocus::PlaylistName {
                    "█"
                } else {
                    ""
                };
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled("名称 ", theme.dim_style()),
                        Span::styled(
                            text::truncate(&format!("{}{name_cur}", modal.playlist_name), w / 3),
                            field_style(f == PlaylistImportFocus::PlaylistName, theme),
                        ),
                        Span::styled("   冲突 ", theme.dim_style()),
                        Span::styled(
                            text::truncate(
                                &format!("◂ {policy_text} ▸"),
                                w.saturating_sub(w / 3 + 10),
                            ),
                            field_style(f == PlaylistImportFocus::ConflictPolicy, theme),
                        ),
                    ])),
                    laid.name_row,
                );
            } else {
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled("名称 ", theme.dim_style()),
                        Span::styled(
                            text::truncate(&modal.playlist_name, w.saturating_sub(6)),
                            Style::default().fg(theme.fg),
                        ),
                    ])),
                    laid.name_row,
                );
            }
        }
        // Progress bar on Working/Committing/Preview status_row.
        let (pct, bar) = if modal.total > 0 {
            let done = modal.done.min(modal.total);
            let pct = done * 100 / modal.total.max(1);
            let filled = done * 20 / modal.total.max(1);
            (
                pct,
                format!("{}{}", "█".repeat(filled), "░".repeat(20 - filled)),
            )
        } else {
            (0, "░░░░░░░░░░░░░░░░░░░░".to_string())
        };
        if modal.stage == PlaylistImportStage::Working
            || modal.stage == PlaylistImportStage::Committing
        {
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(format!(" {pct:3}% "), Style::default().fg(theme.accent)),
                    Span::styled(bar, Style::default().fg(theme.accent)),
                    Span::styled(
                        format!("  {}/{}", modal.done, modal.total),
                        theme.dim_style(),
                    ),
                ])),
                Rect::new(
                    laid.list_header.x,
                    laid.list_header.y,
                    laid.list_header.width,
                    1,
                ),
            );
        }
    }

    // List header + rows.
    if modal.stage != PlaylistImportStage::Input && laid.list_header.height > 0 {
        let header_text = match modal.stage {
            PlaylistImportStage::Working | PlaylistImportStage::Committing => {
                " 实时匹配进度（可边跑边看）"
            }
            PlaylistImportStage::Preview => {
                " 状态  源曲目 - 歌手 → 匹配曲目 - 歌手（j/k 选择 · f 只看未匹配）"
            }
            PlaylistImportStage::Done => " 导入结果明细",
            PlaylistImportStage::Input => "",
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(header_text, theme.dim_style()))),
            laid.list_header,
        );
    }

    if laid.list_rect.height > 0 {
        let indices = modal.visible_indices();
        let visible = usize::from(laid.list_rect.height);
        let (selected_pos, offset) = list_offset(modal, visible);
        let mut lines: Vec<Line<'static>> = Vec::new();
        if indices.is_empty() {
            if modal.stage == PlaylistImportStage::Input {
                lines.push(Line::from(Span::styled(
                    text::truncate(
                        " 提示：分享链接粘贴后直接按 Ctrl+S 或点「开始解析与匹配」。",
                        w,
                    ),
                    theme.dim_style(),
                )));
                lines.push(Line::from(Span::styled(
                    text::truncate(
                        "      纯文本支持每行 `歌名 - 歌手` 或 `歌手 - 歌名`，可多行粘贴。",
                        w,
                    ),
                    theme.dim_style(),
                )));
            } else if modal.show_unmatched_only && modal.items.is_empty() {
                lines.push(Line::from(Span::styled(" 暂无预览项目", theme.dim_style())));
            } else if modal.show_unmatched_only {
                lines.push(Line::from(Span::styled(
                    " 没有未匹配的曲目 🎉（按 f 查看全部）",
                    Style::default().fg(theme.success),
                )));
            } else {
                lines.push(Line::from(Span::styled(" 暂无预览项目", theme.dim_style())));
            }
        } else {
            for (position, item) in indices
                .iter()
                .enumerate()
                .skip(offset)
                .take(visible)
                .map(|(pos, idx)| (pos, &modal.items[*idx]))
            {
                let active =
                    position == selected_pos && modal.stage == PlaylistImportStage::Preview;
                let room = w.saturating_sub(8);
                let row = match &item.status {
                    ImportItemStatus::Matched => {
                        let mt = item.matched_title.as_deref().unwrap_or(&item.title);
                        let ma = item.matched_artist.as_deref().unwrap_or(&item.artist);
                        format!(
                            " ✓ {} - {} → {} - {}",
                            text::truncate(&item.title, room / 3),
                            text::truncate(&item.artist, room / 5),
                            text::truncate(mt, room / 3),
                            text::truncate(ma, room / 5)
                        )
                    }
                    ImportItemStatus::Unmatched(reason) => format!(
                        " ✗ {} - {} ({})",
                        item.title,
                        item.artist,
                        text::truncate(reason, 18)
                    ),
                    ImportItemStatus::Pending => {
                        format!(" … {} - {}", item.title, item.artist)
                    }
                };
                let style = if active {
                    Style::default()
                        .fg(theme.highlight_fg)
                        .bg(theme.highlight_bg)
                } else {
                    match item.status {
                        ImportItemStatus::Matched => Style::default().fg(theme.success),
                        ImportItemStatus::Unmatched(_) => Style::default().fg(theme.warning),
                        ImportItemStatus::Pending => theme.dim_style(),
                    }
                };
                lines.push(
                    Line::from(Span::styled(text::truncate(&row, w), style)).style(if active {
                        theme.row_style(true)
                    } else {
                        theme.base()
                    }),
                );
            }
        }
        frame.render_widget(Paragraph::new(lines), laid.list_rect);
    }

    if laid.message_row.height > 0 {
        let default_hint = match modal.stage {
            PlaylistImportStage::Input => " Tab 切换字段 · Enter 开始/换行 · Esc 取消",
            PlaylistImportStage::Working => " 正在解析与匹配酷狗曲库… Esc 或 c 取消任务",
            PlaylistImportStage::Preview => {
                " Tab 切换目标/名称/冲突/按钮 · Enter 确认或执行 · Esc 关闭"
            }
            PlaylistImportStage::Committing => " 正在写入本地歌单…",
            PlaylistImportStage::Done => " 导入完成 · Enter 或 Esc 关闭",
        };
        let msg = modal.message.as_deref().unwrap_or(default_hint);
        let color = if modal.message.is_some() {
            theme.accent_alt
        } else {
            theme.dim
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                text::truncate(&format!(" {msg}"), w),
                Style::default().fg(color),
            ))),
            laid.message_row,
        );
    }

    for (index, rect) in button_rects(area, modal) {
        if let Some((_, label, enabled)) = button_specs(modal)
            .into_iter()
            .find(|(i, _, _)| *i == index)
        {
            let active = modal.focus == PlaylistImportFocus::Button && index == 1
                || (modal.focus == PlaylistImportFocus::Button
                    && modal.stage != PlaylistImportStage::Input
                    && index == 0);
            let style = if !enabled {
                Style::default().fg(theme.dim)
            } else if active {
                Style::default()
                    .fg(theme.highlight_fg)
                    .bg(theme.highlight_bg)
                    .add_modifier(Modifier::BOLD)
            } else if index == 1 {
                Style::default().fg(theme.bg).bg(theme.accent)
            } else {
                theme.dim_style()
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(format!(" {label} "), style))),
                rect,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]
    use super::*;
    use crate::state::ImportPreviewItem;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn draw(parent: Rect, modal: &PlaylistImportModal) -> String {
        let theme = Theme::default();
        let backend = TestBackend::new(parent.width, parent.height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), modal, &theme))
            .expect("draw");
        let raw: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        raw.chars().filter(|c| !c.is_whitespace()).collect()
    }

    #[test]
    fn modal_renders_every_stage_at_80x24_and_tiny_sizes() {
        let parent = Rect::new(0, 0, 80, 24);
        for stage in [
            PlaylistImportStage::Input,
            PlaylistImportStage::Working,
            PlaylistImportStage::Preview,
            PlaylistImportStage::Committing,
            PlaylistImportStage::Done,
        ] {
            let mut modal = PlaylistImportModal::default();
            modal.stage = stage;
            modal.total = 10;
            modal.done = 4;
            modal.matched_count = 7;
            modal.unmatched_count = 3;
            modal.items = vec![
                ImportPreviewItem {
                    title: "晴天".into(),
                    artist: "周杰伦".into(),
                    matched_title: Some("晴天".into()),
                    matched_artist: Some("周杰伦".into()),
                    status: ImportItemStatus::Matched,
                },
                ImportPreviewItem {
                    title: "冷门歌".into(),
                    artist: "某人".into(),
                    matched_title: None,
                    matched_artist: None,
                    status: ImportItemStatus::Unmatched("无版权".into()),
                },
            ];
            for size in [(80u16, 24u16), (160, 48), (40, 12)] {
                let text = draw(Rect::new(0, 0, size.0, size.1), &modal);
                if size == (80, 24) {
                    assert!(
                        text.contains("外部歌单导入"),
                        "title missing in {stage:?}: {text}"
                    );
                }
            }
            let _ = parent;
        }
    }

    #[test]
    fn filtered_selection_maps_to_preview_row_rects() {
        let parent = Rect::new(0, 0, 80, 24);
        let mut modal = PlaylistImportModal::default();
        modal.stage = PlaylistImportStage::Preview;
        for i in 0..20 {
            modal.items.push(ImportPreviewItem {
                title: format!("song{i}"),
                artist: "artist".into(),
                matched_title: None,
                matched_artist: None,
                status: if i % 3 == 0 {
                    ImportItemStatus::Unmatched("no".into())
                } else {
                    ImportItemStatus::Matched
                },
            });
        }
        modal.show_unmatched_only = true;
        modal.move_selected(2);
        let rects = preview_row_rects(parent, &modal);
        let hit = rects
            .iter()
            .find(|(pos, _)| *pos == modal.selected)
            .expect("selected row drawn");
        assert!(
            rects
                .iter()
                .all(|(_, r)| r.y >= layout(parent, &modal).list_rect.y)
        );
        let _ = hit;
        assert_eq!(close_rect(parent).width, 3);
    }
}
