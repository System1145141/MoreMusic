//! Spectrum analyser widget: 64 logarithmic bars with the 31 point EQ curve
//! overlaid on top, mirroring the MoeKoe plugin's canvas.

use mm_core::SpectrumFrame;
use mm_core::eq::{EQ_FREQUENCIES, GAIN_MAX, GAIN_MIN};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use crate::theme::Theme;
use crate::widgets::put;

/// Number of bars in the analyser.
pub const BAR_COUNT: usize = 64;

/// Lowest analysed frequency, in Hz.
pub const F_MIN: f32 = 20.0;
/// Highest analysed frequency, in Hz.
pub const F_MAX: f32 = 20_000.0;

const DECADE_MIN: f32 = 1.301_03; // log10(20)
const DECADE_MAX: f32 = 4.301_03; // log10(20000)
const DECADE_SPAN: f32 = DECADE_MAX - DECADE_MIN;

/// Map a frequency to a column using the same log scale as the plugin.
pub fn freq_to_x(freq: f32, width: u16) -> u16 {
    if width <= 1 {
        return 0;
    }
    let f = freq.clamp(F_MIN, F_MAX);
    let t = (f.log10() - DECADE_MIN) / DECADE_SPAN;
    let x = (t * f32::from(width - 1)).round();
    (x.clamp(0.0, f32::from(width - 1))) as u16
}

/// Inverse of [`freq_to_x`]: the centre frequency of a column.
pub fn x_to_freq(x: u16, width: u16) -> f32 {
    if width <= 1 {
        return F_MIN;
    }
    let t = (f32::from(x) + 0.5) / f32::from(width);
    10f32.powf(DECADE_MIN + t.clamp(0.0, 1.0) * DECADE_SPAN)
}

/// Map a gain in dB to a row, with +gain near the top.
pub fn gain_to_y(gain: f32, height: u16) -> u16 {
    if height <= 1 {
        return 0;
    }
    let span = GAIN_MAX - GAIN_MIN;
    let t = ((gain.clamp(GAIN_MIN, GAIN_MAX) - GAIN_MIN) / span).clamp(0.0, 1.0);
    let y = (1.0 - t) * f32::from(height - 1);
    (y.round().clamp(0.0, f32::from(height - 1))) as u16
}

/// Interpolate the curve at an arbitrary frequency (log-linear between bands).
pub fn gain_at(gains: &[f32; 31], freq: f32) -> f32 {
    let f = freq.clamp(F_MIN, F_MAX).log10();
    let first = EQ_FREQUENCIES[0].log10();
    if f <= first {
        return gains[0];
    }
    for i in 1..EQ_FREQUENCIES.len() {
        let lo = EQ_FREQUENCIES[i - 1].log10();
        let hi = EQ_FREQUENCIES[i].log10();
        if f <= hi {
            let t = ((f - lo) / (hi - lo)).clamp(0.0, 1.0);
            return gains[i - 1] + (gains[i] - gains[i - 1]) * t;
        }
    }
    gains[EQ_FREQUENCIES.len() - 1]
}

/// The 31 curve vertices inside a rectangle, as (x, y) offsets.
pub fn curve_points(gains: &[f32; 31], width: u16, height: u16) -> Vec<(u16, u16)> {
    EQ_FREQUENCIES
        .iter()
        .enumerate()
        .map(|(i, freq)| (freq_to_x(*freq, width), gain_to_y(gains[i], height)))
        .collect()
}

/// Band means normalised to 0..=1, one per bar.
pub fn bar_levels(frame: &SpectrumFrame, count: usize) -> Vec<f32> {
    if count == 0 {
        return Vec::new();
    }
    let data = if frame.output.is_empty() {
        &frame.input
    } else {
        &frame.output
    };
    if data.is_empty() {
        return vec![0.0; count];
    }
    let peak = data.iter().fold(0.0f32, |acc, v| acc.max(v.abs()));
    if peak <= f32::EPSILON {
        return vec![0.0; count];
    }
    let nyquist = if frame.sample_rate == 0 {
        F_MAX * 2.0
    } else {
        frame.sample_rate as f32 / 2.0
    };
    let top = nyquist.clamp(F_MIN * 2.0, F_MAX);
    let ratio = top / F_MIN;
    let last_bin = (data.len() - 1).max(1) as f32;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let lo = F_MIN * ratio.powf(i as f32 / count as f32);
        let hi = F_MIN * ratio.powf((i + 1) as f32 / count as f32);
        let b0 = ((lo / nyquist) * last_bin).floor().max(0.0) as usize;
        let b1 = ((hi / nyquist) * last_bin).ceil().max(0.0) as usize;
        let b0 = b0.min(data.len() - 1);
        let b1 = b1.min(data.len() - 1).max(b0);
        let mut sum = 0.0f32;
        let mut n = 0usize;
        for value in &data[b0..=b1] {
            sum += value.abs();
            n += 1;
        }
        let mean = if n == 0 { 0.0 } else { sum / n as f32 };
        out.push((mean / peak).sqrt().clamp(0.0, 1.0));
    }
    out
}

