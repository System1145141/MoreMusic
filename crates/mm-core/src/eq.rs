//! The 31-band equalizer data model.
//!
//! Field names and JSON keys mirror the MoeKoe equalizer plugin exactly, because
//! settings are imported/exported verbatim (`chrome.storage.local.eqSettings` and
//! the `MEQ:2.0:` share codes). Anything renamed here breaks compatibility.

use serde::{Deserialize, Serialize};

/// Number of EQ bands (fixed by the plugin).
pub const EQ_BAND_COUNT: usize = 31;

/// Centre frequencies in Hz, index-aligned with every `gains` array.
pub const EQ_FREQUENCIES: [f32; EQ_BAND_COUNT] = [
    20.0, 25.0, 31.5, 40.0, 50.0, 63.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0, 400.0,
    500.0, 630.0, 800.0, 1000.0, 1250.0, 1600.0, 2000.0, 2500.0, 3150.0, 4000.0, 5000.0, 6300.0,
    8000.0, 10000.0, 12500.0, 16000.0, 20000.0,
];

/// Minimum UI gain in dB.
pub const GAIN_MIN: f32 = -6.0;
/// Maximum UI gain in dB.
pub const GAIN_MAX: f32 = 6.0;
/// UI gain step in dB.
pub const GAIN_STEP: f32 = 0.5;
/// Minimum Q.
pub const Q_MIN: f32 = 0.1;
/// Maximum Q.
pub const Q_MAX: f32 = 18.0;
/// Default Q for every band.
pub const Q_DEFAULT: f32 = 1.4;
/// UI Q step.
pub const Q_STEP: f32 = 0.1;

/// Which channel layout the 31 biquads run in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelMode {
    /// One band chain applied to both channels.
    #[default]
    Stereo,
    /// Only the left input reaches the chain.
    Left,
    /// Only the right input reaches the chain.
    Right,
    /// Independent L/R band chains with separate gains and Q values.
    Independent,
}

impl ChannelMode {
    /// Stable string used in settings and share codes.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stereo => "stereo",
            Self::Left => "left",
            Self::Right => "right",
            Self::Independent => "independent",
        }
    }
}

fn zero_gains() -> [f32; EQ_BAND_COUNT] {
    [0.0; EQ_BAND_COUNT]
}

fn default_qs() -> [f32; EQ_BAND_COUNT] {
    [Q_DEFAULT; EQ_BAND_COUNT]
}

fn default_true() -> bool {
    true
}

/// The 23-slider "音效增强" section.
///
/// Unlike the plugin's WebAudio graph, every slider here is an independent
/// parameter; `output_gain` and `stereo_balance` keep their 50 = unity default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EffectsSettings {
    pub bass_boost: f32,
    pub dynamic_bass: f32,
    pub warmth: f32,
    pub vocal_enhance: f32,
    pub presence: f32,
    pub clarity: f32,
    pub treble_boost: f32,
    pub dynamic_enhance: f32,
    pub ambiance: f32,
    pub surround: f32,
    pub reverb: f32,
    pub output_gain: f32,
    pub stereo_balance: f32,
    pub loudness_compensation: f32,
    pub harmonic_exciter: f32,
    pub crossfeed: f32,
    pub sub_harmonic: f32,
    pub tube_saturation: f32,
    pub multiband_comp: f32,
    pub de_esser: f32,
    pub stereo_widener: f32,
    pub tape_emulation: f32,
    pub loudness_maximizer: f32,
}

impl Default for EffectsSettings {
    fn default() -> Self {
        Self {
            bass_boost: 0.0,
            dynamic_bass: 0.0,
            warmth: 0.0,
            vocal_enhance: 0.0,
            presence: 0.0,
            clarity: 0.0,
            treble_boost: 0.0,
            dynamic_enhance: 0.0,
            ambiance: 0.0,
            surround: 0.0,
            reverb: 0.0,
            output_gain: 50.0,
            stereo_balance: 50.0,
            loudness_compensation: 0.0,
            harmonic_exciter: 0.0,
            crossfeed: 0.0,
            sub_harmonic: 0.0,
            tube_saturation: 0.0,
            multiband_comp: 0.0,
            de_esser: 0.0,
            stereo_widener: 0.0,
            tape_emulation: 0.0,
            loudness_maximizer: 0.0,
        }
    }
}

