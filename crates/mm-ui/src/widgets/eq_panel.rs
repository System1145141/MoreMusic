//! The three tab equalizer panel: 31 band sliders, 23 effect sliders and the
//! advanced page, mirroring the MoeKoe browser plugin.

use mm_core::eq::{GAIN_MAX, GAIN_MIN, Q_MAX};
use mm_core::presets::{BUILTIN_PRESETS, EFFECT_CATEGORIES, EFFECT_DEFS};
use mm_core::{ChannelMode, SpatialSettings};
use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};

use crate::state::{EqPanel, EqTab};
use crate::theme::Theme;
use crate::widgets::{self, spectrum, tabs, text};

/// Width of the dB scale column.
pub const SCALE_W: u16 = 6;
/// Rows reserved under the sliders for the frequency axis.
pub const AXIS_H: u16 = 2;
/// Number of bands (re-exported for layout maths).
pub const BANDS: usize = 31;

/// Strip characters for a filled slider.
const BAR: char = '█';
/// The unfilled slider track.
const TRACK: char = '│';
/// The knob.
const KNOB: char = '●';

/// Geometry of the 31 slider columns inside an area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sliders {
    /// Left edge of the first column.
    pub x: u16,
    /// Total width covered by all columns.
    pub width: u16,
    /// Width of one column (at least 1).
    pub cell: u16,
}

/// Compute the slider grid for an area.
pub fn slider_grid(area: Rect) -> Sliders {
    let x = area.x + SCALE_W.min(area.width);
    let avail = area.width.saturating_sub(SCALE_W);
    let cell = (avail / BANDS as u16).max(1);
    Sliders {
        x,
        width: cell.saturating_mul(BANDS as u16),
        cell,
    }
}

/// Centre column of one band, or None when the band does not exist.
pub fn band_center(area: Rect, band: usize) -> Option<u16> {
    if band >= BANDS {
        return None;
    }
    let grid = slider_grid(area);
    if grid.width == 0 {
        return None;
    }
    Some(grid.x + grid.cell * band as u16 + grid.cell / 2)
}

/// Hit-test a terminal column against the 31 sliders.
pub fn band_at(area: Rect, x: u16) -> Option<usize> {
    let grid = slider_grid(area);
    if grid.width == 0 || x < grid.x || x >= grid.x + grid.width {
        return None;
    }
    Some(usize::from((x - grid.x) / grid.cell).min(BANDS - 1))
}

/// Column rectangles of the 31 band sliders on the Bands tab.
pub fn slider_rects(area: Rect, tab: EqTab, panel: &EqPanel) -> Vec<(usize, Rect)> {
    if tab != EqTab::Bands || area.width == 0 || area.height <= 1 {
        return Vec::new();
    }
    let body = Rect::new(
        area.x,
        area.y.saturating_add(1),
        area.width,
        area.height.saturating_sub(1),
    );
    let custom_h = 1u16;
    let hint_h = u16::from(panel.editing_preset.is_some());
    let header_h = 1 + custom_h + hint_h;
    let info_h = 1;
    let body_h = body.height.saturating_sub(header_h + info_h + AXIS_H);
    if body_h < 3 || body.width < 12 {
        return Vec::new();
    }
    let slider_top = body.y.saturating_add(header_h);
    let grid = slider_grid(Rect::new(body.x, slider_top, body.width, body_h));
    (0..BANDS)
        .filter_map(|band| {
            let x = grid.x + grid.cell * band as u16;
            if x >= body.right() {
                return None;
            }
            let width = grid.cell.min(body.right().saturating_sub(x));
            Some((band, Rect::new(x, slider_top, width, body_h)))
        })
        .collect()
}

/// Whether the Bands tab has room for the preset rows and sliders.
fn bands_body_fits(area: Rect, panel: &EqPanel) -> bool {
    let hint_h = u16::from(panel.editing_preset.is_some());
    let header_h = 1 + 1 + hint_h;
    let body_h = area.height.saturating_sub(header_h + 1 + AXIS_H);
    body_h >= 3 && area.width >= 12
}

/// One visible chip in a preset row: index into the row's presets, its start
/// column, and its rendered width in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ChipPlacement {
    index: usize,
    x: u16,
    width: u16,
}