/// Draw the analyser with an optional EQ curve overlay.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    data: &SpectrumFrame,
    gains: &[f32; 31],
    theme: &Theme,
    show_curve: bool,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let levels = bar_levels(data, usize::from(area.width));
    let height = f32::from(area.height);
    if show_curve && area.height >= 3 {
        let zero_y = area.y + gain_to_y(0.0, area.height);
        for x in 0..area.width {
            put(
                frame.buffer_mut(),
                area.x + x,
                zero_y,
                '┄',
                theme.dim_style(),
            );
        }
    }
    for (col, level) in levels.iter().enumerate() {
        let x = area.x + u16::try_from(col).unwrap_or(u16::MAX);
        if x >= area.right() {
            break;
        }
        let total_units = (height * 2.0).round() as u16;
        let units = (level * f32::from(total_units))
            .round()
            .clamp(0.0, f32::from(total_units)) as u16;
        for row in 0..area.height {
            let y = area.bottom() - 1 - row;
            let base = row * 2;
            let t = f32::from(row) / height.max(1.0);
            let style = theme.spectrum_style(t);
            if units >= base + 2 {
                put(frame.buffer_mut(), x, y, '█', style);
            } else if units == base + 1 {
                put(frame.buffer_mut(), x, y, '▄', style);
            }
        }
    }
    if show_curve && area.height >= 3 {
        let curve_style = Style::default()
            .fg(theme.accent_alt)
            .add_modifier(Modifier::BOLD);
        for x in 0..area.width {
            let freq = x_to_freq(x, area.width);
            let gain = gain_at(gains, freq);
            let y = area.y + gain_to_y(gain, area.height);
            put(frame.buffer_mut(), area.x + x, y, '•', curve_style);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]
    use super::*;

    #[test]
    fn log_mapping_endpoints() {
        assert_eq!(freq_to_x(20.0, 64), 0);
        assert_eq!(freq_to_x(20_000.0, 64), 63);
        assert_eq!(freq_to_x(1.0, 64), 0);
        assert_eq!(freq_to_x(60_000.0, 64), 63);
        let mid = freq_to_x(632.0, 64);
        assert!(mid > 25 && mid < 40, "mid = {mid}");
        let f = x_to_freq(32, 64);
        assert!(f > 500.0 && f < 900.0, "f = {f}");
    }

    #[test]
    fn gain_mapping_is_centred() {
        assert_eq!(gain_to_y(0.0, 11), 5);
        assert_eq!(gain_to_y(GAIN_MAX, 11), 0);
        assert_eq!(gain_to_y(GAIN_MIN, 11), 10);
        assert_eq!(gain_to_y(100.0, 11), 0);
    }

    #[test]
    fn bar_levels_are_normalised_and_monotonic_in_energy() {
        let mut frame = SpectrumFrame::default();
        frame.sample_rate = 48_000;
        frame.output = (0..1024).map(|i| i as f32 / 1024.0).collect();
        let levels = bar_levels(&frame, BAR_COUNT);
        assert_eq!(levels.len(), BAR_COUNT);
        assert!(levels.iter().all(|v| (0.0..=1.0).contains(v)));
        assert!(levels[BAR_COUNT - 1] > levels[0]);
        assert!((levels[BAR_COUNT - 1] - 1.0).abs() < 0.2);
    }

    #[test]
    fn empty_frame_is_flat() {
        let frame = SpectrumFrame::default();
        let levels = bar_levels(&frame, 64);
        assert_eq!(levels.len(), 64);
        assert!(levels.iter().all(|v| *v == 0.0));
        assert!(bar_levels(&frame, 0).is_empty());
    }

    #[test]
    fn curve_points_follow_gains() {
        let mut gains = [0.0f32; 31];
        gains[0] = GAIN_MAX;
        gains[30] = GAIN_MIN;
        let points = curve_points(&gains, 64, 21);
        assert_eq!(points.len(), 31);
        assert_eq!(points[0].1, 0);
        assert_eq!(points[30].1, 20);
        assert!((gain_at(&gains, 20.0) - GAIN_MAX).abs() < 1e-6);
    }

    #[test]
    fn interpolates_between_bands() {
        let mut gains = [0.0f32; 31];
        gains[0] = -6.0;
        gains[1] = 6.0;
        let mid = gain_at(&gains, 25.1);
        assert!(mid > -6.0 && mid < 6.0);
        assert!((gain_at(&gains, 5.0) + 6.0).abs() < 1e-6);
    }
}
