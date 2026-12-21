//! User presets persisted next to the plugin's eq-presets.json.
//!
//! The plugin keeps custom presets as objects shaped like
//! {id: 'custom_' + Date.now(), name, gains, qValues, effects}. Rejecting a
//! duplicate name uses the exact message
//! 预设名称"X"已存在，请使用其他名称.

use mm_core::eq::{GAIN_MAX, GAIN_MIN, Q_DEFAULT, Q_MAX, Q_MIN};
use mm_core::{AppPaths, EQ_BAND_COUNT, EffectsSettings, EqSettings};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// One user preset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomPreset {
    /// Stable identifier, shaped like the plugin's custom_<millis>.
    pub id: String,
    /// Display name, unique per store.
    pub name: String,
    /// 31 band gains in dB.
    pub gains: [f32; EQ_BAND_COUNT],
    /// 31 band Q values.
    pub q_values: [f32; EQ_BAND_COUNT],
    /// Optional effects snapshot.
    #[serde(default)]
    pub effects: Option<EffectsSettings>,
}

impl CustomPreset {
    /// Build a preset with a generated id.
    pub fn new(
        name: impl Into<String>,
        gains: [f32; EQ_BAND_COUNT],
        q_values: [f32; EQ_BAND_COUNT],
        effects: Option<EffectsSettings>,
    ) -> Self {
        Self {
            id: next_id(),
            name: name.into(),
            gains: sanitize_gains(gains),
            q_values: sanitize_qs(q_values),
            effects,
        }
    }
}

impl Default for CustomPreset {
    fn default() -> Self {
        Self {
            id: next_id(),
            name: String::new(),
            gains: [0.0; EQ_BAND_COUNT],
            q_values: [Q_DEFAULT; EQ_BAND_COUNT],
            effects: None,
        }
    }
}

fn sanitize_gains(mut gains: [f32; EQ_BAND_COUNT]) -> [f32; EQ_BAND_COUNT] {
    for g in gains.iter_mut() {
        *g = if g.is_finite() {
            g.clamp(GAIN_MIN, GAIN_MAX)
        } else {
            0.0
        };
    }
    gains
}

fn sanitize_qs(mut qs: [f32; EQ_BAND_COUNT]) -> [f32; EQ_BAND_COUNT] {
    for q in qs.iter_mut() {
        *q = if q.is_finite() {
            q.clamp(Q_MIN, Q_MAX)
        } else {
            Q_DEFAULT
        };
    }
    qs
}

fn next_id() -> String {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("custom_{millis}_{seq}")
}

/// Preset store failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresetError {
    /// A preset with this name already exists.
    DuplicateName(String),
    /// No preset with this id.
    NotFound(String),
    /// The name is empty.
    InvalidName,
    /// Reading or writing failed.
    Io(String),
    /// The JSON file is malformed.
    Json(String),
}

impl fmt::Display for PresetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateName(name) => {
                write!(f, "预设名称\"{name}\"已存在，请使用其他名称")
            }
            Self::NotFound(id) => write!(f, "预设不存在：{id}"),
            Self::InvalidName => f.write_str("预设名称不能为空"),
            Self::Io(msg) => write!(f, "预设文件读写失败：{msg}"),
            Self::Json(msg) => write!(f, "预设文件格式错误：{msg}"),
        }
    }
}

impl std::error::Error for PresetError {}

/// JSON file backed store of user presets.
pub struct PresetStore {
    path: PathBuf,
    presets: Vec<CustomPreset>,
}

