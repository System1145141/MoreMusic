//! MEQ 2.0 share codes.
//!
//! A share code is "MEQ:2.0:" followed by an LZString base64 of the JSON
//! payload. Only the selected groups are present; decoding starts from
//! EqSettings::default() and applies each present group with the plugin's
//! sanitisers (arrays must be exactly 31 finite numbers, gains clamp to
//! +/-6 dB, Q to 0.1..18, effect sliders to 0..100, and so on).

use crate::lzstring::{compress_to_base64, decompress_from_base64};
use mm_core::eq::{GAIN_MAX, GAIN_MIN, Q_MAX, Q_MIN};
use mm_core::{
    ChannelMode, DcFilterSettings, DitherSettings, DynamicEqSettings, EQ_BAND_COUNT,
    EffectsSettings, EqSettings, TruePeakSettings,
};
use serde::{Serialize, Serializer};
use serde_json::Value;
use std::error::Error;
use std::fmt;

/// Prefix of every share code.
pub const SHARE_PREFIX: &str = "MEQ:";

/// Version written by this implementation.
pub const SHARE_VERSION: &str = "2.0";

/// Versions accepted by the decoder.
pub const SUPPORTED_VERSIONS: &[&str] = &[SHARE_VERSION];

/// Selectable content groups, in plugin order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareGroup {
    /// gains + qValues
    Eq,
    /// effects + effectsEnabled
    Effects,
    /// dynamicEQ
    DynamicEq,
    /// channelMode + left/right gains and Q values
    ChannelMode,
    /// midSideEnabled + mid/side gains
    MidSide,
    /// linearPhaseEnabled
    LinearPhase,
    /// preset name
    Preset,
    /// dcFilter object
    DcFilter,
    /// dither object
    Dither,
    /// truePeakLimiter object
    TruePeak,
}

/// All groups in plugin order.
pub const ALL_SHARE_GROUPS: [ShareGroup; 10] = [
    ShareGroup::Eq,
    ShareGroup::Effects,
    ShareGroup::DynamicEq,
    ShareGroup::ChannelMode,
    ShareGroup::MidSide,
    ShareGroup::LinearPhase,
    ShareGroup::Preset,
    ShareGroup::DcFilter,
    ShareGroup::Dither,
    ShareGroup::TruePeak,
];

/// Share code decoding failure with the plugin's Chinese messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareCodeError {
    /// Empty or non-string code.
    Empty,
    /// Missing the MEQ: prefix.
    BadPrefix,
    /// MEQ: present but no version segment.
    MissingVersion,
    /// Version segment is not supported.
    UnsupportedVersion(String),
    /// LZString decompression failed with a message.
    Decompress(String),
    /// LZString returned null/empty (corrupt data).
    Corrupt,
    /// JSON parsing failed.
    Json(String),
}

impl fmt::Display for ShareCodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("分享码为空"),
            Self::BadPrefix => f.write_str("无效的分享码（前缀错误）"),
            Self::MissingVersion => f.write_str("无效的分享码（缺少版本号）"),
            Self::UnsupportedVersion(v) => {
                write!(f, "不支持的分享码版本：{v}（当前支持 v{SHARE_VERSION}）")
            }
            Self::Decompress(msg) => write!(f, "分享码解压失败：{msg}"),
            Self::Corrupt => f.write_str("分享码解压失败（数据损坏）"),
            Self::Json(msg) => write!(f, "分享码 JSON 解析失败：{msg}"),
        }
    }
}

impl Error for ShareCodeError {}

/// Serializes an optional payload object as JSON null when absent.
struct Nullable<'a, T>(Option<&'a T>);

impl<T: Serialize> Serialize for Nullable<'_, T> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self.0 {
            Some(value) => value.serialize(serializer),
            None => serializer.serialize_none(),
        }
    }
}

#[derive(Serialize)]
struct Payload<'a> {
    v: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    gains: Option<[f32; EQ_BAND_COUNT]>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "qValues")]
    q_values: Option<[f32; EQ_BAND_COUNT]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    effects: Option<Nullable<'a, EffectsSettings>>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "effectsEnabled")]
    effects_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "dynamicEQ")]
    dynamic_eq: Option<Nullable<'a, DynamicEqSettings>>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "channelMode")]
    channel_mode: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "leftGains")]
    left_gains: Option<[f32; EQ_BAND_COUNT]>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "rightGains")]
    right_gains: Option<[f32; EQ_BAND_COUNT]>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "leftQValues")]
    left_q_values: Option<[f32; EQ_BAND_COUNT]>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "rightQValues")]
    right_q_values: Option<[f32; EQ_BAND_COUNT]>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "midSideEnabled")]
    mid_side_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "midGains")]
    mid_gains: Option<[f32; EQ_BAND_COUNT]>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "sideGains")]
    side_gains: Option<[f32; EQ_BAND_COUNT]>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "linearPhaseEnabled")]
    linear_phase_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preset: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "dcFilter")]
    dc_filter: Option<Nullable<'a, DcFilterSettings>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dither: Option<Nullable<'a, DitherSettings>>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "truePeakLimiter")]
    true_peak: Option<Nullable<'a, TruePeakSettings>>,
}

