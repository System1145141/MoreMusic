//! DLNA cast device picker modal widget (M6-07).

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use crate::state::{CastUiPhase, CastView, clamp_index, scroll_window};
use crate::theme::Theme;
use crate::widgets::text;

/// Geometry of the cast picker modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// Outer bordered rectangle.
    pub rect: Rect,
    /// Inner content rectangle.
    pub inner: Rect,
    /// Top-right close button.
    pub close: Rect,
    /// Phase / scan status row.
    pub status_row: Rect,
    /// Volume and active device row.
    pub volume_row: Rect,
    /// Device list area (1 row per device).
    pub list_rect: Rect,
    /// Footer key hints row.
    pub footer_row: Rect,
}

/// Outer modal rectangle centred inside `parent`.
pub fn area_for(parent: Rect) -> Rect {
    if parent.width == 0 || parent.height == 0 {
        return Rect {
            width: 0,
            height: 0,
            ..parent
        };
    }
    let width = parent
        .width
        .saturating_sub(8)
        .clamp(30, 72)
        .min(parent.width);
    let height = parent
        .height
        .saturating_sub(4)
        .clamp(10, 20)
        .min(parent.height);
    crate::widgets::centered(parent, width, height)
}

/// Top-right close button rectangle.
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

/// Full layout inside `parent`.
pub fn layout(parent: Rect) -> Layout {
    let rect = area_for(parent);
    let inner = Block::bordered().inner(rect);
    let close = close_rect(parent);
    if inner.width == 0 || inner.height == 0 {
        return Layout {
            rect,
            inner,
            close,
            status_row: inner,
            volume_row: inner,
            list_rect: Rect { height: 0, ..inner },
            footer_row: inner,
        };
    }
    let footer_row = Rect::new(inner.x, inner.bottom() - 1, inner.width, 1);
    let list_top = inner.y.saturating_add(2).min(footer_row.y);
    Layout {
        rect,
        inner,
        close,
        status_row: Rect::new(inner.x, inner.y, inner.width, 1),
        volume_row: Rect::new(
            inner.x,
            inner.y + 1,
            inner.width,
            u16::from(inner.y + 1 < footer_row.y),
        ),
        list_rect: Rect::new(
            inner.x,
            list_top,
            inner.width,
            footer_row.y.saturating_sub(list_top),
        ),
        footer_row,
    }
}

/// Rectangles of the visible device rows paired with their device index.
pub fn device_row_rects(parent: Rect, cast: &CastView) -> Vec<(usize, Rect)> {
    let area = layout(parent).list_rect;
    if area.width == 0 || area.height == 0 || cast.devices.is_empty() {
        return Vec::new();
    }
    let visible = usize::from(area.height);
    let selected = clamp_index(cast.selected, cast.devices.len());
    let offset = scroll_window(0, selected, visible, cast.devices.len());
    (0..visible)
        .map(|row| (offset + row, row))
        .take_while(|(index, _)| *index < cast.devices.len())
        .map(|(index, row)| (index, Rect::new(area.x, area.y + row as u16, area.width, 1)))
        .collect()
}

/// Phase summary line text.
pub fn phase_status_text(cast: &CastView) -> String {
    if cast.scanning {
        return "正在搜索局域网投放设备…".to_string();
    }
    match cast.phase {
        CastUiPhase::Discovering => "正在搜索局域网投放设备…".to_string(),
        CastUiPhase::Connecting => "正在连接投放设备…".to_string(),
        CastUiPhase::Playing => "正在投放播放中".to_string(),
        CastUiPhase::Paused => "投放已暂停".to_string(),
        CastUiPhase::Error => cast
            .message
            .clone()
            .unwrap_or_else(|| "投放连接出错".to_string()),
        CastUiPhase::Disconnected => {
            if cast.devices.is_empty() {
                "未发现在线投放设备".to_string()
            } else {
                "已断开投放（本地播放）".to_string()
            }
        }
    }
}

