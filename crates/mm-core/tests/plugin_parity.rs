//! Traceability checks: MoreMusic's EQ tables must equal MoeKoe Music's
//! 31-band plugin constants byte for byte (fixtures/eq/plugin-constants.json).

use mm_core::{
    BUILTIN_PRESETS, ChannelMode, EFFECT_DEFS, EQ_BAND_COUNT, EQ_FREQUENCIES, EqSettings,
    preset_by_key,
};
use serde_json::Value;

fn fixture() -> Value {
    let raw = include_str!("../../../fixtures/eq/plugin-constants.json");
    serde_json::from_str(raw).expect("plugin constants fixture")
}

#[test]
fn band_frequencies_match_the_plugin() {
    let doc = fixture();
    let freqs = doc["EQ_FREQUENCIES"].as_array().expect("frequencies");
    assert_eq!(freqs.len(), EQ_BAND_COUNT);
    for (i, value) in freqs.iter().enumerate() {
        let expected = value.as_f64().expect("number") as f32;
        assert!((EQ_FREQUENCIES[i] - expected).abs() < 1e-4, "band {i}");
    }
}

#[test]
fn every_plugin_preset_is_present_with_identical_gains() {
    let doc = fixture();
    let presets = doc["EQ_PRESETS"].as_object().expect("presets");
    assert_eq!(presets.len(), BUILTIN_PRESETS.len(), "preset count");
    assert_eq!(presets.len(), 35);
    for (key, def) in presets {
        let ours = preset_by_key(key).unwrap_or_else(|| panic!("missing preset {key}"));
        assert_eq!(
            ours.name,
            def["name"].as_str().expect("name"),
            "name of {key}"
        );
        let gains = def["gains"].as_array().expect("gains");
        assert_eq!(gains.len(), EQ_BAND_COUNT, "bands of {key}");
        for (i, gain) in gains.iter().enumerate() {
            let expected = gain.as_f64().expect("gain") as f32;
            assert!(
                (ours.gains[i] - expected).abs() < 1e-4,
                "preset {key} band {i}"
            );
        }
        if let Some(effects) = def.get("effects").and_then(Value::as_object) {
            assert_eq!(ours.effects.len(), effects.len(), "effects of {key}");
            for (effect_key, our_value) in ours.effects {
                let expected = effects
                    .get(*effect_key)
                    .and_then(Value::as_f64)
                    .unwrap_or_else(|| panic!("preset {key} effect {effect_key}"))
                    as f32;
                assert!(
                    (our_value - expected).abs() < 1e-4,
                    "preset {key} effect {effect_key}"
                );
            }
        }
    }
}

#[test]
fn effect_definitions_match_the_plugin() {
    let doc = fixture();
    let info = doc["EFFECTS_INFO"].as_object().expect("effects info");
    assert_eq!(info.len(), EFFECT_DEFS.len(), "effect count");
    assert_eq!(EFFECT_DEFS.len(), 23);
    let defaults = doc["AUDIO_EFFECTS_DEFAULT"].as_object().expect("defaults");
    let settings = EqSettings::default();
    let encoded = serde_json::to_value(settings.effects()).expect("effects json");
    let mut total = 0.0;
    for (key, meta) in info {
        let def = mm_core::effect_by_key(key).unwrap_or_else(|| panic!("missing effect {key}"));
        assert_eq!(
            def.name,
            meta["name"].as_str().expect("name"),
            "name of {key}"
        );
        assert_eq!(
            f64::from(def.max),
            meta["max"].as_f64().expect("max"),
            "max of {key}"
        );
        let default = defaults[key].as_f64().expect("default") as f32;
        assert!(
            (def.default_value - default).abs() < 1e-4,
            "default of {key}"
        );
        let live = encoded[key].as_f64().expect("live default") as f32;
        assert!((live - default).abs() < 1e-4, "live default of {key}");
        total += 1.0;
    }
    assert_eq!(total, 23.0);
}

#[test]
fn advanced_defaults_match_the_plugin() {
    let doc = fixture();
    let eq = EqSettings::default();
    assert_eq!(eq.channel_mode, ChannelMode::Stereo);

    let dyn_eq = &doc["DYNAMIC_EQ_DEFAULT"];
    let ours = eq.dynamic_eq();
    assert_eq!(ours.enabled, dyn_eq["enabled"].as_bool().unwrap());
    assert!((ours.threshold - dyn_eq["threshold"].as_f64().unwrap() as f32).abs() < 1e-6);
    assert!((ours.ratio - dyn_eq["ratio"].as_f64().unwrap() as f32).abs() < 1e-6);
    assert!((ours.attack - dyn_eq["attack"].as_f64().unwrap() as f32).abs() < 1e-6);
    assert!((ours.release - dyn_eq["release"].as_f64().unwrap() as f32).abs() < 1e-6);

    let dc = &doc["DC_FILTER_DEFAULT"];
    let ours = eq.dc_filter();
    assert!(ours.enabled);
    assert!((ours.cutoff_freq - dc["cutoffFreq"].as_f64().unwrap() as f32).abs() < 1e-6);
    assert!((ours.q - dc["Q"].as_f64().unwrap() as f32).abs() < 1e-6);

    let dither = &doc["DITHER_DEFAULT"];
    let ours = eq.dither();
    // Plugin quirk: DEFAULT_SETTINGS stores dither as null and the node treats a
    // missing block as enabled (enabled = cfg.enabled !== false).
    assert!(eq.dither.is_none());
    assert!(ours.enabled, "null dither block must read as enabled");
    assert_eq!(
        ours.target_bits,
        dither["targetBits"].as_u64().unwrap() as u8
    );
    assert_eq!(
        ours.noise_shaping,
        dither["noiseShaping"].as_bool().unwrap()
    );

    let tp = &doc["TRUE_PEAK_LIMITER_DEFAULT"];
    let ours = eq.true_peak();
    assert!(ours.enabled);
    assert!((ours.threshold - tp["threshold"].as_f64().unwrap() as f32).abs() < 1e-6);
    assert!((ours.ceiling - tp["ceiling"].as_f64().unwrap() as f32).abs() < 1e-6);
    assert!((ours.release - tp["release"].as_f64().unwrap() as f32).abs() < 1e-6);
    assert_eq!(ours.oversample, tp["oversample"].as_u64().unwrap() as u32);
}

#[test]
fn json_key_names_match_the_plugin_storage() {
    let doc = fixture();
    let defaults = doc["AUDIO_EFFECTS_DEFAULT"].as_object().unwrap();
    let encoded = serde_json::to_value(EqSettings::default()).expect("eq json");
    let obj = encoded.as_object().expect("object");
    for key in [
        "enabled",
        "gains",
        "qValues",
        "preset",
        "pluginDisabled",
        "effects",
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
        assert!(obj.contains_key(key), "missing key {key}");
    }
    let live_effects = serde_json::to_value(EqSettings::default().effects()).expect("effects json");
    for key in defaults.keys() {
        assert!(
            live_effects.as_object().unwrap().contains_key(key),
            "effect {key}"
        );
    }
}
