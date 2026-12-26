//! Pure glue functions for v0.6 App integrations (media sessions, cast, import).

use std::path::PathBuf;
use std::time::Duration;

use mm_core::{PlaybackState, PlayerCommand, Track};
use mm_library::ExternalPlaylistTarget;
use mm_platform::{MediaCommand, MediaPlayback, MediaSnapshot};
use mm_ui::state::ImportConflictPolicy;

pub(crate) fn media_playback_of(state: PlaybackState) -> MediaPlayback {
    match state {
        PlaybackState::Playing | PlaybackState::Buffering => MediaPlayback::Playing,
        PlaybackState::Paused => MediaPlayback::Paused,
        PlaybackState::Stopped => MediaPlayback::Stopped,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn media_snapshot(
    title: &str,
    artist: &str,
    album: &str,
    duration_ms: u64,
    position_ms: u64,
    state: PlaybackState,
    volume: f32,
    muted: bool,
    can_seek: bool,
    cover_path: Option<PathBuf>,
    now_unix_ms: u64,
) -> MediaSnapshot {
    MediaSnapshot {
        title: title.to_string(),
        artist: artist.to_string(),
        album: album.to_string(),
        duration_ms,
        position_ms,
        playback: media_playback_of(state),
        volume: volume.clamp(0.0, 1.0),
        muted,
        can_seek,
        cover_path,
        position_updated_at_ms: if state == PlaybackState::Playing {
            now_unix_ms
        } else {
            0
        },
    }
}

/// Map an OS media command to a player command; `Raise` / `Quit` return `None`
/// and are handled by the App shell.
pub(crate) fn media_command_to_player(command: MediaCommand) -> Option<PlayerCommand> {
    match command {
        MediaCommand::Play => Some(PlayerCommand::Play),
        MediaCommand::Pause => Some(PlayerCommand::Pause),
        MediaCommand::Toggle => Some(PlayerCommand::Toggle),
        MediaCommand::Stop => Some(PlayerCommand::Stop),
        MediaCommand::Next => Some(PlayerCommand::Next),
        MediaCommand::Previous => Some(PlayerCommand::Prev),
        MediaCommand::SeekByMs(delta) => Some(PlayerCommand::SeekBy(delta)),
        MediaCommand::SeekToMs(ms) => Some(PlayerCommand::Seek(Duration::from_millis(ms))),
        MediaCommand::SetVolume(value) => Some(PlayerCommand::SetVolume(value.clamp(0.0, 1.0))),
        MediaCommand::Raise | MediaCommand::Quit => None,
    }
}

/// Resolve the on-disk media file to cast for `track`, without transcoding.
/// Unfinished `.part` downloads and CUE virtual segments are rejected with a
/// clear Chinese explanation so callers can toast and keep local playback.
pub(crate) fn castable_path_for_track(track: &Track) -> Result<PathBuf, String> {
    if track.is_virtual() {
        return Err("CUE 虚拟分轨不支持按段无转码投放，请选择整轨音频文件".to_string());
    }
    let Some(path) = track.playback_path() else {
        return Err("当前曲目没有可投放的本地文件".to_string());
    };
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("part"))
        || !path.is_file()
    {
        return Err("在线曲目尚未完成缓存，暂不能投放；请等缓存完成后再试".to_string());
    }
    if let Err(err) = crate::cast::validate_castable_file(path) {
        return Err(format!("该文件暂不能投放：{err}"));
    }
    Ok(path.to_path_buf())
}

/// Resolve an explicit user choice from the import modal into a concrete DB
/// target, applying the chosen conflict policy against existing playlists.
pub(crate) fn resolve_external_commit_target(
    target_existing_id: Option<i64>,
    playlist_name: &str,
    conflict_policy: ImportConflictPolicy,
    existing: &[(i64, String)],
) -> ExternalPlaylistTarget {
    if let Some(id) = target_existing_id {
        return ExternalPlaylistTarget::Existing(id);
    }
    let base = playlist_name.trim();
    let base = if base.is_empty() {
        "外部歌单导入"
    } else {
        base
    };
    let found = existing
        .iter()
        .find(|(_, name)| name.eq_ignore_ascii_case(base));
    match (found, conflict_policy) {
        (Some((id, _)), ImportConflictPolicy::AppendExisting) => {
            ExternalPlaylistTarget::Existing(*id)
        }
        (Some(_), ImportConflictPolicy::RenameNew) => {
            let mut n = 2usize;
            loop {
                let candidate = format!("{base} ({n})");
                if !existing
                    .iter()
                    .any(|(_, name)| name.eq_ignore_ascii_case(&candidate))
                {
                    return ExternalPlaylistTarget::CreateNamed(candidate);
                }
                n += 1;
            }
        }
        (None, _) => ExternalPlaylistTarget::CreateNamed(base.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_commands_map_to_expected_player_commands() {
        assert!(matches!(
            media_command_to_player(MediaCommand::Previous),
            Some(PlayerCommand::Prev)
        ));
        assert!(matches!(
            media_command_to_player(MediaCommand::SeekToMs(1500)),
            Some(PlayerCommand::Seek(d)) if d == Duration::from_millis(1500)
        ));
        assert!(matches!(
            media_command_to_player(MediaCommand::SetVolume(2.5)),
            Some(PlayerCommand::SetVolume(v)) if (v - 1.0).abs() < f32::EPSILON
        ));
        assert!(media_command_to_player(MediaCommand::Quit).is_none());
        assert!(media_command_to_player(MediaCommand::Raise).is_none());
    }

    #[test]
    fn castable_path_rejects_missing_and_virtual() {
        let missing = Track::local("/definitely/not/here.mp3");
        assert!(castable_path_for_track(&missing).is_err());
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("a.mp3");
        std::fs::write(&real, b"ID3data").unwrap();
        let ok = Track::local(&real);
        assert_eq!(castable_path_for_track(&ok).unwrap(), real);
        let part = dir.path().join("b.part");
        std::fs::write(&part, b"partial").unwrap();
        assert!(castable_path_for_track(&Track::local(&part)).is_err());
        let mut cue = Track::local(&real);
        cue.audio_path = Some(real);
        cue.cue_path = Some(std::path::Path::new("/tmp/a.cue").to_path_buf());
        assert!(castable_path_for_track(&cue).is_err());
    }

    #[test]
    fn commit_target_applies_append_and_rename_policies() {
        let existing = vec![(7, "我的歌单".to_string()), (8, "我的歌单 (2)".to_string())];
        assert_eq!(
            resolve_external_commit_target(
                None,
                "我的歌单",
                ImportConflictPolicy::AppendExisting,
                &existing
            ),
            ExternalPlaylistTarget::Existing(7)
        );
        assert_eq!(
            resolve_external_commit_target(
                None,
                "我的歌单",
                ImportConflictPolicy::RenameNew,
                &existing
            ),
            ExternalPlaylistTarget::CreateNamed("我的歌单 (3)".to_string())
        );
        assert_eq!(
            resolve_external_commit_target(
                Some(8),
                "忽略",
                ImportConflictPolicy::RenameNew,
                &existing
            ),
            ExternalPlaylistTarget::Existing(8)
        );
        assert_eq!(
            resolve_external_commit_target(
                None,
                "  新歌单  ",
                ImportConflictPolicy::RenameNew,
                &existing
            ),
            ExternalPlaylistTarget::CreateNamed("新歌单".to_string())
        );
    }
}
