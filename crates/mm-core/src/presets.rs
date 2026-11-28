//! Built-in 31-band EQ presets and effect metadata, transcribed verbatim from the
//! MoeKoe 31-band equalizer plugin (`shared/constants.js`, v2.1.1).
//!
//! This file is generated; regenerate with `scripts/gen-presets.mjs` rather than
//! editing by hand. Values are intentionally NOT normalised: the plugin happily
//! stores gains outside the -6..+6 UI range in its built-in presets and the DSP
//! layer must reproduce them exactly.
#![allow(clippy::approx_constant)]

use crate::eq::EQ_BAND_COUNT;

/// One named factory preset.
#[derive(Debug, Clone, Copy)]
pub struct PresetDef {
    /// Stable identifier used by settings, share codes and the plugin.
    pub key: &'static str,
    /// Display name (Chinese, as shipped).
    pub name: &'static str,
    /// Per-band gain in dB, index-aligned with [`crate::eq::EQ_FREQUENCIES`].
    pub gains: [f32; EQ_BAND_COUNT],
    /// Sparse effect overrides merged over [`crate::eq::EffectsSettings::default`].
    pub effects: &'static [(&'static str, f32)],
}

impl PresetDef {
    /// Effect override value for `key`, if this preset touches it.
    pub fn effect(&self, key: &str) -> Option<f32> {
        self.effects
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| *v)
    }

    /// True when applying this preset should switch the effects bus on.
    pub fn enables_effects(&self) -> bool {
        !self.effects.is_empty()
    }
}

/// Metadata for one of the 23 effect sliders.
#[derive(Debug, Clone, Copy)]
pub struct EffectDef {
    /// JSON key in `EqSettings::effects`.
    pub key: &'static str,
    /// Display name.
    pub name: &'static str,
    /// UI maximum (always 100 in 2.1.1).
    pub max: f32,
    /// Value used when the effect section is absent.
    pub default_value: f32,
    /// Category key, see [`EFFECT_CATEGORIES`].
    pub category: &'static str,
    /// One-line Chinese description.
    pub desc: &'static str,
}

/// UI grouping of the effect sliders (order preserved from the plugin).
#[derive(Debug, Clone, Copy)]
pub struct EffectCategory {
    /// Category key.
    pub key: &'static str,
    /// Display name.
    pub name: &'static str,
    /// Effect keys in display order.
    pub effects: &'static [&'static str],
}