fn wanted(include: &[ShareGroup], group: ShareGroup) -> bool {
    include.contains(&group)
}

fn mode_str(mode: ChannelMode) -> &'static str {
    mode.as_str()
}

fn parse_mode(s: &str) -> Option<ChannelMode> {
    match s {
        "stereo" => Some(ChannelMode::Stereo),
        "left" => Some(ChannelMode::Left),
        "right" => Some(ChannelMode::Right),
        "independent" => Some(ChannelMode::Independent),
        _ => None,
    }
}

/// Encode settings into a MEQ:2.0 share code containing the chosen groups.
pub fn encode(eq: &EqSettings, include: &[ShareGroup]) -> String {
    let payload = Payload {
        v: SHARE_VERSION,
        gains: wanted(include, ShareGroup::Eq).then_some(eq.gains),
        q_values: wanted(include, ShareGroup::Eq).then_some(eq.q_values),
        effects: wanted(include, ShareGroup::Effects).then_some(Nullable(eq.effects.as_ref())),
        effects_enabled: wanted(include, ShareGroup::Effects).then_some(eq.effects_enabled),
        dynamic_eq: wanted(include, ShareGroup::DynamicEq)
            .then_some(Nullable(eq.dynamic_eq.as_ref())),
        channel_mode: wanted(include, ShareGroup::ChannelMode).then(|| mode_str(eq.channel_mode)),
        left_gains: wanted(include, ShareGroup::ChannelMode).then_some(eq.left_gains),
        right_gains: wanted(include, ShareGroup::ChannelMode).then_some(eq.right_gains),
        left_q_values: wanted(include, ShareGroup::ChannelMode).then_some(eq.left_q_values),
        right_q_values: wanted(include, ShareGroup::ChannelMode).then_some(eq.right_q_values),
        mid_side_enabled: wanted(include, ShareGroup::MidSide).then_some(eq.mid_side_enabled),
        mid_gains: wanted(include, ShareGroup::MidSide).then_some(eq.mid_gains),
        side_gains: wanted(include, ShareGroup::MidSide).then_some(eq.side_gains),
        linear_phase_enabled: wanted(include, ShareGroup::LinearPhase)
            .then_some(eq.linear_phase_enabled),
        preset: wanted(include, ShareGroup::Preset).then(|| {
            if eq.preset.is_empty() {
                "flat".to_string()
            } else {
                eq.preset.clone()
            }
        }),
        dc_filter: wanted(include, ShareGroup::DcFilter).then_some(Nullable(eq.dc_filter.as_ref())),
        dither: wanted(include, ShareGroup::Dither).then_some(Nullable(eq.dither.as_ref())),
        true_peak: wanted(include, ShareGroup::TruePeak)
            .then_some(Nullable(eq.true_peak_limiter.as_ref())),
    };
    let json = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
    format!(
        "{SHARE_PREFIX}{SHARE_VERSION}:{}",
        compress_to_base64(&json)
    )
}

fn number(value: Option<&Value>) -> Option<f32> {
    let n = value?.as_f64()?;
    if n.is_finite() { Some(n as f32) } else { None }
}

fn boolean(value: Option<&Value>, target: &mut bool) {
    if let Some(b) = value.and_then(Value::as_bool) {
        *target = b;
    }
}

fn sanitize_array(value: Option<&Value>, min: f32, max: f32) -> Option<[f32; EQ_BAND_COUNT]> {
    let arr = value?.as_array()?;
    if arr.len() != EQ_BAND_COUNT {
        return None;
    }
    let mut out = [0.0_f32; EQ_BAND_COUNT];
    for (slot, item) in out.iter_mut().zip(arr.iter()) {
        let n = item.as_f64()?;
        if !n.is_finite() {
            return None;
        }
        *slot = (n as f32).clamp(min, max);
    }
    Some(out)
}

