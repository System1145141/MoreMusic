//! Export/import of the shareable subset of [`Config`] for backups (schema v2).
//!
//! A backup carries the user's preferences so a restored machine starts with the
//! same theme, volume, key bindings and library behaviour. Credentials and
//! machine-specific state must never leave the machine in a backup file, and an
//! imported backup must never overwrite the local ones:
//!
//! * [`export_settings`] resets `session` to default and clears
//!   `provider.cookie`, `provider.proxy` and `audio.device` before serialising.
//! * [`import_settings`] merges the backup's safe fields over the current config;
//!   `session`, `provider.cookie`, `provider.proxy`, `audio.device` and
//!   `library.roots` keep their current value. Library roots travel separately as
//!   `Backup.library_roots` so the caller can decide whether to apply them.
//!
//! `Config` has no account/token fields (login state lives in its own file), and
//! nothing here adds any.

use serde_json::Value;

use crate::config::{COVER_MODES, Config, SessionState};
use crate::error::{MError, Result};

/// Return the safe, shareable settings snapshot of `config` as a JSON value.
///
/// Login state, credentials, proxy, output device and session state (queue,
/// position, screen, window layout, exit volume) are stripped; every other
/// setting — audio/playback/UI/lyrics/library/provider preferences, key
/// bindings and the EQ preset — is preserved.
pub fn export_settings(config: &Config) -> Value {
    let mut safe = config.clone();
    safe.session = SessionState::default();
    safe.provider.cookie = None;
    safe.provider.proxy = None;
    safe.audio.device = None;
    safe.cast.last_device_id = None;
    safe.cast.last_device_name = None;
    serde_json::to_value(&safe).unwrap_or(Value::Null)
}

/// Merge safe settings from a backup `value` into `config`.
///
/// The backup may be partial: fields missing from the JSON keep the current
/// value (which itself falls back to [`Config::default`]). Sensitive or
/// machine-specific fields present in the backup are ignored — `session`,
/// `provider.cookie`, `provider.proxy` and `audio.device` keep their current
/// values, and `library.roots` is left for the caller to replace from
/// `Backup.library_roots`. Out-of-range numeric and UI values are clamped to the
/// same bounds the settings screen enforces.
///
/// Returns a clear Chinese error when the value is not a JSON object or cannot
/// be parsed; on error `config` is left untouched.
pub fn import_settings(config: &mut Config, value: &Value) -> Result<()> {
    if !value.is_object() {
        return Err(MError::Other(
            "备份中的设置格式无效：settings 必须是 JSON 对象".to_string(),
        ));
    }
    let base = serde_json::to_value(&*config)
        .map_err(|e| MError::Config(format!("当前设置无法序列化：{e}")))?;
    let merged = merge_value(base, value);
    let mut parsed: Config = serde_json::from_value(merged)
        .map_err(|e| MError::Other(format!("备份设置无法解析：{e}")))?;

    // Credentials and machine-specific state never come from the backup.
    parsed.session = config.session.clone();
    parsed.provider.cookie = config.provider.cookie.clone();
    parsed.provider.proxy = config.provider.proxy.clone();
    parsed.audio.device = config.audio.device.clone();
    // Roots are carried by `Backup.library_roots`; preserve the current ones so
    // an old or empty-roots backup cannot silently wipe them.
    parsed.library.roots = config.library.roots.clone();
    parsed.cast.last_device_id = config.cast.last_device_id.clone();
    parsed.cast.last_device_name = config.cast.last_device_name.clone();

    sanitize(&mut parsed);
    *config = parsed;
    Ok(())
}