impl PresetStore {
    /// Load presets from path. A missing or malformed file yields an empty
    /// store (the plugin simply starts with no custom presets).
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let presets = match fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<Vec<CustomPreset>>(&text) {
                Ok(list) => list.into_iter().map(normalise).collect(),
                Err(err) => {
                    tracing::warn!(path = %path.display(), %err, "忽略损坏的用户预设文件");
                    backup_corrupt(&path);
                    Vec::new()
                }
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(err) => {
                tracing::warn!(path = %path.display(), %err, "读取用户预设文件失败");
                // This includes invalid UTF-8 (InvalidData): the file exists but
                // cannot be decoded, so preserve it before the next save replaces it.
                backup_corrupt(&path);
                Vec::new()
            }
        };
        Self { path, presets }
    }

    /// Load the store at AppPaths::custom_presets_file().
    pub fn open(paths: &AppPaths) -> Self {
        Self::load(paths.custom_presets_file())
    }

    /// File backing this store.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// All presets in file order.
    pub fn presets(&self) -> &[CustomPreset] {
        &self.presets
    }

    /// Look up a preset by id.
    pub fn get(&self, id: &str) -> Option<&CustomPreset> {
        self.presets.iter().find(|p| p.id == id)
    }

    /// True when name is already used by another preset.
    pub fn has_name(&self, name: &str, ignore_id: Option<&str>) -> bool {
        self.presets
            .iter()
            .any(|p| p.name == name && Some(p.id.as_str()) != ignore_id)
    }

    /// Persist the store atomically. Creates the parent directory.
    pub fn save(&self) -> Result<(), PresetError> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| PresetError::Io(e.to_string()))?;
        }
        let json = serde_json::to_string_pretty(&self.presets)
            .map_err(|e| PresetError::Json(e.to_string()))?;
        mm_core::config::write_atomic(&self.path, json.as_bytes())
            .map_err(|e| PresetError::Io(e.to_string()))
    }

    /// Create a preset and persist the store. Rejects duplicate names with
    /// the plugin's message.
    pub fn create(
        &mut self,
        name: impl Into<String>,
        gains: [f32; EQ_BAND_COUNT],
        q_values: [f32; EQ_BAND_COUNT],
        effects: Option<EffectsSettings>,
    ) -> Result<CustomPreset, PresetError> {
        let name = name.into();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(PresetError::InvalidName);
        }
        if self.has_name(trimmed, None) {
            return Err(PresetError::DuplicateName(trimmed.to_string()));
        }
        let preset = CustomPreset::new(trimmed, gains, q_values, effects);
        self.presets.push(preset.clone());
        if let Err(err) = self.save() {
            self.presets.pop();
            return Err(err);
        }
        Ok(preset)
    }

    /// Rename a preset.
    pub fn rename(&mut self, id: &str, new_name: impl Into<String>) -> Result<(), PresetError> {
        let new_name = new_name.into();
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(PresetError::InvalidName);
        }
        if self.has_name(trimmed, Some(id)) {
            return Err(PresetError::DuplicateName(trimmed.to_string()));
        }
        let previous = self
            .presets
            .iter_mut()
            .find(|p| p.id == id)
            .map(|p| {
                let old = p.name.clone();
                p.name = trimmed.to_string();
                old
            })
            .ok_or_else(|| PresetError::NotFound(id.to_string()))?;
        if let Err(err) = self.save() {
            if let Some(p) = self.presets.iter_mut().find(|p| p.id == id) {
                p.name = previous;
            }
            return Err(err);
        }
        Ok(())
    }

    /// Delete a preset by id.
    pub fn delete(&mut self, id: &str) -> Result<CustomPreset, PresetError> {
        let index = self
            .presets
            .iter()
            .position(|p| p.id == id)
            .ok_or_else(|| PresetError::NotFound(id.to_string()))?;
        let removed = self.presets.remove(index);
        if let Err(err) = self.save() {
            self.presets.insert(index, removed);
            return Err(err);
        }
        Ok(removed)
    }

    /// Apply a preset to settings: gains, Q values, effects and preset name.
    pub fn apply(&self, id: &str, eq: &mut EqSettings) -> Result<(), PresetError> {
        let preset = self
            .get(id)
            .ok_or_else(|| PresetError::NotFound(id.to_string()))?;
        eq.gains = sanitize_gains(preset.gains);
        eq.q_values = sanitize_qs(preset.q_values);
        // Same semantics as a factory preset (spec §12.1): every preset starts
        // from the default effect values and switches the bus on only when it
        // carries an effects snapshot; an old preset without one must not keep
        // the previous reverb/delay/shapers audible.
        eq.effects = Some(preset.effects.clone().unwrap_or_default());
        eq.effects_enabled = preset.effects.is_some();
        // `preset` is the stable custom_<id> identifier used by eq.json,
        // share codes and the UI chip highlight (spec §12.2/§13.1).
        eq.preset = preset.id.clone();
        Ok(())
    }
}

/// Keep the unreadable file as `*.json.bak` before a fallback save can erase it.
fn backup_corrupt(path: &Path) {
    let backup = path.with_extension("json.bak");
    if let Err(err) = fs::copy(path, &backup) {
        tracing::warn!(
            path = %backup.display(),
            error = %err,
            "无法备份损坏的用户预设文件"
        );
    }
}

