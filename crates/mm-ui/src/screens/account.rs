//! Concept-version account screen: QR login, phone login and profile.

use mm_core::AuthMaterial;
use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use crate::state::{AccountField, AccountTab, AppState, QrStatus, QrView, now_ms};
use crate::theme::Theme;
use crate::widgets::{self, text};

use super::{pane, vsplit, vsplit_bottom};

/// Draw the account screen.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let (head, rest) = vsplit(area, 1);
    let (tab_row, rest) = vsplit(rest, 1);
    let (body, foot) = vsplit_bottom(rest, 1);

    let status = state
        .account
        .nickname()
        .map(str::to_string)
        .unwrap_or_else(|| {
            if state.account.is_logged_in() {
                "已登录".to_string()
            } else {
                "未登录".to_string()
            }
        });
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                " 账号 · 酷狗概念版 ",
                Style::default()
                    .fg(theme.bg)
                    .bg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  {status}"), theme.dim_style()),
        ])),
        head,
    );

    let titles: Vec<&str> = AccountTab::ALL.iter().map(|tab| tab.title()).collect();
    let active = state.account.tab.index();
    let tab_body = widgets::tabs::render(frame, tab_row, &titles, active, &theme);
    let body = if tab_body.height == 0 { body } else { tab_body };
    match state.account.tab {
        AccountTab::Qr => render_qr_tab(frame, body, state),
        AccountTab::Phone => render_phone_tab(frame, body, state),
        AccountTab::Info => render_info_tab(frame, body, state),
    }
    render_footer(frame, foot, state);
}

fn render_footer(frame: &mut Frame, area: Rect, state: &AppState) {
    let theme = state.theme;
    let hints: Vec<widgets::Hint> = match state.account.tab {
        AccountTab::Qr => vec![
            widgets::Hint {
                key: "r",
                label: "刷新二维码",
            },
            widgets::Hint {
                key: "Tab",
                label: "切换",
            },
            widgets::Hint {
                key: "Esc",
                label: "返回",
            },
        ],
        AccountTab::Phone => vec![
            widgets::Hint {
                key: "i",
                label: "编辑",
            },
            widgets::Hint {
                key: "Enter",
                label: "登录",
            },
            widgets::Hint {
                key: "r",
                label: "发送验证码",
            },
            widgets::Hint {
                key: "Esc",
                label: "返回",
            },
        ],
        AccountTab::Info => {
            if state.account.is_logged_in() {
                vec![
                    widgets::Hint {
                        key: "r",
                        label: "刷新令牌",
                    },
                    widgets::Hint {
                        key: "l",
                        label: "登出",
                    },
                    widgets::Hint {
                        key: "Esc",
                        label: "返回",
                    },
                ]
            } else {
                vec![
                    widgets::Hint {
                        key: "Tab",
                        label: "扫码登录",
                    },
                    widgets::Hint {
                        key: "Esc",
                        label: "返回",
                    },
                ]
            }
        }
    };
    let mut spans = vec![Span::styled(" ", Style::default())];
    spans.extend(widgets::hint_spans(&hints, &theme));
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_qr_tab(frame: &mut Frame, area: Rect, state: &AppState) {
    let theme = state.theme;
    let account = &state.account;
    let inner = pane(frame, area, "扫码登录", true, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let (matrix_area, caption_area) = vsplit_bottom(inner, 2.min(inner.height));

    if let Some(qr) = account.qr.as_ref() {
        if area.width < 70 || qr.size > usize::from(inner.width) {
            render_login_url(frame, matrix_area, qr, &theme);
        } else {
            widgets::qr::render_qr(frame, matrix_area, qr, &theme);
        }
    } else {
        let (message, style) = if account.busy {
            ("正在获取二维码…", theme.dim_style())
        } else if account.is_logged_in() {
            ("已登录", theme.accent_style())
        } else {
            ("按 r 获取二维码", theme.dim_style())
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(message, style)))
                .alignment(Alignment::Center)
                .style(theme.base()),
            matrix_area,
        );
    }

    let (caption, style) = qr_caption(account.qr_status.clone(), account.account.as_ref(), &theme);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(caption, style)))
            .alignment(Alignment::Center)
            .style(theme.base()),
        caption_area,
    );
}

/// Fallback for narrow terminals: the URL itself instead of the matrix.
fn render_login_url(frame: &mut Frame, area: Rect, qr: &QrView, theme: &Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let height = area.height.min(5);
    let rect = widgets::centered(area, area.width.saturating_sub(2).max(1), height);
    let lines = vec![
        Line::from(Span::styled("登录链接", theme.dim_style())),
        Line::from(Span::styled(
            text::truncate(&qr.url, usize::from(rect.width)),
            Style::default().fg(theme.accent_alt),
        )),
        Line::from(Span::styled("在手机浏览器打开", theme.dim_style())),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: true })
            .style(theme.base()),
        rect,
    );
}