/// Lay out a chip row (`prefix` followed by `" name "` chips separated by one
/// space) so the window always contains `focus`. The window grows in a
/// balanced fashion around the focus until the row width is exhausted, giving
/// the same smooth sliding as the online tab strip. Rendering and hit-testing
/// both use these placements.
fn chip_placements(area: Rect, prefix: &str, names: &[&str], focus: usize) -> Vec<ChipPlacement> {
    if names.is_empty() || area.width == 0 {
        return Vec::new();
    }
    let max = usize::from(area.width);
    let prefix_w = text::width(prefix);
    let widths: Vec<usize> = names
        .iter()
        .map(|name| text::width(&format!(" {name} ")))
        .collect();
    let focus = focus.min(names.len() - 1);
    let mut start = focus;
    let mut end = focus + 1;
    let mut used = prefix_w.saturating_add(widths[focus]).saturating_add(1);
    loop {
        let mut grew = false;
        if start > 0 {
            let need = widths[start - 1] + 1;
            if used + need <= max {
                start -= 1;
                used += need;
                grew = true;
            }
        }
        if end < names.len() {
            let need = widths[end] + 1;
            if used + need <= max {
                end += 1;
                used += need;
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    let mut x = area.x.saturating_add(prefix_w.min(max) as u16);
    let mut placements = Vec::with_capacity(end - start);
    for (index, width) in widths.iter().enumerate().take(end).skip(start) {
        let width = (*width).min(usize::from(u16::MAX)) as u16;
        placements.push(ChipPlacement { index, x, width });
        x = x.saturating_add(width.saturating_add(1));
    }
    placements
}

fn chip_placement_rects(area: Rect, placements: &[ChipPlacement]) -> Vec<(usize, Rect)> {
    let right = area.right();
    placements
        .iter()
        .filter_map(|chip| {
            let end = chip.x.saturating_add(chip.width).min(right);
            (chip.x < right && end > chip.x)
                .then(|| (chip.index, Rect::new(chip.x, area.y, end - chip.x, 1)))
        })
        .collect()
}

/// Clickable rectangles of the built-in preset chips on the Bands tab's
/// first row (same scrolled window as `render_presets`).
pub fn builtin_preset_rects(area: Rect, panel: &EqPanel) -> Vec<(usize, Rect)> {
    if !bands_body_fits(area, panel) {
        return Vec::new();
    }
    let names: Vec<&str> = BUILTIN_PRESETS.iter().map(|p| p.name).collect();
    let placements = chip_placements(area, "预设 ", &names, panel.preset_index);
    chip_placement_rects(area, &placements)
}

/// Clickable rectangles of the custom preset chips on the Bands tab's
/// second row (same scrolled window as `render_custom_presets`).
pub fn custom_preset_rects(area: Rect, panel: &EqPanel) -> Vec<(usize, Rect)> {
    if !bands_body_fits(area, panel) {
        return Vec::new();
    }
    let row = Rect {
        y: area.y.saturating_add(1),
        ..area
    };
    let names: Vec<&str> = panel
        .custom_presets
        .iter()
        .map(|(_, name)| name.as_str())
        .collect();
    let placements = chip_placements(row, "自定义 ", &names, panel.custom_index);
    chip_placement_rects(row, &placements)
}

/// Map a terminal row inside a slider column to a gain in dB.
pub fn y_to_gain(rect: Rect, y: u16) -> f32 {
    if rect.height <= 1 {
        return 0.0;
    }
    let t = (f32::from(y.saturating_sub(rect.y)) / f32::from(rect.height - 1)).clamp(0.0, 1.0);
    GAIN_MIN + (GAIN_MAX - GAIN_MIN) * (1.0 - t)
}

/// One row of the effects tab.
enum EffectRow {
    Heading(&'static str),
    Effect(usize),
}

fn effect_rows() -> Vec<EffectRow> {
    let mut rows = Vec::new();
    let mut current = "";
    for (i, def) in EFFECT_DEFS.iter().enumerate() {
        if def.category != current {
            current = def.category;
            let name = EFFECT_CATEGORIES
                .iter()
                .find(|c| c.key == current)
                .map(|c| c.name)
                .unwrap_or(current);
            rows.push(EffectRow::Heading(name));
        }
        rows.push(EffectRow::Effect(i));
    }
    rows
}

fn channel_label(mode: ChannelMode) -> &'static str {
    match mode {
        ChannelMode::Stereo => "立体声",
        ChannelMode::Left => "左声道",
        ChannelMode::Right => "右声道",
        ChannelMode::Independent => "独立声道",
    }
}

/// Draw the whole panel: tab bar plus the active tab's body.
pub fn render(frame: &mut Frame, area: Rect, panel: &EqPanel, theme: &Theme) {
    render_with_spatial(frame, area, panel, &SpatialSettings::default(), theme);
}

/// Draw the whole panel including the spatial tab's live settings (M5-09).
pub fn render_with_spatial(
    frame: &mut Frame,
    area: Rect,
    panel: &EqPanel,
    spatial: &SpatialSettings,
    theme: &Theme,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let titles: Vec<&str> = EqTab::ALL.iter().map(|t| t.title()).collect();
    let active = EqTab::ALL.iter().position(|t| *t == panel.tab).unwrap_or(0);
    let body = tabs::render(frame, area, &titles, active, theme);
    match panel.tab {
        EqTab::Bands => render_bands(frame, body, panel, theme),
        EqTab::Effects => render_effects(frame, body, panel, theme),
        EqTab::Advanced => render_advanced(frame, body, panel, theme),
        EqTab::Spatial => render_spatial(frame, body, spatial, theme),
    }
}

/// The 空间音效 tab: status, wet mix, selected preset and the preset list.
///
/// Preset import/rename/delete live in Settings (音频 section) because they
/// need a typed path/name; this tab offers the fast controls (j/k preset,
/// h/l wet mix, Enter enable/disable).
fn render_spatial(frame: &mut Frame, area: Rect, spatial: &SpatialSettings, theme: &Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let w = usize::from(area.width);
    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(Line::from(vec![
        Span::styled(" 空间音效 (IR 卷积)  ", theme.dim_style()),
        Span::styled(
            if spatial.enabled { "开启" } else { "关闭" },
            Style::default()
                .fg(if spatial.enabled {
                    theme.accent
                } else {
                    theme.fg
                })
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    lines.push(Line::from(Span::styled(
        format!(
            " 干湿比: {:.0}%  (100% = 纯卷积湿声)",
            spatial.wet_percent.clamp(0.0, 100.0)
        ),
        Style::default().fg(theme.fg),
    )));
    let selected = spatial.selected.trim();
    let selected_label = if selected.is_empty() { "无" } else { selected };
    lines.push(Line::from(Span::styled(
        format!(" 当前预置: {selected_label}"),
        Style::default().fg(theme.fg).add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(Span::styled("─".repeat(w), theme.dim_style())));
    if spatial.presets.is_empty() {
        lines.push(Line::from(Span::styled(
            text::truncate(
                " 尚无预置：在 设置 → 音频 → 导入 IR 文件 输入本地 WAV/IRS 路径",
                w,
            ),
            theme.dim_style(),
        )));
    } else {
        for preset in &spatial.presets {
            let active = preset.name == selected;
            let row = format!(" {} {}", if active { ">" } else { " " }, preset.name);
            lines.push(Line::from(Span::styled(
                text::truncate(&row, w),
                if active {
                    Style::default()
                        .fg(theme.highlight_fg)
                        .bg(theme.highlight_bg)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.fg)
                },
            )));
        }
    }
    if usize::from(area.height) > lines.len() + 1 {
        lines.push(Line::from(Span::styled("", theme.dim_style())));
        lines.push(Line::from(Span::styled(
            text::truncate(
                " Enter 开关空间音效 · j/k 切换预置 · h/l 调整干湿比 (±5%) · 导入/重命名/删除见设置",
                w,
            ),
            theme.dim_style(),
        )));
        lines.push(Line::from(Span::styled(
            text::truncate(
                " 未启用时 DSP 主链与旧版 MoeKoe 31 段链逐位等价（bit-exact）",
                w,
            ),
            theme.dim_style(),
        )));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// The 31 vertical sliders with the dB scale and log frequency axis.
pub fn render_bands(frame: &mut Frame, area: Rect, panel: &EqPanel, theme: &Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let custom_h = 1u16;
    let hint_h = u16::from(panel.editing_preset.is_some());
    let header_h = 1 + custom_h + hint_h;
    let info_h = 1;
    let body_h = area.height.saturating_sub(header_h + info_h + AXIS_H);
    if body_h < 3 || area.width < 12 {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "窗口太小，无法显示均衡器",
                theme.dim_style(),
            ))),
            area,
        );
        return;
    }
    render_presets(
        frame,
        Rect::new(area.x, area.y, area.width, 1),
        panel,
        theme,
    );
    let mut header_y = area.y + 1;
    render_custom_presets(
        frame,
        Rect::new(area.x, header_y, area.width, 1),
        panel,
        theme,
    );
    header_y += 1;
    if panel.editing_preset.is_some() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "编辑预设名 · Enter 确认 · Esc 取消",
                theme.dim_style(),
            ))),
            Rect::new(area.x, header_y, area.width, 1),
        );
    }
    let slider_top = area.y + header_h;
    let slider_area = Rect::new(area.x, slider_top, area.width, body_h);
    let grid = slider_grid(slider_area);
    let zero_y = slider_top + spectrum::gain_to_y(0.0, body_h);

    // dB scale.
    for (label, gain) in [
        ("+6", GAIN_MAX),
        ("+3", 3.0),
        (" 0", 0.0),
        ("-3", -3.0),
        ("-6", GAIN_MIN),
    ] {
        let y = slider_top + spectrum::gain_to_y(gain, body_h);
        if y < slider_top + body_h {
            widgets::put(frame.buffer_mut(), area.x, y, '┤', theme.dim_style());
            widgets::put_str(frame.buffer_mut(), area.x + 1, y, label, theme.dim_style());
        }
    }
    // Zero line.
    for x in grid.x..grid.x + grid.width {
        widgets::put(frame.buffer_mut(), x, zero_y, '─', theme.dim_style());
    }
    for band in 0..BANDS {
        let cx = grid.x + grid.cell * band as u16 + grid.cell / 2;
        let focused = band == panel.band;
        let gain = panel.band_gain(band);
        let knob_y = slider_top + spectrum::gain_to_y(gain, body_h);
        let column_style = if focused {
            Style::default().bg(theme.highlight_bg)
        } else {
            Style::default()
        };
        if focused {
            for y in slider_top..slider_top + body_h {
                for dx in 0..grid.cell {
                    widgets::put(
                        frame.buffer_mut(),
                        grid.x + band as u16 * grid.cell + dx,
                        y,
                        ' ',
                        column_style,
                    );
                }
            }
        }
        for y in slider_top..slider_top + body_h {
            widgets::put(
                frame.buffer_mut(),
                cx,
                y,
                TRACK,
                theme.dim_style().patch(column_style),
            );
        }
        let (lo, hi) = if knob_y <= zero_y {
            (knob_y, zero_y)
        } else {
            (zero_y, knob_y)
        };
        let fill_style = Style::default()
            .fg(if gain >= 0.0 {
                theme.accent
            } else {
                theme.accent_alt
            })
            .patch(column_style);
        for y in lo..=hi {
            widgets::put(frame.buffer_mut(), cx, y, BAR, fill_style);
        }
        widgets::put(
            frame.buffer_mut(),
            cx,
            knob_y,
            KNOB,
            Style::default()
                .fg(if gain >= 0.0 {
                    theme.accent
                } else {
                    theme.accent_alt
                })
                .add_modifier(Modifier::BOLD)
                .patch(column_style),
        );
        // Independent mode: the other channel's knob, so both sides are visible.
        if let Some(other) = panel.band_gain_other(band) {
            let other_y = slider_top + spectrum::gain_to_y(other, body_h);
            let mark_x = if grid.cell > 1 {
                cx + grid.cell - 1
            } else {
                cx
            };
            widgets::put(
                frame.buffer_mut(),
                mark_x,
                other_y,
                '▏',
                Style::default()
                    .fg(theme.warning)
                    .add_modifier(Modifier::BOLD)
                    .patch(column_style),
            );
        }
        if focused {
            let mark_y = slider_top.saturating_sub(1);
            widgets::put(
                frame.buffer_mut(),
                cx,
                mark_y,
                '▼',
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            );
        }
    }
    // Frequency axis.
    let axis_y = slider_top + body_h;
    for x in grid.x..grid.x + grid.width {
        widgets::put(frame.buffer_mut(), x, axis_y, '─', theme.dim_style());
    }
    for freq in [20.0f32, 100.0, 500.0, 1000.0, 4000.0, 10000.0, 20000.0] {
        let x = grid.x + spectrum::freq_to_x(freq, grid.width);
        let label = if freq >= 1000.0 {
            format!("{}k", (freq / 1000.0).round() as u32)
        } else {
            format!("{}", freq as u32)
        };
        let start = x.saturating_sub(label.chars().count() as u16 / 2);
        widgets::put_str(
            frame.buffer_mut(),
            start,
            axis_y + 1,
            &label,
            theme.dim_style(),
        );
    }
    // Info line.
    let info_y = area.bottom().saturating_sub(1);
    let gain = panel.band_gain(panel.band);
    let q = panel.band_q(panel.band);
    let label = EqPanel::frequency_label(panel.band);
    let preset_key = panel.settings.preset.as_str();
    let preset = if preset_key.is_empty() {
        "自定义"
    } else {
        mm_core::presets::preset_by_key(preset_key)
            .map(|p| p.name)
            .or_else(|| panel.custom_name(preset_key))
            .unwrap_or(preset_key)
    };
    let channel = if panel.settings.channel_mode == ChannelMode::Independent {
        format!(
            "{}·编辑{}",
            channel_label(panel.settings.channel_mode),
            if panel.editing_channel == 0 {
                "左"
            } else {
                "右"
            }
        )
    } else {
        channel_label(panel.settings.channel_mode).to_string()
    };
    let mut info = vec![
        Span::styled(
            format!(" {label} "),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("{gain:+.1} dB "), Style::default().fg(theme.fg)),
        Span::styled(format!("Q {q:.1} "), theme.dim_style()),
        Span::styled(format!("│ {channel} │ 预设 {preset} "), theme.dim_style()),
    ];
    if panel.settings.enabled {
        info.push(Span::styled(
            "│ 已启用 ",
            Style::default().fg(theme.success),
        ));
    } else {
        info.push(Span::styled(
            "│ 已旁路 ",
            Style::default().fg(theme.warning),
        ));
    }
    if let Some(msg) = &panel.message {
        info.push(Span::styled(
            format!("│ {}", msg.chars().take(24).collect::<String>()),
            theme.dim_style(),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(info)),
        Rect::new(area.x, info_y, area.width, 1),
    );
    let _ = Q_MAX;
}

fn render_presets(frame: &mut Frame, area: Rect, panel: &EqPanel, theme: &Theme) {
    let names: Vec<&str> = BUILTIN_PRESETS.iter().map(|preset| preset.name).collect();
    let placements = chip_placements(area, "预设 ", &names, panel.preset_index);
    let mut spans: Vec<Span<'static>> = Vec::new();
    spans.push(Span::styled("预设 ", theme.dim_style()));
    for chip in placements {
        let preset = &BUILTIN_PRESETS[chip.index];
        let label = format!(" {} ", preset.name);
        let current = panel.settings.preset == preset.key;
        let cursor = panel.preset_index == chip.index;
        let style = if current {
            Style::default()
                .fg(theme.highlight_fg)
                .bg(theme.highlight_bg)
                .add_modifier(Modifier::BOLD)
        } else if cursor {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::UNDERLINED)
        } else {
            theme.dim_style()
        };
        spans.push(Span::styled(label, style));
        spans.push(Span::raw(" "));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(theme.base()),
        Rect::new(area.x, area.y, area.width, 1),
    );
}

/// Second preset row: user presets stored by mm-app.
fn render_custom_presets(frame: &mut Frame, area: Rect, panel: &EqPanel, theme: &Theme) {
    let max = usize::from(area.width);
    let mut spans: Vec<Span<'static>> = Vec::new();
    spans.push(Span::styled("自定义 ", theme.dim_style()));
    if panel.custom_presets.is_empty() {
        spans.push(Span::styled(
            "还没有自定义预设 · F2 保存当前设置",
            theme.dim_style(),
        ));
    } else {
        let names: Vec<&str> = panel
            .custom_presets
            .iter()
            .map(|(_, name)| name.as_str())
            .collect();
        let placements = chip_placements(area, "自定义 ", &names, panel.custom_index);
        let mut used = text::width("自定义 ");
        for chip in &placements {
            let (id, name) = &panel.custom_presets[chip.index];
            let label = format!(" {name} ");
            let current = panel.settings.preset == *id;
            let cursor = panel.custom_index == chip.index;
            let style = if current {
                Style::default()
                    .fg(theme.highlight_fg)
                    .bg(theme.highlight_bg)
                    .add_modifier(Modifier::BOLD)
            } else if cursor {
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::UNDERLINED)
            } else {
                theme.dim_style()
            };
            spans.push(Span::styled(label, style));
            spans.push(Span::raw(" "));
            used = usize::from(chip.x.saturating_sub(area.x))
                .saturating_add(usize::from(chip.width))
                .saturating_add(1);
        }
        let hint = " F2 保存  F3 应用  F4 删除  F5 重命名";
        if used + text::width(hint) <= max {
            spans.push(Span::styled(hint, theme.dim_style()));
        }
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(theme.base()),
        Rect::new(area.x, area.y, area.width, 1),
    );
}