impl EffectsSettings {
    /// Read a slider by its JSON key.
    pub fn get(&self, key: &str) -> Option<f32> {
        Some(match key {
            "bassBoost" => self.bass_boost,
            "dynamicBass" => self.dynamic_bass,
            "warmth" => self.warmth,
            "vocalEnhance" => self.vocal_enhance,
            "presence" => self.presence,
            "clarity" => self.clarity,
            "trebleBoost" => self.treble_boost,
            "dynamicEnhance" => self.dynamic_enhance,
            "ambiance" => self.ambiance,
            "surround" => self.surround,
            "reverb" => self.reverb,
            "outputGain" => self.output_gain,
            "stereoBalance" => self.stereo_balance,
            "loudnessCompensation" => self.loudness_compensation,
            "harmonicExciter" => self.harmonic_exciter,
            "crossfeed" => self.crossfeed,
            "subHarmonic" => self.sub_harmonic,
            "tubeSaturation" => self.tube_saturation,
            "multibandComp" => self.multiband_comp,
            "deEsser" => self.de_esser,
            "stereoWidener" => self.stereo_widener,
            "tapeEmulation" => self.tape_emulation,
            "loudnessMaximizer" => self.loudness_maximizer,
            _ => return None,
        })
    }

    /// Write a slider by its JSON key, clamped to 0..=100 (non-finite -> 0).
    pub fn set(&mut self, key: &str, value: f32) -> bool {
        let v = if value.is_finite() {
            value.clamp(0.0, 100.0)
        } else {
            0.0
        };
        match key {
            "bassBoost" => self.bass_boost = v,
            "dynamicBass" => self.dynamic_bass = v,
            "warmth" => self.warmth = v,
            "vocalEnhance" => self.vocal_enhance = v,
            "presence" => self.presence = v,
            "clarity" => self.clarity = v,
            "trebleBoost" => self.treble_boost = v,
            "dynamicEnhance" => self.dynamic_enhance = v,
            "ambiance" => self.ambiance = v,
            "surround" => self.surround = v,
            "reverb" => self.reverb = v,
            "outputGain" => self.output_gain = v,
            "stereoBalance" => self.stereo_balance = v,
            "loudnessCompensation" => self.loudness_compensation = v,
            "harmonicExciter" => self.harmonic_exciter = v,
            "crossfeed" => self.crossfeed = v,
            "subHarmonic" => self.sub_harmonic = v,
            "tubeSaturation" => self.tube_saturation = v,
            "multibandComp" => self.multiband_comp = v,
            "deEsser" => self.de_esser = v,
            "stereoWidener" => self.stereo_widener = v,
            "tapeEmulation" => self.tape_emulation = v,
            "loudnessMaximizer" => self.loudness_maximizer = v,
            _ => return false,
        }
        true
    }

    /// True when every slider sits at its default.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// True when nothing but the always-present defaults would change the sound.
    pub fn is_audible(&self) -> bool {
        let d = Self::default();
        let mut other = self.clone();
        other.output_gain = d.output_gain;
        other.stereo_balance = d.stereo_balance;
        !other.is_default()
    }
}

/// Per-band dynamic EQ driven by the 4096-point analyser.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DynamicEqSettings {
    pub enabled: bool,
    /// dB, -60..0.
    pub threshold: f32,
    /// 1..20.
    pub ratio: f32,
    /// Seconds; cosmetic in the plugin (fixed 30 ms smoothing is used).
    pub attack: f32,
    /// Seconds; cosmetic in the plugin.
    pub release: f32,
}

impl Default for DynamicEqSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            threshold: -30.0,
            ratio: 6.0,
            attack: 0.02,
            release: 0.15,
        }
    }
}

