//! Library scan progress screen.

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Gauge, Paragraph};

use crate::state::ScanProgress;
use crate::theme::Theme;
use crate::widgets::text;

/// Spinner frames cycled by the tick counter.
pub const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// Draw the scan screen.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    scan: Option<&ScanProgress>,
    theme: &Theme,
    tick: u64,
) {
    let block = theme.block("扫描音乐库", false);
    let inner = block.inner(area);
    frame.render_widget(Paragraph::new("").block(block).style(theme.base()), area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let Some(scan) = scan else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "尚未扫描 · 在设置中配置音乐库目录后按 r 开始扫描",
                theme.dim_style(),
            )))
            .alignment(Alignment::Center),
            Rect::new(inner.x, inner.y + inner.height / 2, inner.width, 1),
        );
        return;
    };
    let mut y = inner.y;
    let spinner = SPINNER[(tick as usize) % SPINNER.len()];
    let headline = format!(
        "{spinner} {}",
        if scan.is_busy() {
            "正在扫描"
        } else {
            scan.phase.label()
        }
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            headline,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )))
        .alignment(Alignment::Center),
        Rect::new(inner.x, y, inner.width, 1),
    );
    y += 2;
    let bar_h = if inner.height >= 10 { 3 } else { 1 };
    if y + bar_h <= inner.bottom() {
        frame.render_widget(
            Gauge::default()
                .gauge_style(
                    Style::default()
                        .fg(theme.accent)
                        .bg(theme.border)
                        .add_modifier(Modifier::BOLD),
                )
                .ratio(scan.percent() as f64 / 100.0)
                .label(format!("{}%", scan.percent())),
            Rect::new(inner.x, y, inner.width, bar_h),
        );
        y += bar_h + 1;
    }
    let elapsed = scan.elapsed_ms();
    let mut rows: Vec<(String, String)> = vec![
        (
            "当前目录".to_string(),
            text::truncate(&scan.current, usize::from(inner.width.saturating_sub(14))),
        ),
        ("已发现".to_string(), format!("{} 个文件", scan.found)),
        (
            "已处理".to_string(),
            format!("{} / {}", scan.processed, scan.total),
        ),
        (
            "用时".to_string(),
            format!("{:.1} 秒", elapsed as f64 / 1000.0),
        ),
    ];
    if scan.errors > 0 {
        rows.push(("错误".to_string(), format!("{} 个", scan.errors)));
    }
    for (label, value) in rows {
        if y >= inner.bottom() {
            break;
        }
        let spans = vec![
            Span::styled(format!("{label:<10}"), theme.dim_style()),
            Span::styled(value, Style::default().fg(theme.fg)),
        ];
        frame.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect::new(inner.x, y, inner.width, 1),
        );
        y += 1;
    }
    if y < inner.bottom() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "按 Esc 返回 · 扫描在后台继续",
                theme.dim_style(),
            )))
            .alignment(Alignment::Center),
            Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1),
        );
    }
}

/// One line summary for the status bar.
pub fn line(scan: Option<&ScanProgress>, theme: &Theme) -> Line<'static> {
    match scan {
        Some(scan) if scan.is_busy() => Line::from(vec![
            Span::styled("⟳ ", Style::default().fg(theme.warning)),
            Span::styled(
                format!("扫描 {}% · {}", scan.percent(), scan.found),
                theme.dim_style(),
            ),
        ]),
        Some(scan) => Line::from(Span::styled(
            format!("{} · {} 个文件", scan.phase.label(), scan.found),
            theme.dim_style(),
        )),
        None => Line::from(Span::styled("未扫描", theme.dim_style())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ScanProgress;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn draw(scan: Option<&ScanProgress>, width: u16, height: u16) -> String {
        let theme = Theme::dark();
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), scan, &theme, 3))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .filter_map(|x| {
                        buffer
                            .cell((x, y))
                            .and_then(|c| c.symbol().chars().next())
                            .filter(|ch| *ch != ' ')
                            .map(|ch| ch.to_string())
                    })
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn no_scan_shows_hint() {
        let text = draw(None, 70, 12);
        assert!(text.contains("尚未扫描"));
    }

    #[test]
    fn running_scan_shows_counts() {
        let mut scan = ScanProgress::started(1000);
        scan.found = 42;
        scan.processed = 10;
        scan.total = 42;
        scan.current = "C:/Music".to_string();
        let text = draw(Some(&scan), 80, 18);
        assert!(text.contains("正在扫描"));
        assert!(text.contains("42"));
        assert!(text.contains("C:/Music"));
    }
}