/// The 35 factory presets, in the plugin's display order.
pub const BUILTIN_PRESETS: &[PresetDef] = &[
    PresetDef {
        key: "flat",
        name: "平坦",
        gains: [
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ],
        effects: &[],
    },
    PresetDef {
        key: "rock",
        name: "摇滚",
        gains: [
            3.0, 3.0, 2.0, 2.0, 1.0, 0.0, -1.0, -1.0, 0.0, 1.0, 2.0, 3.0, 4.0, 4.0, 3.0, 2.0, 1.0,
            0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 4.0, 3.0, 2.0, 1.0, 0.0, -1.0, -1.0, 0.0,
        ],
        effects: &[],
    },
    PresetDef {
        key: "classical",
        name: "古典",
        gains: [
            4.0, 3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 4.0, 4.0,
        ],
        effects: &[],
    },
    PresetDef {
        key: "pop",
        name: "流行",
        gains: [
            -1.0, 0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 4.0, 3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 3.0, 2.0, 1.0, 0.0, 0.0, -1.0, -1.0, -1.0,
        ],
        effects: &[],
    },
    PresetDef {
        key: "jazz",
        name: "爵士",
        gains: [
            2.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 3.0, 2.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 3.0, 2.0, 1.0, 0.0, 0.0, 0.0,
        ],
        effects: &[],
    },
    PresetDef {
        key: "bass",
        name: "低音增强",
        gains: [
            4.0, 4.0, 3.0, 3.0, 2.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ],
        effects: &[],
    },
    PresetDef {
        key: "treble",
        name: "高音增强",
        gains: [
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 4.0, 4.0, 4.0,
        ],
        effects: &[],
    },
    PresetDef {
        key: "vocal",
        name: "人声",
        gains: [
            -2.0, -1.0, 0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 4.0, 3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, -2.0, -2.0, -2.0,
        ],
        effects: &[],
    },
    PresetDef {
        key: "fengxue",
        name: "仿：风雪调音",
        gains: [
            3.0, 3.0, 3.0, 3.0, 3.0, 3.0, 2.0, 2.0, 2.0, 2.0, 1.0, 1.0, 1.0, 2.0, 2.0, 2.0, 2.0,
            1.0, 0.0, -1.0, 1.0, 0.0, 0.0, 1.0, -2.0, 0.0, -1.0, -1.0, 1.0, 2.0, 1.0,
        ],
        effects: &[
            ("clarity", 4.0),
            ("ambiance", 2.0),
            ("surround", 2.0),
            ("dynamicEnhance", 8.0),
            ("dynamicBass", 3.0),
        ],
    },
    PresetDef {
        key: "ultimate",
        name: "极致听感",
        gains: [
            2.0, 2.0, 2.0, 2.0, 3.0, 3.0, 3.0, 2.0, 2.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, -1.0, -1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 2.0, 2.0, 2.0, 2.0,
        ],
        effects: &[
            ("clarity", 5.0),
            ("ambiance", 3.0),
            ("surround", 3.0),
            ("dynamicEnhance", 10.0),
            ("dynamicBass", 5.0),
            ("warmth", 3.0),
            ("presence", 2.0),
        ],
    },
    PresetDef {
        key: "harmankardon",
        name: "醇美空间",
        gains: [
            2.0, 2.0, 3.0, 3.0, 3.0, 3.0, 2.0, 2.0, 1.0, 1.0, 0.0, 0.0, -1.0, -1.0, -1.0, 0.0, 0.0,
            1.0, 1.0, 2.0, 2.0, 2.0, 3.0, 3.0, 2.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
        ],
        effects: &[
            ("clarity", 4.0),
            ("ambiance", 4.0),
            ("surround", 5.0),
            ("dynamicEnhance", 6.0),
            ("dynamicBass", 4.0),
        ],
    },
    PresetDef {
        key: "harmanTarget",
        name: "哈基米曲线",
        gains: [
            4.0, 4.0, 3.0, 3.0, 2.0, 2.0, 1.0, 1.0, 0.0, 0.0, -1.0, -1.0, -1.0, -1.0, -1.0, -1.0,
            -1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 2.0, 2.0, 3.0, 4.0, 4.0, 5.0, 5.0,
        ],
        effects: &[
            ("harmonicExciter", 15.0),
            ("tubeSaturation", 10.0),
            ("crossfeed", 20.0),
            ("loudnessMaximizer", 10.0),
            ("clarity", 3.0),
            ("warmth", 2.0),
        ],
    },
    PresetDef {
        key: "studioReference",
        name: "母带处理",
        gains: [
            2.0, 2.0, 1.0, 1.0, 0.0, 0.0, -1.0, -1.0, -1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            1.0, 1.0, 2.0, 2.0, 2.0, 1.0, 1.0, 0.0, 0.0, 0.0, 1.0, 2.0, 2.0, 2.0,
        ],
        effects: &[
            ("multibandComp", 20.0),
            ("harmonicExciter", 12.0),
            ("stereoWidener", 10.0),
            ("loudnessMaximizer", 15.0),
            ("deEsser", 8.0),
            ("clarity", 4.0),
            ("presence", 3.0),
        ],
    },
    PresetDef {
        key: "vinylWarmth",
        name: "黑胶温暖",
        gains: [
            3.0, 3.0, 3.0, 2.0, 2.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, -2.0, -2.0, -3.0, -3.0, -4.0, -4.0,
        ],
        effects: &[
            ("tubeSaturation", 25.0),
            ("tapeEmulation", 20.0),
            ("harmonicExciter", 10.0),
            ("subHarmonic", 15.0),
            ("warmth", 5.0),
            ("dynamicBass", 3.0),
        ],
    },
    PresetDef {
        key: "hiResDetail",
        name: "Hi-Res解析",
        gains: [
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            1.0, 1.0, 2.0, 2.0, 2.0, 2.0, 3.0, 3.0, 2.0, 2.0, 3.0, 3.0, 3.0, 3.0,
        ],
        effects: &[
            ("harmonicExciter", 20.0),
            ("stereoWidener", 15.0),
            ("deEsser", 10.0),
            ("clarity", 5.0),
            ("presence", 3.0),
            ("loudnessMaximizer", 8.0),
        ],
    },
    PresetDef {
        key: "liveConcert",
        name: "演唱会近场",
        gains: [
            2.5, 2.5, 2.0, 2.0, 1.5, 1.0, 0.5, 0.0, -0.5, -0.5, -1.0, -0.5, 0.0, 0.0, 0.5, 1.0,
            1.5, 2.0, 2.5, 3.0, 3.5, 4.0, 3.5, 3.0, 2.5, 2.0, 2.0, 1.5, 1.5, 1.0, 1.0,
        ],
        effects: &[
            ("ambiance", 35.0),
            ("surround", 30.0),
            ("reverb", 15.0),
            ("dynamicEnhance", 25.0),
            ("vocalEnhance", 30.0),
            ("presence", 25.0),
            ("clarity", 20.0),
            ("crossfeed", 25.0),
            ("dynamicBass", 20.0),
            ("warmth", 15.0),
            ("stereoWidener", 15.0),
            ("loudnessCompensation", 10.0),
        ],
    },
    PresetDef {
        key: "immersivePanorama",
        name: "沉浸全景",
        gains: [
            3.0, 3.0, 2.5, 2.0, 2.0, 1.5, 1.0, 0.5, 0.0, -0.5, -1.0, -1.0, -0.5, 0.0, 0.0, 0.5,
            1.0, 1.5, 1.5, 1.0, 0.5, 0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 3.0, 2.5, 2.5, 2.0,
        ],
        effects: &[
            ("bassBoost", 20.0),
            ("dynamicBass", 25.0),
            ("warmth", 20.0),
            ("vocalEnhance", 25.0),
            ("presence", 20.0),
            ("clarity", 25.0),
            ("trebleBoost", 15.0),
            ("dynamicEnhance", 20.0),
            ("ambiance", 25.0),
            ("surround", 30.0),
            ("reverb", 10.0),
            ("harmonicExciter", 20.0),
            ("crossfeed", 20.0),
            ("subHarmonic", 15.0),
            ("tubeSaturation", 15.0),
            ("multibandComp", 15.0),
            ("deEsser", 10.0),
            ("stereoWidener", 20.0),
            ("tapeEmulation", 8.0),
            ("loudnessMaximizer", 15.0),
            ("loudnessCompensation", 10.0),
            ("outputGain", 52.0),
        ],
    },
    PresetDef {
        key: "masterMonitor",
        name: "大师监听",
        gains: [
            3.0, 3.0, 2.5, 2.0, 1.5, 1.0, 0.5, 0.0, -0.5, -0.5, -0.5, -0.5, -0.5, -0.5, -0.5, 0.0,
            0.0, 0.5, 0.5, 0.5, 1.0, 1.5, 2.0, 2.5, 2.0, 2.5, 3.0, 3.5, 4.0, 4.5, 4.5,
        ],
        effects: &[
            ("multibandComp", 25.0),
            ("harmonicExciter", 15.0),
            ("stereoWidener", 12.0),
            ("deEsser", 12.0),
            ("loudnessMaximizer", 20.0),
            ("clarity", 15.0),
            ("presence", 10.0),
            ("crossfeed", 15.0),
            ("dynamicEnhance", 12.0),
            ("loudnessCompensation", 8.0),
            ("outputGain", 51.0),
        ],
    },
    PresetDef {
        key: "edm",
        name: "电子舞曲",
        gains: [
            5.0, 5.0, 4.0, 4.0, 3.0, 2.0, 0.0, -1.0, -2.0, -2.0, -1.0, 0.0, -1.0, -2.0, -2.0, -1.0,
            0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 5.0, 4.0, 3.0, 4.0, 5.0, 5.0, 4.0,
        ],
        effects: &[
            ("dynamicBass", 35.0),
            ("dynamicEnhance", 25.0),
            ("surround", 20.0),
            ("harmonicExciter", 18.0),
            ("subHarmonic", 30.0),
            ("stereoWidener", 20.0),
            ("loudnessMaximizer", 15.0),
            ("bassBoost", 20.0),
            ("clarity", 10.0),
            ("outputGain", 54.0),
        ],
    },
    PresetDef {
        key: "hiphop",
        name: "嘻哈说唱",
        gains: [
            5.0, 5.0, 5.0, 4.0, 3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0,
            3.0, 3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, -1.0, -1.0,
        ],
        effects: &[
            ("bassBoost", 40.0),
            ("dynamicBass", 35.0),
            ("vocalEnhance", 20.0),
            ("dynamicEnhance", 20.0),
            ("warmth", 15.0),
            ("subHarmonic", 25.0),
            ("multibandComp", 15.0),
            ("loudnessMaximizer", 12.0),
            ("outputGain", 55.0),
        ],
    },
    PresetDef {
        key: "acousticFolk",
        name: "民谣原声",
        gains: [
            -1.0, -1.0, 0.0, 0.0, 1.0, 1.0, 2.0, 2.0, 3.0, 3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            2.0, 2.0, 2.0, 1.0, 0.0, 0.0, 0.0, -1.0, -1.0, -1.0, -2.0, -2.0, -2.0, -2.0,
        ],
        effects: &[
            ("warmth", 22.0),
            ("vocalEnhance", 18.0),
            ("crossfeed", 12.0),
            ("deEsser", 10.0),
            ("outputGain", 50.0),
        ],
    },
    PresetDef {
        key: "podcast",
        name: "播客有声书",
        gains: [
            -5.0, -5.0, -4.0, -4.0, -3.0, -2.0, -1.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 3.0, 2.0, 1.0,
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, -1.0, -2.0, -2.0, -2.0, -2.0, -2.0, -2.0, -2.0,
        ],
        effects: &[
            ("vocalEnhance", 30.0),
            ("deEsser", 25.0),
            ("outputGain", 51.0),
        ],
    },
    PresetDef {
        key: "cinema",
        name: "影院模式",
        gains: [
            4.0, 5.0, 5.0, 4.0, 3.0, 2.0, 1.0, 0.0, -1.0, -1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0,
            3.0, 2.0, 1.0, 0.0, 0.0, 1.0, 2.0, 2.0, 1.0, 0.0, 0.0, 1.0, 2.0, 2.0,
        ],
        effects: &[
            ("surround", 40.0),
            ("ambiance", 35.0),
            ("dynamicBass", 30.0),
            ("vocalEnhance", 18.0),
            ("subHarmonic", 25.0),
            ("crossfeed", 20.0),
            ("reverb", 10.0),
            ("loudnessCompensation", 20.0),
            ("stereoWidener", 18.0),
            ("bassBoost", 15.0),
            ("outputGain", 53.0),
        ],
    },
    PresetDef {
        key: "lofiChill",
        name: "Lo-Fi休闲",
        gains: [
            2.0, 2.0, 3.0, 3.0, 3.0, 2.0, 2.0, 3.0, 3.0, 3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0,
            -1.0, -1.0, -2.0, -2.0, -3.0, -3.0, -3.0, -4.0, -4.0, -4.0, -5.0, -5.0, -5.0, -5.0,
        ],
        effects: &[
            ("tapeEmulation", 40.0),
            ("tubeSaturation", 25.0),
            ("warmth", 20.0),
            ("ambiance", 15.0),
            ("reverb", 12.0),
            ("crossfeed", 20.0),
            ("stereoWidener", 12.0),
            ("loudnessCompensation", 10.0),
            ("outputGain", 50.0),
        ],
    },
    PresetDef {
        key: "metal",
        name: "金属硬核",
        gains: [
            3.0, 3.0, 2.0, 1.0, 0.0, -1.0, -2.0, -3.0, -3.0, -2.0, -1.0, 0.0, 1.0, 2.0, 3.0, 4.0,
            5.0, 5.0, 4.0, 3.0, 3.0, 4.0, 5.0, 5.0, 4.0, 3.0, 3.0, 4.0, 4.0, 3.0, 2.0,
        ],
        effects: &[
            ("clarity", 30.0),
            ("presence", 25.0),
            ("trebleBoost", 20.0),
            ("dynamicEnhance", 25.0),
            ("multibandComp", 30.0),
            ("deEsser", 12.0),
            ("harmonicExciter", 18.0),
            ("loudnessMaximizer", 18.0),
            ("outputGain", 54.0),
        ],
    },
    PresetDef {
        key: "asmrSleep",
        name: "ASMR助眠",
        gains: [
            2.0, 2.0, 2.0, 3.0, 3.0, 3.0, 2.0, 2.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0,
            -1.0, -2.0, -2.0, -3.0, -3.0, -3.0, -3.0, -4.0, -4.0, -4.0, -4.0, -4.0, -4.0, -4.0,
        ],
        effects: &[
            ("warmth", 20.0),
            ("crossfeed", 35.0),
            ("loudnessCompensation", 30.0),
            ("tapeEmulation", 18.0),
            ("ambiance", 8.0),
            ("stereoWidener", 8.0),
            ("outputGain", 46.0),
        ],
    },
    PresetDef {
        key: "workout",
        name: "运动",
        gains: [
            5.0, 5.0, 5.0, 4.0, 3.0, 2.0, 1.0, 0.0, 0.0, 1.0, 2.0, 2.0, 1.0, 0.0, 0.0, 1.0, 2.0,
            3.0, 3.0, 3.0, 4.0, 4.0, 4.0, 3.0, 3.0, 2.0, 2.0, 3.0, 4.0, 4.0, 3.0,
        ],
        effects: &[
            ("bassBoost", 35.0),
            ("dynamicBass", 30.0),
            ("dynamicEnhance", 40.0),
            ("loudnessMaximizer", 30.0),
            ("trebleBoost", 18.0),
            ("surround", 15.0),
            ("harmonicExciter", 15.0),
            ("multibandComp", 12.0),
            ("stereoWidener", 10.0),
            ("outputGain", 58.0),
        ],
    },
    PresetDef {
        key: "pianoClassical",
        name: "古典钢琴",
        gains: [
            -1.0, 0.0, 1.0, 2.0, 3.0, 3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            2.0, 3.0, 3.0, 3.0, 3.0, 2.0, 2.0, 1.0, 0.0, 0.0, -1.0, -2.0, -2.0, -2.0,
        ],
        effects: &[
            ("clarity", 20.0),
            ("presence", 15.0),
            ("deEsser", 18.0),
            ("ambiance", 12.0),
            ("reverb", 8.0),
            ("crossfeed", 12.0),
            ("loudnessCompensation", 8.0),
            ("outputGain", 50.0),
        ],
    },
    PresetDef {
        key: "deepBass",
        name: "澎湃重低音",
        gains: [
            2.0, 2.0, 3.0, 4.0, 5.0, 5.0, 4.0, 3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ],
        effects: &[
            ("dynamicBass", 30.0),
            ("bassBoost", 20.0),
            ("subHarmonic", 15.0),
            ("clarity", 8.0),
            ("multibandComp", 12.0),
            ("loudnessCompensation", 10.0),
            ("outputGain", 51.0),
        ],
    },
    PresetDef {
        key: "transparentFull",
        name: "通透饱满",
        gains: [
            2.0, 3.0, 3.0, 4.0, 4.0, 5.0, 4.0, 3.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0,
            3.0, 3.0, 4.0, 4.0, 4.0, 4.0, 4.0, 3.0, 3.0, 2.0, 1.0, 1.0, 1.0, 1.0,
        ],
        effects: &[
            ("clarity", 25.0),
            ("presence", 20.0),
            ("dynamicBass", 22.0),
            ("warmth", 12.0),
            ("surround", 18.0),
            ("stereoWidener", 15.0),
            ("dynamicEnhance", 15.0),
            ("harmonicExciter", 12.0),
            ("crossfeed", 8.0),
            ("multibandComp", 8.0),
            ("loudnessCompensation", 5.0),
            ("outputGain", 52.0),
        ],
    },
    PresetDef {
        key: "mainstreamPop",
        name: "华语流行",
        gains: [
            1.0, 2.0, 2.0, 3.0, 4.0, 4.0, 4.0, 3.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 3.0,
            4.0, 4.0, 3.0, 2.0, 1.0, 0.0, 1.0, 2.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0,
        ],
        effects: &[
            ("vocalEnhance", 28.0),
            ("presence", 18.0),
            ("clarity", 15.0),
            ("dynamicBass", 18.0),
            ("warmth", 12.0),
            ("surround", 12.0),
            ("stereoWidener", 12.0),
            ("harmonicExciter", 10.0),
            ("dynamicEnhance", 12.0),
            ("outputGain", 52.0),
        ],
    },
    PresetDef {
        key: "westernPop",
        name: "欧美流行",
        gains: [
            3.0, 4.0, 4.0, 4.0, 4.0, 3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            2.0, 2.0, 3.0, 3.0, 3.0, 4.0, 4.0, 3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0,
        ],
        effects: &[
            ("dynamicBass", 25.0),
            ("bassBoost", 15.0),
            ("clarity", 18.0),
            ("presence", 15.0),
            ("surround", 15.0),
            ("stereoWidener", 18.0),
            ("dynamicEnhance", 18.0),
            ("harmonicExciter", 15.0),
            ("vocalEnhance", 15.0),
            ("multibandComp", 8.0),
            ("outputGain", 53.0),
        ],
    },
    PresetDef {
        key: "rnbSoul",
        name: "R&B律动",
        gains: [
            3.0, 3.0, 4.0, 4.0, 5.0, 4.0, 3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            2.0, 3.0, 3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, -1.0, -1.0, -1.0, -1.0, -1.0,
        ],
        effects: &[
            ("dynamicBass", 28.0),
            ("warmth", 18.0),
            ("vocalEnhance", 25.0),
            ("surround", 15.0),
            ("stereoWidener", 15.0),
            ("crossfeed", 12.0),
            ("harmonicExciter", 10.0),
            ("dynamicEnhance", 12.0),
            ("outputGain", 52.0),
        ],
    },
    PresetDef {
        key: "vastSoundstage",
        name: "声场",
        gains: [
            1.0, 1.0, 1.0, 2.0, 2.0, 2.0, 1.0, 1.0, 0.0, 0.0, -1.0, -1.0, -1.0, -1.0, 0.0, 0.0,
            0.0, 0.0, 1.0, 1.0, 2.0, 2.0, 3.0, 3.0, 4.0, 4.0, 4.0, 3.0, 2.0, 2.0, 1.0,
        ],
        effects: &[
            ("surround", 55.0),
            ("stereoWidener", 40.0),
            ("ambiance", 35.0),
            ("reverb", 20.0),
            ("crossfeed", 15.0),
            ("harmonicExciter", 15.0),
            ("clarity", 15.0),
            ("dynamicBass", 12.0),
            ("warmth", 5.0),
            ("outputGain", 51.0),
        ],
    },
    PresetDef {
        key: "sweetVocal",
        name: "派大星",
        gains: [
            -5.0, -5.0, -4.0, -4.0, -3.0, -2.0, 0.0, 1.0, 2.0, 3.0, 3.0, 3.0, 2.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, -1.0, -2.0, -2.0, -2.0, -3.0, -3.0, -3.0,
        ],
        effects: &[
            ("warmth", 40.0),
            ("vocalEnhance", 60.0),
            ("presence", 60.0),
            ("clarity", 80.0),
            ("harmonicExciter", 70.0),
            ("deEsser", 50.0),
            ("loudnessMaximizer", 50.0),
            ("loudnessCompensation", 60.0),
            ("outputGain", 55.0),
        ],
    },
];

