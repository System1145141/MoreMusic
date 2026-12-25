//! Manual lyric search modal (M5-03): query fields, candidate list and preview.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use crate::state::{LyricsSearchFocus, LyricsSearchModal};
use crate::theme::Theme;
use crate::widgets::text;

fn duration(ms: u64) -> String {
    let secs = ms / 1_000;
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

/// Draw the lyrics search modal centered over `area`.
pub fn render(frame: &mut Frame, area: Rect, modal: &LyricsSearchModal, theme: &Theme) {
    if area.width < 40 || area.height < 12 {
        return;
    }
    let width = area.width.saturating_sub(8).clamp(40, 86);
    let height = area.height.saturating_sub(4).clamp(12, 24);
    let x = area.x + (area.width - width) / 2;
    let y = area.y + (area.height - height) / 2;
    let rect = Rect::new(x, y, width, height);
    frame.render_widget(Clear, rect);
    let title = "搜索歌词";
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" {title} "))
        .border_style(Style::default().fg(theme.accent))
        .style(theme.base());
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if inner.width == 0 || inner.height < 4 {
        return;
    }

    let field_style = |focused: bool| {
        if focused {
            Style::default()
                .fg(theme.highlight_fg)
                .bg(theme.highlight_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.fg)
        }
    };
    let w = usize::from(inner.width);
    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(Line::from(vec![
        Span::styled(" 歌名 ", theme.dim_style()),
        Span::styled(
            format!(" {} ", text::truncate(&modal.title, w.saturating_sub(10))),
            field_style(modal.focus == LyricsSearchFocus::Title),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled(" 歌手 ", theme.dim_style()),
        Span::styled(
            format!(" {} ", text::truncate(&modal.artist, w.saturating_sub(10))),
            field_style(modal.focus == LyricsSearchFocus::Artist),
        ),
    ]));
    lines.push(Line::from(Span::styled(
        text::truncate(" Tab 字段/候选 · Enter 搜索/应用 · ↑↓ 选候选 · Esc 关闭", w),
        theme.dim_style(),
    )));
    lines.push(Line::from(Span::styled(
        text::truncate(" Ctrl+R 恢复自动匹配 · 候选选中后按 p 重看预览", w),
        theme.dim_style(),
    )));
    lines.push(Line::from(Span::styled("─".repeat(w), theme.dim_style())));

    let body_rows = usize::from(inner.height).saturating_sub(lines.len()).max(1);
    // Split the remaining rows: candidate list on top, preview below.
    let list_rows =
        if modal.preview.is_some() || modal.preview_loading || modal.preview_error.is_some() {
            (body_rows * 2 / 5).max(2).min(body_rows.saturating_sub(2))
        } else {
            body_rows
        };
    let list_focus = modal.focus == LyricsSearchFocus::Candidates;
    if modal.loading {
        lines.push(Line::from(Span::styled(
            " 正在搜索歌词…",
            theme.dim_style(),
        )));
    } else if let Some(error) = modal.error.as_deref() {
        lines.push(Line::from(Span::styled(
            format!(" {}", text::truncate(error, w.saturating_sub(1))),
            Style::default().fg(theme.accent_alt),
        )));
    } else if modal.candidates.is_empty() {
        lines.push(Line::from(Span::styled(
            " 输入歌名/歌手后按 Enter 搜索；或按 Esc 关闭",
            theme.dim_style(),
        )));
    } else {
        let total = modal.candidates.len();
        let selected = modal.selected.min(total - 1);
        let first = selected.saturating_sub(list_rows / 2);
        for (offset, cand) in modal
            .candidates
            .iter()
            .enumerate()
            .skip(first)
            .take(list_rows)
        {
            let active = offset == selected;
            let delta = if modal.track_duration_ms > 0 && cand.duration_ms > 0 {
                let d = cand.duration_ms as i64 - modal.track_duration_ms as i64;
                format!(" {:+}s", d / 1_000)
            } else {
                String::new()
            };
            let row = format!(
                " {}{} - {} · {} · {} · 来源 酷狗{}",
                if active && list_focus {
                    "> "
                } else if active {
                    "• "
                } else {
                    "  "
                },
                cand.title,
                cand.artist,
                duration(cand.duration_ms),
                cand.format,
                delta
            );
            let style = if active {
                Style::default()
                    .fg(theme.highlight_fg)
                    .bg(theme.highlight_bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.fg)
            };
            lines.push(Line::from(Span::styled(text::truncate(&row, w), style)));
        }
    }

    if modal.preview.is_some() || modal.preview_loading || modal.preview_error.is_some() {
        lines.push(Line::from(Span::styled("─".repeat(w), theme.dim_style())));
        let preview_rows = body_rows.saturating_sub(list_rows + 1).max(1);
        if modal.preview_loading {
            lines.push(Line::from(Span::styled(
                " 正在下载预览…",
                theme.dim_style(),
            )));
        } else if let Some(error) = modal.preview_error.as_deref() {
            lines.push(Line::from(Span::styled(
                format!(" 预览失败：{}", text::truncate(error, w.saturating_sub(8))),
                Style::default().fg(theme.accent_alt),
            )));
        } else if let Some(preview) = &modal.preview {
            for line in preview.lines.iter().take(preview_rows) {
                lines.push(Line::from(Span::styled(
                    format!(" {}", text::truncate(&line.text, w.saturating_sub(2))),
                    Style::default().fg(theme.fg),
                )));
            }
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::LyricsSearchModal;
    use crate::theme::Theme;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn draw(modal: &LyricsSearchModal) -> String {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let theme = Theme::default();
        terminal
            .draw(|frame| render(frame, frame.area(), modal, &theme))
            .expect("draw");
        let raw = (0..24u16)
            .map(|y| {
                (0..80u16)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        raw.chars().filter(|c| !c.is_whitespace()).collect()
    }

    #[test]
    fn modal_shows_candidates_duration_delta_and_preview() {
        let mut modal = LyricsSearchModal::for_track("晴天", "周杰伦", false);
        modal.track_duration_ms = 269_000;
        modal.focus = LyricsSearchFocus::Candidates;
        modal.candidates = vec![
            mm_core::LyricSearchCandidate {
                id: "1".into(),
                accesskey: "a".into(),
                title: "晴天".into(),
                artist: "周杰伦".into(),
                duration_ms: 270_000,
                format: "krc+lrc".into(),
            },
            mm_core::LyricSearchCandidate {
                id: "2".into(),
                accesskey: "b".into(),
                title: "晴天 (Live)".into(),
                artist: "周杰伦".into(),
                duration_ms: 300_000,
                format: "krc+lrc".into(),
            },
        ];
        modal.selected = 1;
        let mut preview = mm_core::Lyrics::default();
        preview.lines.push(mm_core::LyricLine {
            start_ms: 1_000,
            end_ms: 4_000,
            text: "故事的小黄花".to_string(),
            ..Default::default()
        });
        modal.preview = Some(preview);
        let text = draw(&modal);
        assert!(text.contains("搜索歌词"));
        assert!(text.contains("歌名") && text.contains("歌手"));
        assert!(text.contains("晴天"));
        assert!(text.contains("+31s"), "duration delta column: {text}");
        assert!(text.contains("krc+lrc"));
        assert!(text.contains("来源酷狗"), "{text}");
        assert!(text.contains("故事的小黄花"), "preview lines: {text}");
        assert!(text.contains("Ctrl+R恢复自动匹配"));
    }

    #[test]
    fn modal_shows_loading_empty_and_error_states() {
        let mut modal = LyricsSearchModal::for_track("x", "y", false);
        modal.loading = true;
        assert!(draw(&modal).contains("正在搜索歌词"));
        modal.loading = false;
        modal.error = Some("未找到歌词候选，请调整歌名/歌手".to_string());
        assert!(draw(&modal).contains("未找到歌词候选"));
        modal.error = None;
        modal.preview_loading = true;
        assert!(draw(&modal).contains("正在下载预览"));
    }
}