/// DC-blocking high-pass at the head of the chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DcFilterSettings {
    pub enabled: bool,
    #[serde(rename = "cutoffFreq")]
    pub cutoff_freq: f32,
    #[serde(rename = "Q", alias = "q")]
    pub q: f32,
}

impl Default for DcFilterSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            cutoff_freq: 20.0,
            q: 0.707,
        }
    }
}

/// Output dithering (TPDF, optional noise shaping).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DitherSettings {
    pub enabled: bool,
    pub target_bits: u8,
    pub noise_shaping: bool,
}

impl Default for DitherSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            target_bits: 16,
            noise_shaping: true,
        }
    }
}

/// Oversampled true-peak limiter settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TruePeakSettings {
    pub enabled: bool,
    /// dBFS detection threshold, default -1.0.
    pub threshold: f32,
    /// dBFS ceiling, default -0.5.
    pub ceiling: f32,
    /// Seconds.
    pub release: f32,
    /// Oversampling factor (informational; the Rust chain runs at 4x internally).
    pub oversample: u32,
}

impl Default for TruePeakSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold: -1.0,
            ceiling: -0.5,
            release: 0.1,
            oversample: 4,
        }
    }
}

/// Reference spectrum captured from the current playback, used for matching.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
pub struct ReferenceProfile {
    pub sample_rate: u32,
    pub fft_size: u32,
    /// Averaged magnitudes, 0.0..=1.0, length == fft_size / 2.
    pub frequency_data: Vec<f32>,
    pub timestamp: u64,
    #[serde(default)]
    pub frame_count: u32,
}

/// Complete equalizer state — the 21 keys of `DEFAULT_SETTINGS`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EqSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub gains: [f32; EQ_BAND_COUNT],
    pub q_values: [f32; EQ_BAND_COUNT],
    pub preset: String,
    pub plugin_disabled: bool,
    pub effects: Option<EffectsSettings>,
    #[serde(default = "default_true")]
    pub effects_enabled: bool,
    pub channel_mode: ChannelMode,
    pub left_gains: [f32; EQ_BAND_COUNT],
    pub right_gains: [f32; EQ_BAND_COUNT],
    pub left_q_values: [f32; EQ_BAND_COUNT],
    pub right_q_values: [f32; EQ_BAND_COUNT],
    #[serde(rename = "dynamicEQ", alias = "dynamicEq")]
    pub dynamic_eq: Option<DynamicEqSettings>,
    pub mid_side_enabled: bool,
    pub mid_gains: [f32; EQ_BAND_COUNT],
    pub side_gains: [f32; EQ_BAND_COUNT],
    pub linear_phase_enabled: bool,
    pub reference_profile: Option<ReferenceProfile>,
    pub dc_filter: Option<DcFilterSettings>,
    pub dither: Option<DitherSettings>,
    pub true_peak_limiter: Option<TruePeakSettings>,
}

impl Default for EqSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            gains: zero_gains(),
            q_values: default_qs(),
            preset: "flat".to_string(),
            plugin_disabled: false,
            effects: None,
            effects_enabled: true,
            channel_mode: ChannelMode::Stereo,
            left_gains: zero_gains(),
            right_gains: zero_gains(),
            left_q_values: default_qs(),
            right_q_values: default_qs(),
            dynamic_eq: None,
            mid_side_enabled: false,
            mid_gains: zero_gains(),
            side_gains: zero_gains(),
            linear_phase_enabled: false,
            reference_profile: None,
            dc_filter: None,
            dither: None,
            true_peak_limiter: None,
        }
    }
}

impl EqSettings {
    /// Gains actually used for the active mode.
    pub fn active_gains(&self) -> [f32; EQ_BAND_COUNT] {
        match self.channel_mode {
            ChannelMode::Independent => self.left_gains,
            _ => self.gains,
        }
    }

    /// Effective DC filter (plugin falls back to defaults when unset).
    pub fn dc_filter(&self) -> DcFilterSettings {
        self.dc_filter.clone().unwrap_or_default()
    }