fn normalise(mut preset: CustomPreset) -> CustomPreset {
    preset.gains = sanitize_gains(preset.gains);
    preset.q_values = sanitize_qs(preset.q_values);
    preset
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]
    use super::*;

    fn temp_path(tag: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!("mm-dsp-presets-{}-{tag}.json", std::process::id()));
        let _ = fs::remove_file(&path);
        path
    }

    fn gains(mark: f32) -> [f32; EQ_BAND_COUNT] {
        let mut g = [0.0; EQ_BAND_COUNT];
        g[0] = mark;
        g[30] = -mark;
        g
    }

    #[test]
    fn create_rename_delete_round_trip_through_disk() {
        let path = temp_path("crud");
        {
            let mut store = PresetStore::load(&path);
            let p = store
                .create("我的预设", gains(3.0), [1.4; EQ_BAND_COUNT], None)
                .expect("create");
            assert_eq!(p.name, "我的预设");
            store.rename(&p.id, "新名字").expect("rename");
            store.save().expect("save");
        }
        let mut store = PresetStore::load(&path);
        assert_eq!(store.presets().len(), 1);
        assert_eq!(store.presets()[0].name, "新名字");
        let id = store.presets()[0].id.clone();
        store.delete(&id).expect("delete");
        assert!(store.presets().is_empty());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn duplicate_names_are_rejected_with_the_plugin_message() {
        let path = temp_path("dup");
        let mut store = PresetStore::load(&path);
        store
            .create("低音", gains(1.0), [1.4; EQ_BAND_COUNT], None)
            .expect("first");
        let err = store
            .create("低音", gains(2.0), [1.4; EQ_BAND_COUNT], None)
            .expect_err("duplicate");
        assert_eq!(err, PresetError::DuplicateName("低音".to_string()));
        assert_eq!(err.to_string(), "预设名称\"低音\"已存在，请使用其他名称");
        assert_eq!(store.presets().len(), 1);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn rename_rejects_duplicates_and_unknown_ids() {
        let path = temp_path("rename");
        let mut store = PresetStore::load(&path);
        let a = store
            .create("A", gains(1.0), [1.4; EQ_BAND_COUNT], None)
            .expect("a");
        let b = store
            .create("B", gains(2.0), [1.4; EQ_BAND_COUNT], None)
            .expect("b");
        assert_eq!(
            store.rename(&b.id, "A").expect_err("duplicate"),
            PresetError::DuplicateName("A".to_string())
        );
        assert_eq!(
            store.rename("missing", "C").expect_err("missing"),
            PresetError::NotFound("missing".into())
        );
        store.rename(&a.id, "A").expect("same name allowed");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn apply_sets_gains_q_effects_and_preset_name() {
        let path = temp_path("apply");
        let mut store = PresetStore::load(&path);
        let effects = EffectsSettings {
            bass_boost: 30.0,
            ..EffectsSettings::default()
        };
        let p = store
            .create(
                "自定义",
                gains(4.0),
                [1.4; EQ_BAND_COUNT],
                Some(effects.clone()),
            )
            .expect("create");
        let mut eq = EqSettings::default();
        eq.q_values = [5.0; EQ_BAND_COUNT];
        store.apply(&p.id, &mut eq).expect("apply");
        assert_eq!(eq.gains[0], 4.0);
        assert_eq!(eq.gains[30], -4.0);
        assert_eq!(eq.q_values, [1.4; EQ_BAND_COUNT]);
        assert_eq!(eq.effects, Some(effects));
        assert_eq!(
            eq.preset, p.id,
            "the stable preset id is stored as identity"
        );
        assert!(eq.effects_enabled);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn apply_unknown_id_reports_not_found() {
        let path = temp_path("missing");
        let store = PresetStore::load(&path);
        let mut eq = EqSettings::default();
        assert_eq!(
            store.apply("nope", &mut eq).expect_err("missing"),
            PresetError::NotFound("nope".into())
        );
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn corrupt_file_loads_as_empty_store_and_is_backed_up() {
        let path = temp_path("corrupt");
        fs::write(&path, "{not json").expect("write");
        let store = PresetStore::load(&path);
        assert!(store.presets().is_empty());
        let backup = path.with_extension("json.bak");
        assert_eq!(
            fs::read_to_string(&backup).expect("backup copy"),
            "{not json",
            "the unreadable presets must be preserved before a save can overwrite them"
        );
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&backup);
    }

    #[test]
    fn invalid_utf8_preset_file_is_backed_up_before_a_save() {
        let path = temp_path("utf8");
        let raw = [0xff_u8, 0xfe, 0x00];
        fs::write(&path, raw).expect("write");
        let mut store = PresetStore::load(&path);
        assert!(store.presets().is_empty());
        let backup = path.with_extension("json.bak");
        assert_eq!(fs::read(&backup).expect("backup"), raw);
        store
            .create("新预设", gains(1.0), [1.4; EQ_BAND_COUNT], None)
            .expect("create");
        assert_eq!(fs::read(&backup).expect("backup"), raw);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&backup);
    }

    #[test]
    fn apply_without_effects_resets_effects_and_disables_the_bus() {
        let path = temp_path("no-effects");
        let mut store = PresetStore::load(&path);
        let preset = store
            .create("无音效", gains(1.0), [1.4; EQ_BAND_COUNT], None)
            .expect("create");
        let mut eq = EqSettings::default();
        eq.effects = Some(EffectsSettings {
            bass_boost: 50.0,
            ..EffectsSettings::default()
        });
        eq.effects_enabled = true;
        store.apply(&preset.id, &mut eq).expect("apply");
        assert_eq!(eq.effects, Some(EffectsSettings::default()));
        assert!(!eq.effects_enabled);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn stored_values_are_clamped_on_load() {
        let path = temp_path("clamp");
        let raw = r#"[{"id":"x","name":"n","gains":[99,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],"qValues":[0,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1],"effects":null}]"#;
        fs::write(&path, raw).expect("write");
        let store = PresetStore::load(&path);
        assert_eq!(store.presets()[0].gains[0], GAIN_MAX);
        assert_eq!(store.presets()[0].q_values[0], Q_MIN);
        let _ = fs::remove_file(&path);
    }
}