/// Draw the cast picker modal centered over `area`.
pub fn render(frame: &mut Frame, area: Rect, cast: &CastView, theme: &Theme) {
    let laid = layout(area);
    if laid.rect.width < 4 || laid.rect.height < 4 {
        return;
    }
    frame.render_widget(Clear, laid.rect);
    frame.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .title(" DLNA 投放设备 ")
            .border_style(Style::default().fg(theme.accent))
            .style(theme.base()),
        laid.rect,
    );
    if laid.inner.width == 0 || laid.inner.height == 0 {
        return;
    }
    frame.render_widget(
        Paragraph::new(Span::styled("✕", Style::default().fg(theme.error)))
            .alignment(Alignment::Right),
        laid.close,
    );

    let w = usize::from(laid.inner.width);
    let mut status = phase_status_text(cast);
    if let Some(message) = cast.message.as_deref()
        && cast.phase != CastUiPhase::Error
    {
        status = format!("{status} · {message}");
    }
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            text::truncate(&format!(" {status}"), w),
            Style::default().fg(if cast.phase == CastUiPhase::Error {
                theme.error
            } else {
                theme.accent
            }),
        ))),
        laid.status_row,
    );

    let active_name = cast.device_name.as_deref().unwrap_or("无");
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                format!(" 音量: {}%  ", cast.volume),
                Style::default().fg(theme.fg),
            ),
            Span::styled(
                text::truncate(&format!("当前设备: {active_name}"), w / 2),
                theme.dim_style(),
            ),
        ])),
        laid.volume_row,
    );

    if laid.list_rect.height > 0 {
        let mut lines: Vec<Line<'static>> = Vec::new();
        if cast.devices.is_empty() {
            let hint = if cast.scanning {
                " 正在搜索，请稍候…（确保音箱/电视与电脑在同一局域网）"
            } else {
                " 未发现设备 · 按 r 重新搜索 · Esc 关闭"
            };
            lines.push(Line::from(Span::styled(
                text::truncate(hint, w),
                theme.dim_style(),
            )));
        } else {
            let selected = clamp_index(cast.selected, cast.devices.len());
            let visible = usize::from(laid.list_rect.height);
            let offset = scroll_window(0, selected, visible, cast.devices.len());
            for (index, dev) in cast.devices.iter().enumerate().skip(offset).take(visible) {
                let is_active = cast.device_id.as_deref() == Some(dev.id.as_str());
                let mark = if is_active { "●" } else { "○" };
                let active_row = index == selected;
                let label = if dev.model.is_empty() {
                    format!(" {mark} {}  ({})", dev.name, dev.location)
                } else {
                    format!(" {mark} {}  [{}]  {}", dev.name, dev.model, dev.location)
                };
                let style = if active_row {
                    Style::default()
                        .fg(theme.highlight_fg)
                        .bg(theme.highlight_bg)
                        .add_modifier(Modifier::BOLD)
                } else if is_active {
                    Style::default().fg(theme.success)
                } else {
                    Style::default().fg(theme.fg)
                };
                lines.push(
                    Line::from(Span::styled(text::truncate(&label, w), style)).style(
                        if active_row {
                            theme.row_style(true)
                        } else {
                            theme.base()
                        },
                    ),
                );
            }
        }
        frame.render_widget(Paragraph::new(lines), laid.list_rect);
    }

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            text::truncate(
                " j/k 选择 · Enter 连接投放 · r 重新搜索 · +/- 音量 · d 断开 · Esc 关闭",
                w,
            ),
            theme.dim_style(),
        ))),
        laid.footer_row,
    );
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]
    use super::*;
    use crate::state::CastDeviceView;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn draw(cast: &CastView) -> String {
        let theme = Theme::default();
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), cast, &theme))
            .expect("draw");
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect()
    }

    #[test]
    fn cast_modal_renders_empty_populated_and_connected() {
        let mut cast = CastView::default();
        cast.picker_open = true;
        cast.scanning = true;
        assert!(draw(&cast).contains("正在搜索局域网投放设备"));
        cast.scanning = false;
        assert!(draw(&cast).contains("未发现在线投放设备"));
        cast.devices = vec![
            CastDeviceView {
                id: "uuid-1".into(),
                name: "客厅音箱".into(),
                model: "SpeakerX".into(),
                location: "http://192.168.1.20:8080".into(),
            },
            CastDeviceView {
                id: "uuid-2".into(),
                name: "卧室电视".into(),
                model: "TV".into(),
                location: "http://192.168.1.21:8008".into(),
            },
        ];
        cast.device_id = Some("uuid-2".into());
        cast.device_name = Some("卧室电视".into());
        cast.phase = CastUiPhase::Playing;
        cast.volume = 70;
        let text = draw(&cast);
        assert!(text.contains("客厅音箱"));
        assert!(text.contains("卧室电视"));
        assert!(text.contains("70%"));
        assert!(text.contains("正在投放播放中"));
        let rows = device_row_rects(Rect::new(0, 0, 80, 24), &cast);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, 0);
        assert_eq!(rows[1].0, 1);
    }
}