/// Effect slider metadata in `AUDIO_EFFECTS_DEFAULT` order.
pub const EFFECT_DEFS: &[EffectDef] = &[
    EffectDef {
        key: "bassBoost",
        name: "低音增强",
        max: 100.0,
        default_value: 0.0,
        category: "basic",
        desc: "增强60Hz附近的低频，让低音更有力",
    },
    EffectDef {
        key: "dynamicBass",
        name: "动态低音",
        max: 100.0,
        default_value: 0.0,
        category: "basic",
        desc: "低频动态增强，低音更有弹性",
    },
    EffectDef {
        key: "warmth",
        name: "温暖感",
        max: 100.0,
        default_value: 0.0,
        category: "basic",
        desc: "增强250Hz中低频，声音更温暖厚实",
    },
    EffectDef {
        key: "vocalEnhance",
        name: "人声增强",
        max: 100.0,
        default_value: 0.0,
        category: "basic",
        desc: "增强3kHz中高频，让人声更突出",
    },
    EffectDef {
        key: "presence",
        name: "临场感",
        max: 100.0,
        default_value: 0.0,
        category: "basic",
        desc: "增强4kHz频段，提升声音临场感",
    },
    EffectDef {
        key: "clarity",
        name: "清晰度",
        max: 100.0,
        default_value: 0.0,
        category: "basic",
        desc: "增强8kHz以上高频，声音更清晰透亮",
    },
    EffectDef {
        key: "trebleBoost",
        name: "高音增强",
        max: 100.0,
        default_value: 0.0,
        category: "basic",
        desc: "增强6kHz以上高频，高音更明亮",
    },
    EffectDef {
        key: "dynamicEnhance",
        name: "动态压缩",
        max: 100.0,
        default_value: 0.0,
        category: "spatial",
        desc: "压缩动态范围，安静部分更响亮",
    },
    EffectDef {
        key: "ambiance",
        name: "氛围感",
        max: 100.0,
        default_value: 0.0,
        category: "spatial",
        desc: "添加短延迟反射，增加空间氛围感",
    },
    EffectDef {
        key: "surround",
        name: "环绕声",
        max: 100.0,
        default_value: 0.0,
        category: "spatial",
        desc: "添加声道间延迟差，模拟环绕声效果",
    },
    EffectDef {
        key: "reverb",
        name: "混响",
        max: 100.0,
        default_value: 0.0,
        category: "spatial",
        desc: "添加混响效果，模拟大厅或房间回声",
    },
    EffectDef {
        key: "outputGain",
        name: "输出增益",
        max: 100.0,
        default_value: 50.0,
        category: "master",
        desc: "调节输出音量大小",
    },
    EffectDef {
        key: "stereoBalance",
        name: "声道平衡",
        max: 100.0,
        default_value: 50.0,
        category: "master",
        desc: "调节左右声道平衡，50为居中",
    },
    EffectDef {
        key: "loudnessCompensation",
        name: "响度补偿",
        max: 100.0,
        default_value: 0.0,
        category: "master",
        desc: "补偿低音量下高低频损失，小音量也好听",
    },
    EffectDef {
        key: "harmonicExciter",
        name: "谐波激励",
        max: 100.0,
        default_value: 0.0,
        category: "professional",
        desc: "添加高频谐波，声音更明亮有细节",
    },
    EffectDef {
        key: "crossfeed",
        name: "交叉馈送",
        max: 100.0,
        default_value: 0.0,
        category: "spatial",
        desc: "模拟音箱听感，减少耳机疲劳感",
    },
    EffectDef {
        key: "subHarmonic",
        name: "低频谐波",
        max: 100.0,
        default_value: 0.0,
        category: "professional",
        desc: "生成低频次谐波，增强超低频感受",
    },
    EffectDef {
        key: "tubeSaturation",
        name: "电子管饱和",
        max: 100.0,
        default_value: 0.0,
        category: "professional",
        desc: "模拟电子管温暖失真，声音更饱满",
    },
    EffectDef {
        key: "multibandComp",
        name: "多段压缩",
        max: 100.0,
        default_value: 0.0,
        category: "professional",
        desc: "分频段独立压缩，各频段更均衡",
    },
    EffectDef {
        key: "deEsser",
        name: "去齿音",
        max: 100.0,
        default_value: 0.0,
        category: "professional",
        desc: "衰减6.5kHz齿音频段，减少刺耳感",
    },
    EffectDef {
        key: "stereoWidener",
        name: "立体声展宽",
        max: 100.0,
        default_value: 0.0,
        category: "spatial",
        desc: "扩展立体声宽度，声场更开阔",
    },
    EffectDef {
        key: "tapeEmulation",
        name: "磁带仿真",
        max: 100.0,
        default_value: 0.0,
        category: "professional",
        desc: "模拟磁带录音特性，声音更温暖柔和",
    },
    EffectDef {
        key: "loudnessMaximizer",
        name: "响度最大化",
        max: 100.0,
        default_value: 0.0,
        category: "master",
        desc: "提升整体响度，声音更饱满有力",
    },
];