fn qr_caption(status: QrStatus, account: Option<&AuthMaterial>, theme: &Theme) -> (String, Style) {
    match status {
        QrStatus::Waiting => ("等待扫码".to_string(), theme.dim_style()),
        QrStatus::Scanned => (
            "已扫码，请在手机确认".to_string(),
            Style::default()
                .fg(theme.warning)
                .add_modifier(Modifier::BOLD),
        ),
        QrStatus::Confirmed => {
            let caption = match account {
                Some(account) => format!(
                    "已登录 {}",
                    account
                        .nickname
                        .clone()
                        .unwrap_or_else(|| format!("用户 {}", account.userid))
                ),
                None => "已登录".to_string(),
            };
            (caption, Style::default().fg(theme.success))
        }
        QrStatus::Expired => ("二维码已过期".to_string(), Style::default().fg(theme.error)),
        QrStatus::Error(message) => (
            format!("二维码获取失败：{message}"),
            Style::default().fg(theme.error),
        ),
    }
}

fn render_phone_tab(frame: &mut Frame, area: Rect, state: &AppState) {
    let theme = state.theme;
    let account = &state.account;
    let inner = pane(frame, area, "手机号登录", true, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let remaining = account.resend_remaining(now_ms());
    let mut lines = vec![
        field_line(
            "手机号",
            &account.mobile,
            "11 位手机号",
            account.editing == AccountField::Mobile,
            &theme,
        ),
        field_line(
            "验证码",
            &account.code,
            "4-6 位验证码",
            account.editing == AccountField::Code,
            &theme,
        ),
        Line::default(),
        send_code_line(remaining, account.busy, &theme),
    ];
    if let Some(message) = account.message.as_deref() {
        lines.push(Line::from(Span::styled(
            format!(" {message}"),
            Style::default().fg(theme.error),
        )));
    } else {
        lines.push(Line::default());
    }
    lines.push(Line::from(Span::styled(
        " 手机号仅用于登录，不会写入配置",
        theme.dim_style(),
    )));
    frame.render_widget(Paragraph::new(lines).style(theme.base()), inner);
}

fn field_line(
    label: &str,
    value: &str,
    placeholder: &str,
    focused: bool,
    theme: &Theme,
) -> Line<'static> {
    let label_style = if focused {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        theme.dim_style()
    };
    let mut spans = vec![Span::styled(format!(" {label:<8}"), label_style)];
    if value.is_empty() && !focused {
        spans.push(Span::styled(format!(" {placeholder} "), theme.dim_style()));
    } else {
        let style = if focused {
            Style::default()
                .fg(theme.highlight_fg)
                .bg(theme.highlight_bg)
        } else {
            Style::default().fg(theme.fg)
        };
        let cursor = if focused { "█" } else { "" };
        spans.push(Span::styled(format!(" {value}{cursor} "), style));
    }
    Line::from(spans)
}

fn send_code_line(remaining: u64, busy: bool, theme: &Theme) -> Line<'static> {
    if remaining > 0 {
        Line::from(Span::styled(
            format!("  发送验证码   剩余 {remaining}s"),
            theme.dim_style(),
        ))
    } else if busy {
        Line::from(Span::styled("  发送验证码…", theme.dim_style()))
    } else {
        Line::from(Span::styled(
            "  发送验证码 ",
            Style::default()
                .fg(theme.bg)
                .bg(theme.accent_alt)
                .add_modifier(Modifier::BOLD),
        ))
    }
}

fn render_info_tab(frame: &mut Frame, area: Rect, state: &AppState) {
    let theme = state.theme;
    let inner = pane(frame, area, "账号信息", true, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let Some(account) = state.account.account.as_ref() else {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    "未登录",
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::default(),
                Line::from(Span::styled("按 Tab 切换到扫码登录", theme.dim_style())),
            ])
            .alignment(Alignment::Center)
            .style(theme.base()),
            inner,
        );
        return;
    };

    let rows = vec![
        (
            "昵称",
            account.nickname.clone().unwrap_or_else(|| "—".to_string()),
        ),
        ("用户 ID", account.userid.to_string()),
        ("会员", account.vip_label().to_string()),
        ("令牌", account.token_hint()),
        ("保存时间", format_saved_at(account.saved_at)),
        ("平台", account.platform.label().to_string()),
    ];
    let selection = state.account_selected.min(rows.len().saturating_sub(1));
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (index, (label, value)) in rows.into_iter().enumerate() {
        let selected = index == selection;
        lines.push(
            Line::from(vec![
                Span::styled(
                    format!(" {}", text::pad_right(label, 10)),
                    theme.dim_style(),
                ),
                Span::styled(
                    text::truncate(&value, usize::from(inner.width.saturating_sub(12))),
                    Style::default().fg(if selected {
                        theme.highlight_fg
                    } else {
                        theme.fg
                    }),
                ),
            ])
            .style(if selected {
                theme.row_style(true)
            } else {
                Style::default()
            }),
        );
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        " r 刷新令牌    l 登出",
        theme.dim_style(),
    )));
    frame.render_widget(Paragraph::new(lines).style(theme.base()), inner);
}