    /// Effective dither settings. Quirk: a plugin config missing `dither` means
    /// *enabled*, not disabled, because `cfg.enabled !== false` is the test.
    pub fn dither(&self) -> DitherSettings {
        match &self.dither {
            Some(d) => d.clone(),
            None => DitherSettings {
                enabled: true,
                ..DitherSettings::default()
            },
        }
    }

    /// Effective true-peak limiter settings.
    pub fn true_peak(&self) -> TruePeakSettings {
        self.true_peak_limiter.clone().unwrap_or_default()
    }

    /// Effective dynamic EQ settings.
    pub fn dynamic_eq(&self) -> DynamicEqSettings {
        self.dynamic_eq.clone().unwrap_or_default()
    }

    /// Effective effects values (defaults when the section is absent).
    pub fn effects(&self) -> EffectsSettings {
        self.effects.clone().unwrap_or_default()
    }

    /// Whether the effect bus is engaged at all (mirrors the plugin's relay).
    pub fn effects_active(&self) -> bool {
        self.effects_enabled && self.effects.as_ref().is_some_and(|e| !e.is_default())
    }

    /// Reset every band to 0 dB (and every Q to its default) and select the
    /// flat preset.
    ///
    /// Every gain set is cleared: in `Independent` mode the audible gains are
    /// `left_gains`/`right_gains`, and in mid/side mode `mid_gains`/`side_gains`;
    /// leaving those behind made the EQ screen's "reset all bands" appear to do
    /// nothing in those modes.
    pub fn reset_bands(&mut self) {
        self.gains = zero_gains();
        self.left_gains = zero_gains();
        self.right_gains = zero_gains();
        self.mid_gains = zero_gains();
        self.side_gains = zero_gains();
        self.q_values = default_qs();
        self.left_q_values = default_qs();
        self.right_q_values = default_qs();
        self.preset = "flat".to_string();
    }

    /// Clamp gains to the UI range and quantise to the 0.5 dB step.
    pub fn quantise(&mut self) {
        for g in self.gains.iter_mut() {
            *g = quantise_gain(*g);
        }
        for g in self
            .left_gains
            .iter_mut()
            .chain(self.right_gains.iter_mut())
        {
            *g = quantise_gain(*g);
        }
        for q in self.q_values.iter_mut() {
            *q = quantise_q(*q);
        }
    }

    /// Apply a factory preset by key, exactly like the plugin's preset buttons.
    pub fn apply_preset(&mut self, key: &str) -> bool {
        let Some(p) = crate::presets::preset_by_key(key) else {
            return false;
        };
        self.gains = p.gains;
        self.q_values = default_qs();
        self.preset = p.key.to_string();
        // Plugin preset semantics (spec §12.1): presets never inherit the
        // previous effects object. Every preset starts from the default effect
        // values, merges its own overrides on top, and switches the bus on only
        // when it carries effects — otherwise a reverb left on by hand stayed
        // audible under a preset that has none.
        let mut effects = EffectsSettings::default();
        for (k, v) in p.effects {
            effects.set(k, *v);
        }
        self.effects = Some(effects);
        self.effects_enabled = p.enables_effects();
        true
    }
}

/// Clamp + snap a band gain to the 0.5 dB grid (non-finite -> 0 dB).
pub fn quantise_gain(gain: f32) -> f32 {
    if !gain.is_finite() {
        return 0.0;
    }
    let snapped = (gain / GAIN_STEP).round() * GAIN_STEP;
    snapped.clamp(GAIN_MIN, GAIN_MAX)
}