/// Effect categories in the plugin's display order.
pub const EFFECT_CATEGORIES: &[EffectCategory] = &[
    EffectCategory {
        key: "basic",
        name: "基础增强",
        effects: &[
            "bassBoost",
            "dynamicBass",
            "warmth",
            "vocalEnhance",
            "presence",
            "clarity",
            "trebleBoost",
        ],
    },
    EffectCategory {
        key: "spatial",
        name: "空间效果",
        effects: &[
            "dynamicEnhance",
            "ambiance",
            "surround",
            "reverb",
            "stereoWidener",
            "crossfeed",
        ],
    },
    EffectCategory {
        key: "professional",
        name: "专业处理",
        effects: &[
            "harmonicExciter",
            "tubeSaturation",
            "subHarmonic",
            "tapeEmulation",
            "deEsser",
            "multibandComp",
        ],
    },
    EffectCategory {
        key: "master",
        name: "母带处理",
        effects: &[
            "loudnessMaximizer",
            "loudnessCompensation",
            "outputGain",
            "stereoBalance",
        ],
    },
];

/// Look up a factory preset by key.
pub fn preset_by_key(key: &str) -> Option<&'static PresetDef> {
    BUILTIN_PRESETS.iter().find(|p| p.key == key)
}

/// Look up effect metadata by JSON key.
pub fn effect_by_key(key: &str) -> Option<&'static EffectDef> {
    EFFECT_DEFS.iter().find(|e| e.key == key)
}

/// Frequency list mirrored here for convenience/tests.
pub const EQ_FREQUENCIES_UI: [f32; EQ_BAND_COUNT] = [
    20.0, 25.0, 31.5, 40.0, 50.0, 63.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0, 400.0,
    500.0, 630.0, 800.0, 1000.0, 1250.0, 1600.0, 2000.0, 2500.0, 3150.0, 4000.0, 5000.0, 6300.0,
    8000.0, 10000.0, 12500.0, 16000.0, 20000.0,
];