fn apply_effects(eq: &mut EqSettings, value: Option<&Value>) {
    let Some(obj) = value.and_then(Value::as_object) else {
        return;
    };
    let mut effects = EffectsSettings::default();
    for (key, item) in obj {
        let Some(n) = item.as_f64() else { continue };
        if !n.is_finite() {
            continue;
        }
        effects.set(key, n as f32);
    }
    eq.effects = Some(effects);
}

fn apply_dynamic_eq(eq: &mut EqSettings, value: Option<&Value>) {
    let Some(obj) = value.and_then(Value::as_object) else {
        return;
    };
    let mut d = DynamicEqSettings::default();
    boolean(obj.get("enabled"), &mut d.enabled);
    if let Some(v) = number(obj.get("threshold")) {
        d.threshold = v.clamp(-60.0, 0.0);
    }
    if let Some(v) = number(obj.get("ratio")) {
        d.ratio = v.clamp(1.0, 20.0);
    }
    if let Some(v) = number(obj.get("attack")) {
        d.attack = v.clamp(0.0, 1.0);
    }
    if let Some(v) = number(obj.get("release")) {
        d.release = v.clamp(0.0, 2.0);
    }
    eq.dynamic_eq = Some(d);
}

fn apply_dc_filter(eq: &mut EqSettings, value: Option<&Value>) {
    let Some(obj) = value.and_then(Value::as_object) else {
        return;
    };
    let mut d = DcFilterSettings::default();
    boolean(obj.get("enabled"), &mut d.enabled);
    if let Some(v) = number(obj.get("cutoffFreq")) {
        d.cutoff_freq = v;
    }
    if let Some(v) = number(obj.get("Q")).or_else(|| number(obj.get("q"))) {
        d.q = v;
    }
    eq.dc_filter = Some(d);
}

fn apply_dither(eq: &mut EqSettings, value: Option<&Value>) {
    let Some(obj) = value.and_then(Value::as_object) else {
        return;
    };
    let mut d = DitherSettings::default();
    boolean(obj.get("enabled"), &mut d.enabled);
    if let Some(v) = number(obj.get("targetBits")) {
        d.target_bits = (v.round() as i32).clamp(8, 24) as u8;
    }
    boolean(obj.get("noiseShaping"), &mut d.noise_shaping);
    eq.dither = Some(d);
}

fn apply_true_peak(eq: &mut EqSettings, value: Option<&Value>) {
    let Some(obj) = value.and_then(Value::as_object) else {
        return;
    };
    let mut d = TruePeakSettings::default();
    boolean(obj.get("enabled"), &mut d.enabled);
    if let Some(v) = number(obj.get("threshold")) {
        d.threshold = v.clamp(-12.0, 0.0);
    }
    if let Some(v) = number(obj.get("ceiling")) {
        d.ceiling = v.clamp(-12.0, 0.0);
    }
    if d.threshold > d.ceiling {
        d.threshold = d.ceiling;
    }
    if let Some(v) = number(obj.get("release")) {
        d.release = v.clamp(0.0, 2.0);
    }
    if let Some(v) = number(obj.get("oversample")) {
        d.oversample = (v.round() as i32).clamp(1, 8) as u32;
    }
    eq.true_peak_limiter = Some(d);
}