/// Format a unix-seconds timestamp as a local (UTC+8) clock string.
///
/// The UI deliberately avoids a date-time dependency; the few-line civil
/// conversion below is enough for the profile row.
fn format_saved_at(secs: u64) -> String {
    if secs == 0 {
        return "—".to_string();
    }
    let local = secs.saturating_add(8 * 3600);
    let days = (local / 86_400) as i64;
    let rem = local % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        rem / 3600,
        (rem % 3600) / 60
    )
}

/// Howard Hinnant's civil-from-days algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (year + i64::from(month <= 2), month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Action;
    use crate::keymap::Keymap;
    use crate::state::{AccountView, Screen};
    use mm_core::{DeviceIdentity, Platform};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn buffer_text(state: &mut AppState, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| crate::render(frame, state))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let content = buffer.content();
        let text = (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| content[(y * width + x) as usize].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        // Wide glyphs leave a spacer cell in the test buffer; drop whitespace so
        // assertions match the visible text rather than cell layout.
        text.chars().filter(|ch| !ch.is_whitespace()).collect()
    }

    #[test]
    fn phone_validation_table() {
        assert!(AccountView::valid_phone("13800138000"));
        assert!(!AccountView::valid_phone("12345"));
        assert!(!AccountView::valid_phone("1380013800a"));
        assert!(!AccountView::valid_phone("23800138000"));
        assert!(AccountView::valid_code("1234"));
        assert!(AccountView::valid_code("123456"));
        assert!(!AccountView::valid_code("123"));
        assert!(!AccountView::valid_code("12345a"));
    }

    #[test]
    fn account_tabs_and_phone_error_render() {
        for (width, height) in [(80u16, 24u16), (60, 24)] {
            let mut state = AppState::demo();
            state.navigate(Screen::Account);
            state.account.tab = AccountTab::Phone;
            state.account.mobile = "12345".to_string();
            state.account.code = "1234".to_string();
            let actions = crate::handle_key(&mut state, key(KeyCode::Enter), &Keymap::default());
            assert!(matches!(actions.as_slice(), [Action::None]));
            assert_eq!(state.account.message.as_deref(), Some("请输入正确的手机号"));
            let text = buffer_text(&mut state, width, height);
            for title in AccountTab::ALL.iter().map(|tab| tab.title()) {
                assert!(text.contains(title), "missing {title} at {width}x{height}");
            }
            assert!(
                text.contains("请输入正确的手机号"),
                "missing phone error at {width}x{height}:\n{text}"
            );
        }
    }

    #[test]
    fn qr_tab_falls_back_to_url_in_narrow_terminal() {
        let mut state = AppState::demo();
        state.navigate(Screen::Account);
        state.account.tab = AccountTab::Qr;
        state.account.qr =
            crate::widgets::qr::build_qr("https://login.kugou.com/qrcode?appid=3116");
        let text = buffer_text(&mut state, 60, 24);
        assert!(text.contains("登录链接"));
        assert!(text.contains("https://"));
        assert!(text.contains("等待扫码"));
    }

    #[test]
    fn info_tab_shows_profile_and_token_hint() {
        let mut state = AppState::demo();
        state.navigate(Screen::Account);
        state.account.tab = AccountTab::Info;
        let mut auth = AuthMaterial::new(
            Platform::Lite,
            888_888,
            "abcdef1234567890",
            DeviceIdentity::default(),
        );
        auth.nickname = Some("小酷".to_string());
        auth.vip_type = 1;
        auth.saved_at = 1_700_000_000;
        state.set_auth_material(auth);
        let text = buffer_text(&mut state, 100, 30);
        assert!(text.contains("小酷"));
        assert!(text.contains("888888"));
        assert!(text.contains("VIP"));
        assert!(text.contains("abcdef"));
        assert!(text.contains("2023-11-15"));
    }

    #[test]
    fn info_tab_without_account_hints_at_qr_tab() {
        let mut state = AppState::demo();
        state.navigate(Screen::Account);
        state.account.tab = AccountTab::Info;
        let text = buffer_text(&mut state, 80, 24);
        assert!(text.contains("未登录"));
        assert!(text.contains("按Tab切换到扫码登录"));
    }
}