/// Clamp imported values to the ranges the settings UI allows.
fn sanitize(config: &mut Config) {
    config.playback.speed = config.playback.speed.clamp(0.1, 5.0);
    config.audio.volume = config.audio.volume.clamp(0.0, 1.0);
    config.audio.buffer_ms = config.audio.buffer_ms.clamp(10, 500);
    config.audio.crossfade_ms = config.audio.crossfade_ms.min(12_000);
    if let Some(rate) = config.audio.sample_rate {
        config.audio.sample_rate = Some(rate.clamp(8_000, 384_000));
    }
    config.ui.tick_ms = config.ui.tick_ms.clamp(16, 10_000);
    if !COVER_MODES.contains(&config.ui.cover_mode.as_str()) {
        config.ui.cover_mode = "auto".to_string();
    }
    if config.ui.theme.trim().is_empty() {
        config.ui.theme = "default".to_string();
    }
    config.cast.default_volume = config.cast.default_volume.min(100);
    config.cast.discover_timeout_secs = config.cast.discover_timeout_secs.clamp(1, 15);
}

/// Merge `patch` over `base`: objects merge recursively, a `null` object section
/// keeps the base, and every other value replaces it. `keys` is a complete map
/// in an exported config and is replaced as a whole (so imports match the backup
/// exactly instead of keeping unrelated local overrides).
fn merge_value(base: Value, patch: &Value) -> Value {
    match (base, patch) {
        (Value::Object(mut map), Value::Object(patch_map)) => {
            for (key, value) in patch_map {
                let old = map.remove(key).unwrap_or(Value::Null);
                let merged = if key == "keys" {
                    value.clone()
                } else {
                    merge_value(old, value)
                };
                map.insert(key.clone(), merged);
            }
            Value::Object(map)
        }
        (base @ Value::Object(_), Value::Null) => base,
        (_, other) => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::config::WindowLayout;
    use crate::types::RepeatMode;

    fn sample() -> Config {
        let mut cfg = Config::default();
        cfg.ui.theme = "ocean".into();
        cfg.ui.tick_ms = 120;
        cfg.audio.volume = 0.55;
        cfg.audio.crossfade_ms = 1500;
        cfg.audio.buffer_ms = 80;
        cfg.playback.speed = 1.25;
        cfg.playback.repeat = RepeatMode::All;
        cfg.library.watch = false;
        cfg.lyrics.offset_ms = 250;
        cfg.provider.quality = "hires".into();
        cfg.keys.insert("playPause".into(), "ctrl+p".into());
        cfg.eq_preset = Some("warm".into());
        cfg
    }

    #[test]
    fn export_strips_sensitive_and_machine_fields() {
        let mut cfg = sample();
        cfg.provider.cookie = Some("COOKIE_SECRET_X".into());
        cfg.provider.proxy = Some("http://PROXY_SECRET:8080".into());
        cfg.audio.device = Some("DEVICE_SECRET_OUT".into());
        cfg.audio.sample_rate = Some(48_000);
        cfg.session.queue = vec![424242];
        cfg.session.index = 3;
        cfg.session.position_ms = 987_654;
        cfg.session.screen = Some("SESSION_SCREEN_SECRET".into());
        cfg.session.volume = Some(0.123_456);
        cfg.session.windows.insert(
            "WINDOW_SECRET_SCREEN".into(),
            WindowLayout {
                x: 1,
                y: 2,
                width: 3,
                height: 4,
            },
        );

        let value = export_settings(&cfg);
        let text = serde_json::to_string(&value).expect("serialize");
        for secret in [
            "COOKIE_SECRET_X",
            "PROXY_SECRET",
            "DEVICE_SECRET_OUT",
            "SESSION_SCREEN_SECRET",
            "WINDOW_SECRET_SCREEN",
            "424242",
            "987654",
        ] {
            assert!(!text.contains(secret), "export leaked {secret}: {text}");
        }
        // Config has no account/token fields and the export must not gain any.
        assert!(!text.contains("token"), "{text}");
        assert!(!text.contains("account"), "{text}");

        assert!(value["provider"]["cookie"].is_null());
        assert!(value["provider"]["proxy"].is_null());
        assert!(value["audio"]["device"].is_null());
        assert_eq!(value["session"]["queue"], serde_json::json!([]));
        assert_eq!(value["session"]["windows"], serde_json::json!({}));
        assert!(value["session"]["screen"].is_null());

        // Safe fields survive.
        assert_eq!(value["ui"]["theme"], "ocean");
        assert!((value["playback"]["speed"].as_f64().unwrap() - 1.25).abs() < 1e-6);
        assert!((value["audio"]["volume"].as_f64().unwrap() - 0.55).abs() < 1e-6);
        assert_eq!(value["audio"]["crossfadeMs"], 1500);
        assert_eq!(value["audio"]["sampleRate"], 48_000);
        assert_eq!(value["keys"]["playPause"], "ctrl+p");
        assert_eq!(value["eqPreset"], "warm");
        assert_eq!(value["provider"]["quality"], "hires");
        assert_eq!(value["library"]["watch"], false);
        assert_eq!(value["lyrics"]["offsetMs"], 250);
    }

    #[test]
    fn export_import_round_trip_restores_safe_fields_and_keeps_sensitive() {
        let mut source = sample();
        source.audio.sample_rate = Some(48_000);
        let exported = export_settings(&source);

        let mut target = Config::default();
        target.ui.theme = "old".into();
        target.audio.volume = 0.1;
        target.audio.crossfade_ms = 0;
        target.playback.speed = 0.5;
        target.provider.cookie = Some("KEEP_COOKIE".into());
        target.provider.proxy = Some("KEEP_PROXY".into());
        target.audio.device = Some("KEEP_DEVICE".into());
        target.session.queue = vec![7, 8, 9];
        target.session.screen = Some("library".into());
        target.session.windows.insert(
            "library".into(),
            WindowLayout {
                x: 0,
                y: 0,
                width: 80,
                height: 24,
            },
        );
        target.library.roots = vec![PathBuf::from("/current/root")];
        target.keys.insert("nextTrack".into(), "ctrl+n".into());

        import_settings(&mut target, &exported).expect("import");

        assert_eq!(target.ui.theme, "ocean");
        assert_eq!(target.ui.tick_ms, 120);
        assert_eq!(target.audio.crossfade_ms, 1500);
        assert_eq!(target.audio.buffer_ms, 80);
        assert_eq!(target.audio.sample_rate, Some(48_000));
        assert!((target.audio.volume - source.audio.volume).abs() < 1e-6);
        assert!((target.playback.speed - 1.25).abs() < 1e-6);
        assert_eq!(target.playback.repeat, RepeatMode::All);
        assert_eq!(
            target.keys.get("playPause").map(String::as_str),
            Some("ctrl+p")
        );
        assert_eq!(
            target.keys.get("nextTrack"),
            None,
            "keys are restored exactly"
        );
        assert_eq!(target.eq_preset.as_deref(), Some("warm"));
        assert_eq!(target.provider.quality, "hires");
        assert_eq!(target.lyrics.offset_ms, 250);
        assert!(!target.library.watch);

        // Sensitive / machine fields stay the target's own values.
        assert_eq!(target.provider.cookie.as_deref(), Some("KEEP_COOKIE"));
        assert_eq!(target.provider.proxy.as_deref(), Some("KEEP_PROXY"));
        assert_eq!(target.audio.device.as_deref(), Some("KEEP_DEVICE"));
        assert_eq!(target.session.queue, vec![7, 8, 9]);
        assert_eq!(target.session.screen.as_deref(), Some("library"));
        assert!(target.session.windows.contains_key("library"));
        assert_eq!(target.library.roots, vec![PathBuf::from("/current/root")]);
    }

    #[test]
    fn import_ignores_sensitive_fields_forged_in_backup() {
        let mut config = Config::default();
        config.provider.cookie = Some("LOCAL_COOKIE".into());
        config.provider.proxy = Some("LOCAL_PROXY".into());
        config.audio.device = Some("LOCAL_DEVICE".into());
        config.session.screen = Some("home".into());
        config.library.roots = vec![PathBuf::from("/local/root")];
        let forged = serde_json::json!({
            "provider": { "cookie": "FORGED_COOKIE", "proxy": "FORGED_PROXY", "quality": "128k" },
            "audio": { "device": "FORGED_DEVICE", "volume": 0.25 },
            "session": {
                "queue": [1, 2, 3],
                "screen": "forged-screen",
                "windows": { "forged-window": { "x": 1, "y": 2, "width": 3, "height": 4 } }
            },
            "library": { "roots": ["/forged/root"], "watch": false },
            "ui": { "theme": "solarized" }
        });

        import_settings(&mut config, &forged).expect("import");

        assert_eq!(config.provider.cookie.as_deref(), Some("LOCAL_COOKIE"));
        assert_eq!(config.provider.proxy.as_deref(), Some("LOCAL_PROXY"));
        assert_eq!(config.audio.device.as_deref(), Some("LOCAL_DEVICE"));
        assert_eq!(config.session.screen.as_deref(), Some("home"));
        assert!(config.session.queue.is_empty());
        assert!(config.session.windows.is_empty());
        assert_eq!(config.library.roots, vec![PathBuf::from("/local/root")]);
        // Safe fields from the same document are applied.
        assert_eq!(config.provider.quality, "128k");
        assert!((config.audio.volume - 0.25).abs() < 1e-6);
        assert_eq!(config.ui.theme, "solarized");
        assert!(!config.library.watch);
    }

    #[test]
    fn import_tolerates_missing_fields_and_clamps_out_of_range_values() {
        let mut config = Config::default();
        config.ui.theme = "keep".into();
        let patch = serde_json::json!({
            "playback": { "speed": 99.0 },
            "audio": { "volume": 4.0, "bufferMs": 0, "crossfadeMs": 999_999, "sampleRate": 1 },
            "ui": { "coverMode": "nope", "tickMs": 0 }
        });
        import_settings(&mut config, &patch).expect("partial settings import");

        assert_eq!(config.playback.speed, 5.0);
        assert_eq!(config.audio.volume, 1.0);
        assert_eq!(config.audio.buffer_ms, 10);
        assert_eq!(config.audio.crossfade_ms, 12_000);
        assert_eq!(config.audio.sample_rate, Some(8_000));
        assert_eq!(config.ui.cover_mode, "auto");
        assert_eq!(config.ui.tick_ms, 16);
        assert_eq!(
            config.ui.theme, "keep",
            "missing fields keep the current value"
        );
        assert_eq!(config.audio.gapless, Config::default().audio.gapless);
    }

    #[test]
    fn import_reports_clear_errors_and_never_mutates_on_failure() {
        let mut config = Config::default();
        config.ui.theme = "before".into();
        for bad in [
            serde_json::json!("not settings"),
            serde_json::json!([1, 2]),
            serde_json::json!(null),
        ] {
            let err = import_settings(&mut config, &bad).expect_err("non-object must fail");
            assert!(
                err.to_string().contains("设置"),
                "unexpected message: {err}"
            );
        }
        let broken = serde_json::json!({"audio": {"volume": "loud"}, "ui": {"theme": "after"}});
        let err = import_settings(&mut config, &broken).expect_err("bad type must fail");
        assert!(
            err.to_string().contains("无法解析"),
            "unexpected message: {err}"
        );
        assert_eq!(config.ui.theme, "before");
        assert!((config.audio.volume - Config::default().audio.volume).abs() < 1e-6);
    }

    #[test]
    fn cast_device_identity_stays_local_and_volume_is_clamped() {
        let mut current = Config::default();
        current.cast.last_device_id = Some("local-renderer".into());
        current.cast.last_device_name = Some("客厅音箱".into());
        let mut backup = sample();
        backup.cast.default_volume = 240;
        backup.cast.discover_timeout_secs = 99;
        backup.cast.last_device_id = Some("other-machine-device".into());
        backup.cast.last_device_name = Some("其他机器音箱".into());
        let exported = export_settings(&backup);
        assert!(exported["cast"]["lastDeviceId"].is_null());
        import_settings(&mut current, &exported).expect("import");
        assert_eq!(current.cast.default_volume, 100);
        assert_eq!(current.cast.discover_timeout_secs, 15);
        assert_eq!(
            current.cast.last_device_id.as_deref(),
            Some("local-renderer")
        );
        assert_eq!(current.cast.last_device_name.as_deref(), Some("客厅音箱"));
    }
}