/// The 23 effect sliders grouped into four categories.
#[allow(clippy::explicit_counter_loop)]
pub fn render_effects(frame: &mut Frame, area: Rect, panel: &EqPanel, theme: &Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let rows = effect_rows();
    let focus_row = rows
        .iter()
        .position(|r| matches!(r, EffectRow::Effect(i) if *i == panel.effects_index))
        .unwrap_or(0);
    let visible = usize::from(area.height.saturating_sub(1));
    let offset = crate::state::scroll_window(0, focus_row, visible, rows.len());
    let mut y = area.y;
    for row in rows.iter().skip(offset).take(visible) {
        if y >= area.bottom().saturating_sub(1) {
            break;
        }
        match row {
            EffectRow::Heading(name) => {
                frame.render_widget(
                    Paragraph::new(Line::from(Span::styled(
                        format!(" {name} "),
                        Style::default()
                            .fg(theme.accent_alt)
                            .add_modifier(Modifier::BOLD),
                    ))),
                    Rect::new(area.x, y, area.width, 1),
                );
            }
            EffectRow::Effect(i) => {
                let def = &EFFECT_DEFS[*i];
                let value = panel.effect_value(def.key);
                let focused = *i == panel.effects_index;
                let line = effect_line(*i, def, value, area.width, focused, theme);
                frame.render_widget(
                    Paragraph::new(line).style(if focused {
                        theme.row_style(true)
                    } else {
                        theme.base()
                    }),
                    Rect::new(area.x, y, area.width, 1),
                );
            }
        }
        y += 1;
    }
    let footer = panel
        .message
        .as_deref()
        .unwrap_or("← → 调整效果量 (0-100) · p 改值 · x 重置");
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            text::truncate(footer, usize::from(area.width)),
            theme.dim_style(),
        ))),
        Rect::new(area.x, area.bottom().saturating_sub(1), area.width, 1),
    );
}

