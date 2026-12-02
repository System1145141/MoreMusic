//! Restoring and persisting the last session (queue + position + screen).

use std::path::Path;

use mm_core::{AppPaths, Config, SessionState};

/// Load the saved session, if any. Errors are reported but never fatal.
pub fn load(paths: &AppPaths) -> SessionState {
    let file = paths.session_file();
    if !file.exists() {
        return SessionState::default();
    }
    match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => SessionState::default(),
    }
}

/// Persist the session atomically (best effort).
pub fn save(paths: &AppPaths, session: &SessionState) -> std::io::Result<()> {
    let text = serde_json::to_vec_pretty(session)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    mm_core::config::write_atomic(&paths.session_file(), &text)
}

/// Clear the saved session.
#[allow(dead_code)]
pub fn clear(paths: &AppPaths) -> std::io::Result<()> {
    let file = paths.session_file();
    if file.exists() {
        std::fs::remove_file(file)?;
    }
    Ok(())
}

/// Merge CLI overrides into a loaded config.
pub fn apply_overrides(cfg: &mut Config, cli: &crate::cli::Cli) {
    if let Some(theme) = &cli.theme {
        cfg.ui.theme = theme.clone();
    }
    if let Some(device) = &cli.device {
        cfg.audio.device = Some(device.clone());
    }
    if cli.no_mouse {
        cfg.ui.mouse = false;
    }
}

/// Load EQ settings from a plugin-compatible JSON file.
pub fn load_eq(file: &Path) -> Result<mm_core::EqSettings, mm_core::MError> {
    let text = std::fs::read_to_string(file)?;
    serde_json::from_str::<mm_core::EqSettings>(&text)
        .map_err(|e| mm_core::MError::Config(format!("{}: {e}", file.display())))
}

/// Write EQ settings as plugin-compatible JSON.
pub fn save_eq(file: &Path, eq: &mm_core::EqSettings) -> Result<(), mm_core::MError> {
    let text =
        serde_json::to_string_pretty(eq).map_err(|e| mm_core::MError::Config(e.to_string()))?;
    mm_core::config::write_atomic(file, text.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(dir.path());
        paths.ensure().unwrap();
        let s = SessionState {
            queue: vec![1, 2, 3],
            index: 1,
            position_ms: 4200,
            ..Default::default()
        };
        save(&paths, &s).unwrap();
        let back = load(&paths);
        assert_eq!(back.queue, vec![1, 2, 3]);
        assert_eq!(back.position_ms, 4200);
        clear(&paths).unwrap();
        assert!(load(&paths).queue.is_empty());
    }

    #[test]
    fn eq_files_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("eq.json");
        let mut eq = mm_core::EqSettings::default();
        eq.gains[3] = 4.5;
        save_eq(&file, &eq).unwrap();
        let back = load_eq(&file).unwrap();
        assert_eq!(back.gains[3], 4.5);
    }
}