/// Decode a share code into settings. Groups absent from the code keep their
/// EqSettings::default() values.
pub fn decode(code: &str) -> Result<EqSettings, ShareCodeError> {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return Err(ShareCodeError::Empty);
    }
    let Some(rest) = trimmed.strip_prefix(SHARE_PREFIX) else {
        return Err(ShareCodeError::BadPrefix);
    };
    let Some((version, body)) = rest.split_once(':') else {
        return Err(ShareCodeError::MissingVersion);
    };
    if !SUPPORTED_VERSIONS.contains(&version) {
        return Err(ShareCodeError::UnsupportedVersion(version.to_string()));
    }
    // "Q===" decompresses to an empty string; spec §12.3 treats that as
    // corrupt data, not as JSON EOF.
    let json = decompress_from_base64(body)
        .filter(|json| !json.is_empty())
        .ok_or(ShareCodeError::Corrupt)?;
    let value: Value =
        serde_json::from_str(&json).map_err(|e| ShareCodeError::Json(e.to_string()))?;

    let mut eq = EqSettings::default();
    if let Some(gains) = sanitize_array(value.get("gains"), GAIN_MIN, GAIN_MAX) {
        eq.gains = gains;
    }
    if let Some(qs) = sanitize_array(value.get("qValues"), Q_MIN, Q_MAX) {
        eq.q_values = qs;
    }
    apply_effects(&mut eq, value.get("effects"));
    boolean(value.get("effectsEnabled"), &mut eq.effects_enabled);
    apply_dynamic_eq(&mut eq, value.get("dynamicEQ"));
    if let Some(mode) = value
        .get("channelMode")
        .and_then(Value::as_str)
        .and_then(parse_mode)
    {
        eq.channel_mode = mode;
    }
    if let Some(gains) = sanitize_array(value.get("leftGains"), GAIN_MIN, GAIN_MAX) {
        eq.left_gains = gains;
    }
    if let Some(gains) = sanitize_array(value.get("rightGains"), GAIN_MIN, GAIN_MAX) {
        eq.right_gains = gains;
    }
    if let Some(qs) = sanitize_array(value.get("leftQValues"), Q_MIN, Q_MAX) {
        eq.left_q_values = qs;
    }
    if let Some(qs) = sanitize_array(value.get("rightQValues"), Q_MIN, Q_MAX) {
        eq.right_q_values = qs;
    }
    boolean(value.get("midSideEnabled"), &mut eq.mid_side_enabled);
    if let Some(gains) = sanitize_array(value.get("midGains"), GAIN_MIN, GAIN_MAX) {
        eq.mid_gains = gains;
    }
    if let Some(gains) = sanitize_array(value.get("sideGains"), GAIN_MIN, GAIN_MAX) {
        eq.side_gains = gains;
    }
    boolean(
        value.get("linearPhaseEnabled"),
        &mut eq.linear_phase_enabled,
    );
    if let Some(preset) = value.get("preset").and_then(Value::as_str) {
        eq.preset = preset.to_string();
    }
    apply_dc_filter(&mut eq, value.get("dcFilter"));
    apply_dither(&mut eq, value.get("dither"));
    apply_true_peak(&mut eq, value.get("truePeakLimiter"));
    Ok(eq)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]
    use super::*;

    fn ramp(offset: f32) -> [f32; EQ_BAND_COUNT] {
        let mut out = [0.0; EQ_BAND_COUNT];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = (-6.0 + (i as f32 % 13.0) * 1.0 + offset).clamp(GAIN_MIN, GAIN_MAX);
        }
        out
    }

    fn full_settings() -> EqSettings {
        let mut eq = EqSettings::default();
        eq.gains = ramp(0.0);
        eq.q_values = [1.4; EQ_BAND_COUNT];
        eq.left_gains = ramp(0.5);
        eq.right_gains = ramp(1.0);
        eq.left_q_values = [0.8; EQ_BAND_COUNT];
        eq.right_q_values = [2.5; EQ_BAND_COUNT];
        eq.mid_gains = ramp(-0.5);
        eq.side_gains = ramp(0.25);
        eq.mid_side_enabled = true;
        eq.linear_phase_enabled = true;
        eq.channel_mode = ChannelMode::Independent;
        eq.preset = "自定义".to_string();
        eq.effects = Some(EffectsSettings {
            bass_boost: 40.0,
            reverb: 25.0,
            output_gain: 60.0,
            stereo_balance: 45.0,
            ..EffectsSettings::default()
        });
        eq.effects_enabled = false;
        eq.dynamic_eq = Some(DynamicEqSettings {
            enabled: true,
            threshold: -22.0,
            ratio: 8.0,
            attack: 0.5,
            release: 1.0,
        });
        eq.dc_filter = Some(DcFilterSettings {
            enabled: false,
            cutoff_freq: 35.0,
            q: 0.9,
        });
        eq.dither = Some(DitherSettings {
            enabled: true,
            target_bits: 20,
            noise_shaping: false,
        });
        eq.true_peak_limiter = Some(TruePeakSettings {
            enabled: false,
            threshold: -2.0,
            ceiling: -1.0,
            release: 0.2,
            oversample: 4,
        });
        eq
    }

    fn payload_json(code: &str) -> String {
        let body = code.strip_prefix("MEQ:2.0:").expect("prefix");
        decompress_from_base64(body).expect("lzstring")
    }

    #[test]
    fn absent_optional_groups_encode_json_null() {
        let mut eq = EqSettings::default();
        eq.effects = None;
        eq.dynamic_eq = None;
        eq.dc_filter = None;
        eq.dither = None;
        eq.true_peak_limiter = None;
        eq.preset.clear();
        let groups = [
            ShareGroup::Effects,
            ShareGroup::DynamicEq,
            ShareGroup::DcFilter,
            ShareGroup::Dither,
            ShareGroup::TruePeak,
            ShareGroup::Preset,
        ];
        let code = encode(&eq, &groups);
        let json = payload_json(&code);
        assert!(json.contains("\"effects\":null"), "{json}");
        assert!(json.contains("\"dynamicEQ\":null"), "{json}");
        assert!(json.contains("\"dcFilter\":null"), "{json}");
        assert!(json.contains("\"dither\":null"), "{json}");
        assert!(json.contains("\"truePeakLimiter\":null"), "{json}");
        assert!(json.contains("\"preset\":\"flat\""), "{json}");
        assert!(!json.contains("\"gains\""), "{json}");
        let back = decode(&code).expect("decode");
        assert!(back.effects.is_none());
        assert!(back.dynamic_eq.is_none());
        assert!(back.dc_filter.is_none());
        assert!(back.dither.is_none());
        assert!(back.true_peak_limiter.is_none());
        assert_eq!(back.preset, "flat");
    }

    #[test]
    fn round_trip_all_groups() {
        let eq = full_settings();
        let code = encode(&eq, &ALL_SHARE_GROUPS);
        assert!(code.starts_with("MEQ:2.0:"));
        let back = decode(&code).expect("decode");
        assert_eq!(back.gains, eq.gains);
        assert_eq!(back.q_values, eq.q_values);
        assert_eq!(back.effects, eq.effects);
        assert_eq!(back.effects_enabled, eq.effects_enabled);
        assert_eq!(back.dynamic_eq, eq.dynamic_eq);
        assert_eq!(back.channel_mode, eq.channel_mode);
        assert_eq!(back.left_gains, eq.left_gains);
        assert_eq!(back.right_gains, eq.right_gains);
        assert_eq!(back.left_q_values, eq.left_q_values);
        assert_eq!(back.right_q_values, eq.right_q_values);
        assert_eq!(back.mid_side_enabled, eq.mid_side_enabled);
        assert_eq!(back.mid_gains, eq.mid_gains);
        assert_eq!(back.side_gains, eq.side_gains);
        assert_eq!(back.linear_phase_enabled, eq.linear_phase_enabled);
        assert_eq!(back.preset, eq.preset);
        assert_eq!(back.dc_filter, eq.dc_filter);
        assert_eq!(back.dither, eq.dither);
        assert_eq!(back.true_peak_limiter, eq.true_peak_limiter);
    }

    #[test]
    fn each_group_round_trips_alone() {
        let eq = full_settings();
        for group in ALL_SHARE_GROUPS {
            let code = encode(&eq, &[group]);
            let back = decode(&code).unwrap_or_else(|e| panic!("{group:?}: {e}"));
            match group {
                ShareGroup::Eq => {
                    assert_eq!(back.gains, eq.gains);
                    assert_eq!(back.q_values, eq.q_values);
                }
                ShareGroup::Effects => {
                    assert_eq!(back.effects, eq.effects);
                    assert_eq!(back.effects_enabled, eq.effects_enabled);
                }
                ShareGroup::DynamicEq => assert_eq!(back.dynamic_eq, eq.dynamic_eq),
                ShareGroup::ChannelMode => {
                    assert_eq!(back.channel_mode, eq.channel_mode);
                    assert_eq!(back.left_gains, eq.left_gains);
                    assert_eq!(back.right_q_values, eq.right_q_values);
                }
                ShareGroup::MidSide => {
                    assert!(back.mid_side_enabled);
                    assert_eq!(back.mid_gains, eq.mid_gains);
                    assert_eq!(back.side_gains, eq.side_gains);
                }
                ShareGroup::LinearPhase => assert!(back.linear_phase_enabled),
                ShareGroup::Preset => assert_eq!(back.preset, eq.preset),
                ShareGroup::DcFilter => assert_eq!(back.dc_filter, eq.dc_filter),
                ShareGroup::Dither => assert_eq!(back.dither, eq.dither),
                ShareGroup::TruePeak => assert_eq!(back.true_peak_limiter, eq.true_peak_limiter),
            }
        }
    }

    #[test]
    fn empty_code_reports_the_plugin_message() {
        assert_eq!(decode("   ").unwrap_err(), ShareCodeError::Empty);
        assert_eq!(decode("").unwrap_err().to_string(), "分享码为空");
    }

    #[test]
    fn bad_prefix_reports_the_plugin_message() {
        let err = decode("XXX:2.0:abc").unwrap_err();
        assert_eq!(err, ShareCodeError::BadPrefix);
        assert_eq!(err.to_string(), "无效的分享码（前缀错误）");
    }

    #[test]
    fn missing_version_reports_the_plugin_message() {
        let err = decode("MEQ:abcdef").unwrap_err();
        assert_eq!(err, ShareCodeError::MissingVersion);
        assert_eq!(err.to_string(), "无效的分享码（缺少版本号）");
    }

    #[test]
    fn unsupported_version_reports_the_plugin_message() {
        let err = decode("MEQ:1.0:abc").unwrap_err();
        assert_eq!(err, ShareCodeError::UnsupportedVersion("1.0".into()));
        assert_eq!(err.to_string(), "不支持的分享码版本：1.0（当前支持 v2.0）");
    }

    #[test]
    fn corrupt_payload_reports_the_plugin_message() {
        let err = decode("MEQ:2.0:").unwrap_err();
        assert_eq!(err, ShareCodeError::Corrupt);
        assert_eq!(err.to_string(), "分享码解压失败（数据损坏）");
        // The LZString empty-input encoding decodes to "", which is corrupt
        // payload data rather than a JSON parse error.
        let err = decode("MEQ:2.0:Q===").unwrap_err();
        assert_eq!(err, ShareCodeError::Corrupt);
        assert_eq!(err.to_string(), "分享码解压失败（数据损坏）");
    }

    #[test]
    fn invalid_json_reports_the_plugin_message() {
        let code = format!("MEQ:2.0:{}", compress_to_base64("not json at all"));
        let err = decode(&code).unwrap_err();
        assert!(matches!(err, ShareCodeError::Json(_)));
        assert!(err.to_string().starts_with("分享码 JSON 解析失败："));
    }

    #[test]
    fn arrays_must_be_exactly_31_finite_numbers() {
        let mut payload = serde_json::json!({
            "v": "2.0",
            "gains": [1.0, 2.0, 3.0],
        });
        let mut code = format!("MEQ:2.0:{}", compress_to_base64(&payload.to_string()));
        let back = decode(&code).expect("short array ignored");
        assert_eq!(back.gains, EqSettings::default().gains);

        let mut good = vec![0.0_f32; EQ_BAND_COUNT];
        good[0] = 99.0;
        payload = serde_json::json!({"v": "2.0", "gains": good});
        code = format!("MEQ:2.0:{}", compress_to_base64(&payload.to_string()));
        let back = decode(&code).expect("clamped");
        assert_eq!(back.gains[0], GAIN_MAX);
        assert_eq!(back.gains[1], 0.0);
    }

    #[test]
    fn effects_sanitiser_ignores_unknown_keys_and_clamps() {
        let payload = serde_json::json!({
            "v": "2.0",
            "effects": {"bassBoost": 150.0, "nonsense": 5.0, "reverb": "loud"},
            "effectsEnabled": false,
        });
        let code = format!("MEQ:2.0:{}", compress_to_base64(&payload.to_string()));
        let back = decode(&code).expect("decode");
        let effects = back.effects.expect("effects");
        assert_eq!(effects.bass_boost, 100.0);
        assert_eq!(effects.reverb, 0.0);
        assert_eq!(effects.output_gain, 50.0);
        assert!(!back.effects_enabled);
    }

    #[test]
    fn dynamic_eq_and_dither_clamp_to_their_ranges() {
        let payload = serde_json::json!({
            "v": "2.0",
            "dynamicEQ": {"enabled": true, "threshold": -90.0, "ratio": 40.0, "attack": 3.0, "release": 9.0},
            "dither": {"enabled": true, "targetBits": 40, "noiseShaping": true},
            "truePeakLimiter": {"enabled": true, "threshold": 3.0, "ceiling": -20.0, "release": 0.5},
        });
        let code = format!("MEQ:2.0:{}", compress_to_base64(&payload.to_string()));
        let back = decode(&code).expect("decode");
        let d = back.dynamic_eq.expect("dynamic eq");
        assert_eq!(d.threshold, -60.0);
        assert_eq!(d.ratio, 20.0);
        assert_eq!(d.attack, 1.0);
        assert_eq!(d.release, 2.0);
        assert_eq!(back.dither.expect("dither").target_bits, 24);
        let tp = back.true_peak_limiter.expect("true peak");
        assert_eq!(tp.threshold, -12.0);
        assert_eq!(tp.ceiling, -12.0);
        assert!(tp.threshold >= tp.ceiling);
    }
}