fn effect_line(
    index: usize,
    def: &mm_core::presets::EffectDef,
    value: f32,
    width: u16,
    focused: bool,
    theme: &Theme,
) -> Line<'static> {
    let bar_w = width.saturating_sub(34).clamp(6, 24);
    let filled = ((value / 100.0).clamp(0.0, 1.0) * bar_w as f32).round() as u16;
    let name = format!("{:>2} {} ", index + 1, def.name);
    let base = if focused {
        theme.row_style(true)
    } else {
        theme.base()
    };
    let mut spans = vec![
        Span::styled(text::pad_right(&name, 22), base),
        Span::styled(
            BAR.to_string().repeat(usize::from(filled)),
            Style::default().fg(theme.accent).patch(base),
        ),
        Span::styled(
            '░'
                .to_string()
                .repeat(usize::from(bar_w.saturating_sub(filled))),
            theme.dim_style().patch(base),
        ),
        Span::styled(
            format!(" {:>3.0}% ", value),
            if focused { base } else { theme.dim_style() },
        ),
    ];
    if width > 70 {
        spans.push(Span::styled(
            text::truncate(def.desc, usize::from(width.saturating_sub(60))),
            theme.dim_style().patch(base),
        ));
    }
    Line::from(spans)
}

/// The advanced page: channel mode, dynamics, reference, output chain.
#[allow(clippy::explicit_counter_loop)]
pub fn render_advanced(frame: &mut Frame, area: Rect, panel: &EqPanel, theme: &Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let items = panel.advanced_items();
    let visible = usize::from(area.height.saturating_sub(4));
    let offset = crate::state::scroll_window(0, panel.advanced_index, visible, items.len());
    let mut y = area.y;
    for (i, item) in items.iter().enumerate().skip(offset).take(visible) {
        if y >= area.bottom().saturating_sub(4) {
            break;
        }
        let focused = i == panel.advanced_index;
        let mut spans = vec![Span::styled(
            text::pad_right(&format!(" {}", item.label), 24),
            if focused {
                theme.row_style(true)
            } else {
                theme.base()
            },
        )];
        let value_style = if item.key.is_action() {
            Style::default().fg(theme.accent_alt)
        } else {
            Style::default().fg(theme.fg)
        };
        spans.push(Span::styled(
            text::truncate(&item.value, usize::from(area.width.saturating_sub(26))),
            value_style.patch(if focused {
                theme.row_style(true)
            } else {
                theme.base()
            }),
        ));
        frame.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect::new(area.x, y, area.width, 1),
        );
        y += 1;
    }
    let selected = items.get(panel.advanced_index);
    let hint = selected
        .map(|item| {
            if item.key.is_action() {
                format!("Enter 执行：{}", item.label)
            } else {
                format!("← → 调整：{}", item.label)
            }
        })
        .unwrap_or_default();
    let split = area.bottom().saturating_sub(3);
    if split > area.y {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                text::truncate(&hint, usize::from(area.width)),
                theme.dim_style(),
            ))),
            Rect::new(area.x, split, area.width, 1),
        );
        let summary = format!(
            "通道 {} · 动态EQ {} · 中侧 {} · 线性相位 {} · 真峰值 {}",
            channel_label(panel.settings.channel_mode),
            on_off(
                panel
                    .settings
                    .dynamic_eq
                    .as_ref()
                    .map(|d| d.enabled)
                    .unwrap_or(false)
            ),
            on_off(panel.settings.mid_side_enabled),
            on_off(panel.settings.linear_phase_enabled),
            on_off(panel.settings.true_peak().enabled),
        );
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                text::truncate(&summary, usize::from(area.width)),
                theme.dim_style(),
            ))),
            Rect::new(area.x, split + 1, area.width, 1),
        );
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "o/s 分享码  i 导入  c/v 参考  r 全部重置  b 旁路",
                theme.dim_style(),
            ))),
            Rect::new(area.x, split + 2, area.width, 1),
        );
    }
}

