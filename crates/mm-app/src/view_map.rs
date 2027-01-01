//! Pure conversions between backend models and `mm-ui` view models (v0.6).

use mm_core::account::SavedAccountInfo;
use mm_library::listening::{DayActivity, ListeningStats, StatRow};
use mm_library::{ScanIssueKind, ScanReport};
use mm_ui::ScanReportView;
use mm_ui::state::{
    DayActivityView, ImportItemStatus, ImportPreviewItem, ListeningStatsView, SavedAccountSummary,
    StatsRowView,
};

use crate::external::ExternalMatchItem;

pub(crate) fn scan_report_view(report: &ScanReport) -> ScanReportView {
    let mut rows = vec![report.summary()];
    rows.extend(scan_report_details(report));
    ScanReportView::new(rows)
}

/// Common body of the interactive report and the headless scan output.
pub(crate) fn scan_report_details(report: &ScanReport) -> Vec<String> {
    let minimum_duration = match report.min_duration_secs {
        0 => "最短时长 未限制".to_owned(),
        seconds => format!("最短时长 {seconds} 秒（曲库设置）"),
    };
    let details = &report.details;
    let categories = [
        (ScanIssueKind::ShortFile, "时长不足", details.short_files),
        (
            ScanIssueKind::UnsupportedFormat,
            "格式不支持",
            details.unsupported_files,
        ),
        (
            ScanIssueKind::ExcludedFormat,
            "扫描设置排除此格式",
            details.excluded_files,
        ),
        (
            ScanIssueKind::UnchangedFile,
            "文件未变更",
            details.unchanged_files,
        ),
        (
            ScanIssueKind::DuplicateFile,
            "重复访问同一路径",
            details.duplicate_files,
        ),
        (
            ScanIssueKind::CueImage,
            "CUE 引用的镜像（跳过整轨入库）",
            details.cue_images,
        ),
        (
            ScanIssueKind::AccessError,
            "文件或目录无法访问",
            details.access_errors,
        ),
        (
            ScanIssueKind::ReadError,
            "音频读取失败",
            details.read_errors,
        ),
        (
            ScanIssueKind::CueParseError,
            "CUE 解析失败",
            details.cue_parse_errors,
        ),
        (
            ScanIssueKind::IndexError,
            "索引写入或清理失败",
            details.index_errors,
        ),
    ];
    let mut rows = vec![minimum_duration];
    if details.short_files > 0 {
        rows.push(
            "如需收录短音频，请在「设置 → 音乐库」调低最短时长后重新扫描。设为 0 可取消限制。"
                .to_owned(),
        );
    }
    if details.access_errors > 0 {
        rows.push(
            "无法访问的路径会保留原记录。请检查目录挂载和读取权限，恢复访问后重新扫描。".to_owned(),
        );
    }
    if details.read_errors > 0 || details.cue_parse_errors > 0 {
        rows.push("请检查音频文件、CUE 内容和镜像路径，修复后重新扫描。".to_owned());
    }
    if details.index_errors > 0 {
        rows.push("请检查曲库数据库的写入权限和剩余磁盘空间，再重新扫描。".to_owned());
    }
    if !report.roots.is_empty() {
        rows.push(String::new());
        rows.push("扫描路径".to_owned());
        rows.extend(
            report
                .roots
                .iter()
                .map(|root| format!("  {}", root.display())),
        );
    }
    for (kind, label, total) in categories.into_iter().filter(|(_, _, total)| *total > 0) {
        let examples = details
            .examples
            .iter()
            .filter(|example| example.kind == kind);
        let shown = examples.clone().count() as u64;
        rows.push(String::new());
        rows.push(if shown < total {
            format!("{label} {total} 项，列出 {shown} 项")
        } else {
            format!("{label} {total} 项")
        });
        rows.extend(
            examples.map(|example| format!("  {} · {}", example.path.display(), example.message)),
        );
    }
    if !report.warnings.is_empty() {
        let total = report.warnings.len();
        let shown = total.min(10);
        rows.push(String::new());
        rows.push(if shown < total {
            format!("警告 {total} 项，列出 {shown} 项")
        } else {
            format!("警告 {total} 项")
        });
        rows.extend(
            report
                .warnings
                .iter()
                .take(shown)
                .map(|warning| format!("  {} · {}", warning.path.display(), warning.message)),
        );
    }
    rows
}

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
    fn scan_details_explain_configured_limits_and_keep_examples_in_their_category() {
        use mm_library::{ScanDetails, ScanIssue};
        let report = ScanReport {
            min_duration_secs: 8,
            details: ScanDetails {
                short_files: 12,
                access_errors: 1,
                examples: vec![
                    ScanIssue {
                        kind: ScanIssueKind::AccessError,
                        path: "private".into(),
                        message: "denied".into(),
                    },
                    ScanIssue {
                        kind: ScanIssueKind::ShortFile,
                        path: "clip.wav".into(),
                        message: "2 秒".into(),
                    },
                ],
                ..Default::default()
            },
            ..Default::default()
        };
        let rows = scan_report_details(&report).join("\n");
        assert!(rows.contains("最短时长 8 秒"));
        assert!(rows.contains("设为 0 可取消限制"));
        assert!(rows.contains("保留原记录"));
        assert!(rows.contains("时长不足 12 项，列出 1 项\n  clip.wav · 2 秒"));
        assert!(rows.contains("无法访问 1 项\n  private · denied"));
        assert!(!rows.contains("CUE"));
        assert_eq!(
            scan_report_details(&ScanReport::default()),
            ["最短时长 未限制"]
        );
    }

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