/// Clamp + snap a Q value to the 0.1 grid (non-finite -> default Q).
pub fn quantise_q(q: f32) -> f32 {
    if !q.is_finite() {
        return Q_DEFAULT;
    }
    let snapped = (q / Q_STEP).round() * Q_STEP;
    snapped.clamp(Q_MIN, Q_MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_plugin() {
        let s = EqSettings::default();
        assert!(s.enabled);
        assert!(s.effects_enabled);
        assert_eq!(s.preset, "flat");
        assert_eq!(s.q_values[0], 1.4);
        assert!(s.dither().enabled, "missing dither block means enabled");
        assert!(!s.effects_active());
    }

    #[test]
    fn json_keys_match_plugin() {
        let s = EqSettings::default();
        let v = serde_json::to_value(&s).unwrap();
        for key in [
            "gains",
            "qValues",
            "pluginDisabled",
            "effectsEnabled",
            "channelMode",
            "leftGains",
            "rightGains",
            "leftQValues",
            "rightQValues",
            "dynamicEQ",
            "midSideEnabled",
            "midGains",
            "sideGains",
            "linearPhaseEnabled",
            "referenceProfile",
            "dcFilter",
            "dither",
            "truePeakLimiter",
        ] {
            assert!(v.get(key).is_some(), "missing json key {key}");
        }
    }

    #[test]
    fn presets_reset_effects_to_defaults_and_disable_the_bus_when_absent() {
        let mut s = EqSettings::default();
        let mut manual = EffectsSettings::default();
        manual.set("reverb", 80.0);
        s.effects = Some(manual);
        s.effects_enabled = true;
        assert!(s.effects_active());

        // A preset without effects disables the bus and clears old sliders.
        assert!(s.apply_preset("flat"));
        assert!(
            !s.effects_enabled,
            "a preset with no effects disables the bus"
        );
        assert_eq!(s.effects().get("reverb"), Some(0.0));
        assert!(!s.effects_active());

        // An effects preset starts from defaults, not from the old object.
        let preset = crate::presets::BUILTIN_PRESETS
            .iter()
            .find(|p| p.enables_effects())
            .expect("an effects preset");
        let untouched = crate::presets::EFFECT_DEFS
            .iter()
            .map(|d| d.key)
            .find(|key| preset.effect(key).is_none())
            .expect("an effect the preset does not set");
        let mut manual = EffectsSettings::default();
        manual.set(untouched, 90.0);
        s.effects = Some(manual);
        s.effects_enabled = false;
        assert!(s.apply_preset(preset.key));
        assert!(s.effects_enabled, "an effects preset switches the bus on");
        assert_eq!(
            s.effects().get(untouched),
            EffectsSettings::default().get(untouched),
            "old overrides not in the preset must be cleared"
        );
        for (key, value) in preset.effects {
            assert_eq!(s.effects().get(key), Some(*value), "preset override {key}");
        }
    }

    #[test]
    fn presets_apply_and_quantise() {
        let mut s = EqSettings::default();
        assert!(s.apply_preset("rock"));
        assert_eq!(s.preset, "rock");
        assert!(s.gains.iter().any(|g| g.abs() > 0.1));
        s.quantise();
        for g in s.gains {
            assert!((GAIN_MIN..=GAIN_MAX).contains(&g));
        }
    }

    #[test]
    fn all_builtin_presets_exist_and_are_31_bands() {
        assert_eq!(crate::presets::BUILTIN_PRESETS.len(), 35);
        for p in crate::presets::BUILTIN_PRESETS {
            assert_eq!(p.gains.len(), EQ_BAND_COUNT);
            assert!(!p.name.is_empty());
        }
    }

    #[test]
    fn non_finite_sliders_and_quantisers_are_sanitized() {
        let mut effects = EffectsSettings::default();
        assert!(effects.set("dynamicEnhance", f32::NAN));
        assert_eq!(effects.dynamic_enhance, 0.0);
        assert!(effects.set("reverb", f32::INFINITY));
        assert_eq!(effects.reverb, 0.0);
        assert_eq!(quantise_gain(f32::NAN), 0.0);
        assert_eq!(quantise_gain(f32::INFINITY), 0.0);
        assert_eq!(quantise_q(f32::NAN), Q_DEFAULT);
        assert_eq!(quantise_q(f32::NEG_INFINITY), Q_DEFAULT);
    }
}