fn on_off(value: bool) -> &'static str {
    if value { "开" } else { "关" }
}

/// Geometry of the share-code modal drawn over the equalizer.
pub fn share_rect(area: Rect) -> Rect {
    widgets::modal(area, 72, 10)
}

/// The share-code modal drawn over the equalizer.
pub fn render_share(frame: &mut Frame, area: Rect, panel: &EqPanel, theme: &Theme) {
    let Some(buffer) = panel.share_buffer.as_ref() else {
        return;
    };
    let rect = share_rect(area);
    frame.render_widget(Clear, rect);
    let title = if panel.share_import {
        "导入分享码"
    } else {
        "分享码"
    };
    let block = theme.block(title, true);
    let inner = block.inner(rect);
    frame.render_widget(Paragraph::new("").block(block).style(theme.base()), rect);
    let hint = if panel.share_import {
        "粘贴 MEQ:2.0: 开头的分享码后按 Enter 导入，Esc 取消"
    } else {
        "已生成分享码，复制下面文本；Enter 或 Esc 关闭"
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(hint, theme.dim_style()))).wrap(Wrap { trim: true }),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    let body = Rect::new(
        inner.x,
        inner.y + 2,
        inner.width,
        inner.height.saturating_sub(4),
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            buffer.clone(),
            Style::default().fg(theme.fg).bg(theme.highlight_bg),
        )))
        .wrap(Wrap { trim: false }),
        body,
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "Enter 确定   Esc 取消",
            theme.dim_style(),
        )))
        .alignment(Alignment::Center),
        Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1),
    );
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]
    use super::*;
    use crate::state::{AdvancedKey, EqPanel};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn draw(panel: &EqPanel, width: u16, height: u16) -> String {
        let theme = Theme::dark();
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| {
                let area = frame.area();
                render(frame, area, panel, &theme);
                render_share(frame, area, panel, &theme);
            })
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
    fn slider_hit_test_maps_columns_to_bands() {
        let area = Rect::new(0, 0, 100, 20);
        let grid = slider_grid(area);
        assert_eq!(band_at(area, grid.x), Some(0));
        let center10 = band_center(area, 10).expect("center");
        assert_eq!(band_at(area, center10), Some(10));
        let last = band_center(area, 30).expect("center");
        assert_eq!(band_at(area, last), Some(30));
        assert_eq!(band_at(area, grid.x + grid.width), None);
        assert_eq!(band_at(area, 0), None);
        assert_eq!(band_center(area, 31), None);
    }

    #[test]
    fn band_columns_are_contiguous() {
        let area = Rect::new(0, 0, 160, 30);
        let grid = slider_grid(area);
        assert_eq!(grid.width, grid.cell * 31);
        assert!(grid.cell >= 1);
    }

    #[test]
    fn bands_tab_renders_axis_and_presets() {
        let panel = EqPanel::default();
        let text = draw(&panel, 160, 40);
        assert!(text.contains("均衡器"));
        assert!(text.contains("预设"));
        assert!(text.contains("平坦"));
        assert!(text.contains("20"));
        assert!(text.contains("20k"));
    }

    #[test]
    fn effects_tab_lists_categories_and_values() {
        let mut panel = EqPanel::default();
        panel.tab = EqTab::Effects;
        let text = draw(&panel, 160, 48);
        assert!(text.contains("基础增强"));
        assert!(text.contains("空间效果"));
        assert!(text.contains('%'));
    }

    #[test]
    fn advanced_tab_renders_values() {
        let mut panel = EqPanel::default();
        panel.tab = EqTab::Advanced;
        panel.advanced_index = 0;
        assert_eq!(panel.advanced_key(), AdvancedKey::ALL[0]);
        let text = draw(&panel, 140, 48);
        assert!(text.contains("声道模式"));
        assert!(text.contains("立体声"));
        assert!(text.contains("分享码"));
    }

    #[test]
    fn share_modal_renders_buffer() {
        let mut panel = EqPanel::default();
        panel.share_buffer = Some("MEQ:2.0:abc".to_string());
        let text = draw(&panel, 120, 30);
        assert!(text.contains("MEQ:2.0:abc"));
    }

    #[test]
    fn custom_preset_row_lists_user_presets() {
        let mut panel = EqPanel::default();
        panel.custom_presets = vec![
            ("custom:one".to_string(), "我的预设".to_string()),
            ("custom:two".to_string(), "夜间".to_string()),
        ];
        panel.settings.preset = "custom:one".to_string();
        panel.custom_index = 1;
        let text = draw(&panel, 80, 24);
        assert!(text.contains("自定义"), "custom row missing: {text}");
        assert!(text.contains("我的预设"));
        let text = draw(&panel, 160, 40);
        assert!(text.contains("我的预设"));
        assert!(text.contains("夜间"));
        assert!(text.contains("F2保存") || text.contains("F2"));
        assert!(
            text.contains("预设我的预设"),
            "info line should show the custom name: {text}"
        );
    }

    fn row_text(panel: &EqPanel, width: u16, height: u16, row: u16) -> String {
        let theme = Theme::dark();
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), panel, &theme))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        (0..width)
            .map(|x| buffer[(x, row)].symbol().to_string())
            .collect::<String>()
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect()
    }

    #[test]
    fn preset_row_scrolls_with_the_cursor() {
        let mut panel = EqPanel::default();
        panel.preset_index = 20;
        let row = row_text(&panel, 80, 24, 1);
        assert!(
            row.contains(BUILTIN_PRESETS[20].name),
            "focused chip must stay visible: {row:?}"
        );
        assert!(
            !row.contains(BUILTIN_PRESETS[0].name),
            "preset row should scroll past the first chip: {row:?}"
        );
        assert!(row.starts_with("预设"), "prefix must remain: {row:?}");

        panel.preset_index = 34;
        let row = row_text(&panel, 80, 24, 1);
        assert!(
            row.contains(BUILTIN_PRESETS[34].name),
            "last chip must stay visible: {row:?}"
        );
        assert!(
            !row.contains(BUILTIN_PRESETS[20].name),
            "preset row should follow the cursor to the end: {row:?}"
        );
    }

    #[test]
    fn custom_preset_row_scrolls_with_the_cursor() {
        let mut panel = EqPanel::default();
        panel.custom_presets = (0..12)
            .map(|i| (format!("custom:{i}"), format!("预设{i:02}")))
            .collect();
        panel.custom_index = 10;
        let row = row_text(&panel, 80, 24, 2);
        assert!(row.contains("预设10"), "focused custom chip: {row:?}");
        assert!(
            !row.contains("预设00"),
            "custom row should scroll past the first chip: {row:?}"
        );
    }

    #[test]
    fn empty_custom_row_hints_at_f2() {
        let panel = EqPanel::default();
        let text = draw(&panel, 120, 30);
        assert!(text.contains("还没有自定义预设"));
    }

    #[test]
    fn small_area_does_not_panic() {
        let panel = EqPanel::default();
        for (w, h) in [(10u16, 4u16), (20, 6), (40, 8)] {
            let _ = draw(&panel, w, h);
        }
    }
}

