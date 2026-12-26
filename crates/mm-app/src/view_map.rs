//! Pure conversions between backend models and `mm-ui` view models (v0.6).

use mm_core::account::SavedAccountInfo;
use mm_library::listening::{DayActivity, ListeningStats, StatRow};
use mm_ui::state::{
    DayActivityView, ImportItemStatus, ImportPreviewItem, ListeningStatsView, SavedAccountSummary,
    StatsRowView,
};

use crate::external::ExternalMatchItem;

pub(crate) fn saved_account_summaries(
    infos: &[SavedAccountInfo],
    active_userid: Option<u64>,
) -> Vec<SavedAccountSummary> {
    infos
        .iter()
        .map(|info| SavedAccountSummary {
            userid: info.userid,
            nickname: info.nickname.clone(),
            avatar: info.avatar.clone(),
            vip_type: info.vip_type,
            is_current: active_userid == Some(info.userid),
            saved_at: info.saved_at,
            last_used_at: info.last_used_at,
        })
        .collect()
}

fn stat_row(row: &StatRow) -> StatsRowView {
    StatsRowView {
        key: row.key.clone(),
        title: row.title.clone(),
        artist: row.artist.clone(),
        album: row.album.clone(),
        played_ms: row.played_ms,
        plays: row.plays,
    }
}

fn day_activity(day: &DayActivity) -> DayActivityView {
    DayActivityView {
        day: day.day.clone(),
        played_ms: day.played_ms,
    }
}

pub(crate) fn listening_stats_view(
    stats: &ListeningStats,
    message: Option<String>,
) -> ListeningStatsView {
    ListeningStatsView {
        total_ms: stats.total_ms,
        total_plays: stats.total_plays,
        top_tracks_7d: stats.top_tracks_7d.iter().map(stat_row).collect(),
        top_tracks_all: stats.top_tracks_all.iter().map(stat_row).collect(),
        top_artists_7d: stats.top_artists_7d.iter().map(stat_row).collect(),
        top_artists_all: stats.top_artists_all.iter().map(stat_row).collect(),
        top_albums_7d: stats.top_albums_7d.iter().map(stat_row).collect(),
        top_albums_all: stats.top_albums_all.iter().map(stat_row).collect(),
        heatmap_35d: stats.heatmap_35d.iter().map(day_activity).collect(),
        clock_24h: stats.clock_24h.to_vec(),
        loading: false,
        message,
    }
}

pub(crate) fn import_preview_item(item: &ExternalMatchItem) -> ImportPreviewItem {
    let (matched_title, matched_artist, status) = match (&item.matched, &item.reason) {
        (Some(remote), _) => (
            Some(remote.title.clone()),
            Some(remote.artist.clone()),
            ImportItemStatus::Matched,
        ),
        (None, reason) => (
            None,
            None,
            ImportItemStatus::Unmatched(reason.clone().unwrap_or_else(|| "未匹配".to_string())),
        ),
    };
    ImportPreviewItem {
        title: item.source.title.clone(),
        artist: item.source.artist.clone(),
        matched_title,
        matched_artist,
        status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mm_core::RemoteTrack;

    #[test]
    fn account_summary_marks_only_active_userid_current() {
        let infos = vec![
            SavedAccountInfo {
                userid: 1,
                nickname: Some("A".into()),
                avatar: None,
                vip_type: 1,
                saved_at: 10,
                last_used_at: 20,
            },
            SavedAccountInfo {
                userid: 2,
                nickname: None,
                avatar: None,
                vip_type: 0,
                saved_at: 11,
                last_used_at: 19,
            },
        ];
        let mapped = saved_account_summaries(&infos, Some(2));
        assert!(!mapped[0].is_current);
        assert!(mapped[1].is_current);
    }

    #[test]
    fn stats_and_import_mappers_preserve_counts_and_reasons() {
        let stats = ListeningStats {
            total_ms: 1_000,
            total_plays: 3,
            top_tracks_7d: vec![StatRow {
                key: "k".into(),
                title: "歌".into(),
                artist: "人".into(),
                album: "专".into(),
                played_ms: 500,
                plays: 2,
            }],
            top_tracks_all: Vec::new(),
            top_artists_7d: Vec::new(),
            top_artists_all: Vec::new(),
            top_albums_7d: Vec::new(),
            top_albums_all: Vec::new(),
            heatmap_35d: vec![DayActivity {
                day: "2026-12-26".into(),
                played_ms: 500,
            }],
            clock_24h: [0; 24],
            generated_at_ms: 1,
        };
        let view = listening_stats_view(&stats, None);
        assert_eq!(view.top_tracks_7d[0].title, "歌");
        assert_eq!(view.heatmap_35d[0].day, "2026-12-26");
        assert_eq!(view.clock_24h.len(), 24);

        let remote = RemoteTrack {
            id: "x".into(),
            title: "匹配曲".into(),
            artist: "歌手".into(),
            album: "专".into(),
            album_id: None,
            duration_ms: 1000,
            cover_url: None,
            qualities: Vec::new(),
        };
        let matched = ExternalMatchItem {
            source: crate::external::ParsedTrackQuery {
                title: "源".into(),
                artist: "原".into(),
                duration_ms: None,
            },
            matched: Some(remote),
            reason: None,
        };
        assert_eq!(
            import_preview_item(&matched).status,
            ImportItemStatus::Matched
        );
        let unmatched = ExternalMatchItem {
            matched: None,
            reason: Some("原因".into()),
            ..matched
        };
        assert_eq!(
            import_preview_item(&unmatched).status,
            ImportItemStatus::Unmatched("原因".into())
        );
    }
}