#[cfg(test)]
mod v050_spatial_tab_tests {
    use super::*;
    use mm_core::{SpatialPreset, SpatialSettings};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn draw(panel: &EqPanel, spatial: &SpatialSettings) -> String {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let theme = Theme::default();
        terminal
            .draw(|frame| render_with_spatial(frame, frame.area(), panel, spatial, &theme))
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
    fn spatial_tab_lists_status_presets_and_hints() {
        let panel = EqPanel {
            tab: EqTab::Spatial,
            ..Default::default()
        };
        let spatial = SpatialSettings {
            enabled: true,
            wet_percent: 35.0,
            selected: "音乐厅".to_string(),
            presets: vec![
                SpatialPreset {
                    name: "音乐厅".into(),
                    path: "a.wav".into(),
                },
                SpatialPreset {
                    name: "小房间".into(),
                    path: "b.wav".into(),
                },
            ],
        };
        let text = draw(&panel, &spatial);
        assert!(text.contains("空间音效"), "tab title: {text}");
        assert!(text.contains("开启"));
        assert!(text.contains("35%"), "wet percent: {text}");
        assert!(text.contains("音乐厅"));
        assert!(text.contains("小房间"));
        assert!(text.contains("Enter开关"));
        assert!(text.contains("逐位等价"));
        let empty = SpatialSettings::default();
        let text = draw(&panel, &empty);
        assert!(text.contains("关闭"));
        assert!(text.contains("尚无预置"));
    }
}
