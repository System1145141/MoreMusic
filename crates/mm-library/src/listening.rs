//! Listening statistics ledger and pure playback tracker (v0.6.0 M6-03).
//!
//! Unlike `history` (capped at [`crate::HISTORY_CAP`]) and `tracks` (pruned
//! when files disappear), the `listening_daily` / `listening_hours` ledger keeps
//! permanent per-day aggregates with text snapshots and no foreign keys. It is
//! account-shared: there is intentionally no account scope column.

use std::collections::HashMap;

use mm_core::{MError, Result, format_duration_ms};
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::library::Library;
use crate::schema;

/// Maximum tick-to-tick wall interval counted as continuous listening; longer
/// gaps (suspend/resume, stalled main thread) are ignored and reset baseline.
pub const MAX_TICK_GAP_MS: u64 = 1_500;

/// Allowance above wall delta for position drift before treating it as a seek.
pub const SEEK_TOLERANCE_MS: u64 = 1_500;

/// Number of days in the heatmap window (today plus previous 34 days).
pub const HEATMAP_DAYS: usize = 35;

/// Number of days in the "7d" top lists (today plus previous 6 days).
pub const TOP_WINDOW_DAYS: i64 = 7;

/// Maximum entries in each top list.
pub const TOP_LIMIT: usize = 10;

/// Milliseconds of listening attributed to one local day and hour bucket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListeningDelta {
    /// Local calendar day `YYYY-MM-DD`.
    pub day: String,
    /// Local hour `0..=23`.
    pub hour: u8,
    /// Stable track identity (e.g. provider hash or local path key).
    pub track_key: String,
    /// Track title snapshot.
    pub title: String,
    /// Artist snapshot.
    pub artist: String,
    /// Album snapshot (may be empty).
    pub album: String,
    /// Audible milliseconds accumulated in this bucket.
    pub played_ms: u64,
    /// Number of qualifying plays counted in this bucket (`0` or `1` from the
    /// tracker, but aggregation sums any non-negative count).
    pub play_count: u32,
}

/// One aggregate row in a top tracks / artists / albums list.
///
/// - Top tracks: `key = track_key`, `title`, `artist`, `album` from snapshots,
///   `plays` = sum of counted plays.
/// - Top artists: grouped by `artist` (`key = title = artist`, `album = ""`),
///   `plays` = sum of counted plays for that artist.
/// - Top albums: grouped by `(artist, album)` so different artists' same-name
///   albums stay separate (`key = "{artist}||{album}"`, `title = album`,
///   `artist = artist`, `album = album`), `plays` = sum of counted plays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatRow {
    /// Group key (see struct docs for its per-list format).
    pub key: String,
    /// Track title, artist name or album name depending on the list.
    pub title: String,
    /// Artist name (track artist for top tracks).
    pub artist: String,
    /// Album name (`""` for top artists and artists without an album).
    pub album: String,
    /// Total audible milliseconds in the window.
    pub played_ms: u64,
    /// Total counted plays in the window.
    pub plays: u64,
}

/// Total listening time on one calendar day (heatmap cell).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DayActivity {
    /// Local calendar day `YYYY-MM-DD`.
    pub day: String,
    /// Total audible milliseconds on that day (`0` when no listening).
    pub played_ms: u64,
}

/// Aggregated listening dashboard snapshot, independent of history/tracks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListeningStats {
    /// All-time audible milliseconds.
    pub total_ms: u64,
    /// All-time counted plays (segments reaching the threshold).
    pub total_plays: u64,
    /// Top tracks over the last 7 local days (including today).
    pub top_tracks_7d: Vec<StatRow>,
    /// Top tracks of all time.
    pub top_tracks_all: Vec<StatRow>,
    /// Top artists over the last 7 local days.
    pub top_artists_7d: Vec<StatRow>,
    /// Top artists of all time.
    pub top_artists_all: Vec<StatRow>,
    /// Top albums over the last 7 local days.
    pub top_albums_7d: Vec<StatRow>,
    /// Top albums of all time.
    pub top_albums_all: Vec<StatRow>,
    /// Exactly 35 entries, oldest to newest, ending on the reference local day,
    /// zero-filled for days with no listening.
    pub heatmap_35d: Vec<DayActivity>,
    /// All-time `played_ms` bucketed by local hour `0..=23`.
    pub clock_24h: [u64; 24],
    /// Unix milliseconds at which this snapshot was computed.
    pub generated_at_ms: i64,
}

/// Howard Hinnant `civil_from_days`: day count since 1970-01-01 -> `(y, m, d)`.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

fn day_string_from_number(day_num: i64) -> String {
    let (y, m, d) = civil_from_days(day_num);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Local day count (days since 1970-01-01 in the caller's timezone) for `now_ms`.
pub fn local_day_number(now_ms: i64, tz_offset_secs: i32) -> i64 {
    let shifted = now_ms.saturating_add(i64::from(tz_offset_secs) * 1_000);
    shifted.div_euclid(86_400_000)
}

/// Format the local calendar day (`YYYY-MM-DD`) containing `now_ms` shifted by
/// `tz_offset_secs`.
pub fn local_day_string(now_ms: i64, tz_offset_secs: i32) -> String {
    day_string_from_number(local_day_number(now_ms, tz_offset_secs))
}

/// Local hour (`0..=23`) of `now_ms` shifted by `tz_offset_secs`.
pub fn local_hour(now_ms: i64, tz_offset_secs: i32) -> u8 {
    let shifted = now_ms.saturating_add(i64::from(tz_offset_secs) * 1_000);
    (shifted.rem_euclid(86_400_000) / 3_600_000) as u8
}

/// Inclusive first day of the 7-day window (`today - 6`, `YYYY-MM-DD`).
pub fn window_7d_start(now_ms: i64, tz_offset_secs: i32) -> String {
    day_string_from_number(local_day_number(now_ms, tz_offset_secs) - (TOP_WINDOW_DAYS - 1))
}

/// Split wall-clock interval `[start_ms, end_ms)` into `(day, hour, played_ms)`
/// pieces at local hour boundaries (handles hour and midnight crossings).
pub fn split_listening_delta(
    start_ms: i64,
    end_ms: i64,
    tz_offset_secs: i32,
) -> Vec<(String, u8, u64)> {
    let mut out = Vec::new();
    if end_ms <= start_ms {
        return out;
    }
    let offset_ms = i64::from(tz_offset_secs) * 1_000;
    let start = start_ms.saturating_add(offset_ms);
    let end = end_ms.saturating_add(offset_ms);
    let mut cursor = start;
    while cursor < end {
        let hour_start = cursor.div_euclid(3_600_000) * 3_600_000;
        let next_boundary = hour_start.saturating_add(3_600_000);
        let seg_end = end.min(next_boundary);
        let ms = (seg_end - cursor) as u64;
        if ms > 0 {
            let day_num = cursor.div_euclid(86_400_000);
            let hour = (cursor.rem_euclid(86_400_000) / 3_600_000) as u8;
            out.push((day_string_from_number(day_num), hour, ms));
        }
        cursor = seg_end;
    }
    out
}

struct LastSample {
    now_ms: i64,
    position_ms: u64,
    is_playing: bool,
    is_stalled: bool,
    track_key: Option<String>,
}

#[derive(Default)]
struct PendingBucket {
    day: String,
    hour: u8,
    played_ms: u64,
    play_count: u32,
}

struct TrackSession {
    track_key: String,
    title: String,
    artist: String,
    album: String,
    total_played_ms: u64,
    play_counted: bool,
    pending: Vec<PendingBucket>,
}

/// Pure listening-time accumulator that lives in App and turns player ticks
/// into [`ListeningDelta`] batches suitable for [`Library::record_listening`].
///
/// Rules:
/// - Only the wall time between two consecutive ticks counts when both ticks
///   are `is_playing && !is_stalled` on the same `Some(track_key)`.
/// - Intervals longer than [`MAX_TICK_GAP_MS`] (suspend/resume jumps) or with
///   non-monotonic position / position jumps larger than `wall_delta +
///   SEEK_TOLERANCE_MS` (seek/scrub) are skipped and reset the tick baseline.
/// - Audible milliseconds still accumulate on track sessions that never reach
///   `count_threshold_ms`; they are emitted with `play_count: 0` on flush.
/// - A session's `play_count: 1` is emitted at most once: on the interval that
///   first brings cumulative audible time to `count_threshold_ms`. Pause and
///   resume of the same track continue the same session and never re-count the
///   play; changing `track_key` (or passing `None`) ends the session.
/// - Deltas are consolidated to one entry per `(day, hour)` on flush.
pub struct ListeningTracker {
    tz_offset_secs: i32,
    count_threshold_ms: u64,
    max_tick_gap_ms: u64,
    last: Option<LastSample>,
    session: Option<TrackSession>,
}

impl ListeningTracker {
    /// Create a tracker for local timezone offset `tz_offset_secs` and a play
    /// threshold (e.g. `30_000` ms).
    pub fn new(tz_offset_secs: i32, count_threshold_ms: u64) -> Self {
        Self {
            tz_offset_secs,
            count_threshold_ms,
            max_tick_gap_ms: MAX_TICK_GAP_MS,
            last: None,
            session: None,
        }
    }

    /// Override the maximum tick-to-tick wall gap counted (mainly for tests or
    /// callers on a slower tick cadence).
    pub fn with_max_tick_gap_ms(mut self, max_tick_gap_ms: u64) -> Self {
        self.max_tick_gap_ms = max_tick_gap_ms.max(1);
        self
    }

    /// Feed one player sample and return any accumulated deltas to persist.
    ///
    /// Call on every player tick (e.g. once per second). Flushed deltas are
    /// returned when playback pauses, stalls, switches track or stops, and
    /// otherwise remain buffered inside the tracker until [`Self::flush`] or a
    /// later flush trigger. `duration_ms` is accepted for caller convenience;
    /// qualification uses `count_threshold_ms` only.
    #[allow(clippy::too_many_arguments)]
    pub fn on_sample(
        &mut self,
        now_ms: i64,
        position_ms: u64,
        is_playing: bool,
        is_stalled: bool,
        track_key: Option<&str>,
        title: &str,
        artist: &str,
        album: &str,
        _duration_ms: u64,
    ) -> Vec<ListeningDelta> {
        let mut out = Vec::new();

        let prev_track = self.last.as_ref().and_then(|l| l.track_key.as_deref());
        let track_changed = prev_track != track_key;
        if track_changed {
            out.extend(self.flush_pending());
            self.session = None;
        }

        if let Some(prev) = self.last.as_ref()
            && !track_changed
            && prev.is_playing
            && !prev.is_stalled
            && is_playing
            && !is_stalled
            && track_key.is_some()
            && now_ms > prev.now_ms
        {
            let wall_delta = (now_ms - prev.now_ms) as u64;
            if wall_delta <= self.max_tick_gap_ms && position_ms >= prev.position_ms {
                let pos_delta = position_ms - prev.position_ms;
                if pos_delta <= wall_delta.saturating_add(SEEK_TOLERANCE_MS) {
                    self.accumulate(
                        prev.now_ms,
                        now_ms,
                        track_key.unwrap_or_default(),
                        title,
                        artist,
                        album,
                    );
                }
            }
        }

        // Keep a fresh baseline only while a track exists; idle/no-track time
        // between songs is never bridged by the next tick.
        self.last = track_key.map(|key| LastSample {
            now_ms,
            position_ms,
            is_playing,
            is_stalled,
            track_key: Some(key.to_string()),
        });

        if !is_playing || is_stalled || track_key.is_none() {
            out.extend(self.flush_pending());
            if track_key.is_none() {
                self.session = None;
            }
        }

        out
    }

    /// Flush any buffered (unflushed) audible time for the current session.
    ///
    /// Keeps session cumulative time and `play_counted` state intact so a later
    /// resume of the same track continues the same session. Call on shutdown.
    pub fn flush(&mut self) -> Vec<ListeningDelta> {
        self.flush_pending()
    }

    fn accumulate(
        &mut self,
        start_ms: i64,
        end_ms: i64,
        track_key: &str,
        title: &str,
        artist: &str,
        album: &str,
    ) {
        let parts = split_listening_delta(start_ms, end_ms, self.tz_offset_secs);
        let session = self.session.get_or_insert_with(|| TrackSession {
            track_key: track_key.to_string(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            total_played_ms: 0,
            play_counted: false,
            pending: Vec::new(),
        });
        if !title.is_empty() {
            session.title = title.to_string();
        }
        if !artist.is_empty() {
            session.artist = artist.to_string();
        }
        if !album.is_empty() {
            session.album = album.to_string();
        }

        for (day, hour, ms) in parts {
            let mut play_count = 0u32;
            let before = session.total_played_ms;
            let after = before.saturating_add(ms);
            if !session.play_counted
                && before < self.count_threshold_ms
                && after >= self.count_threshold_ms
            {
                session.play_counted = true;
                play_count = 1;
            }
            session.total_played_ms = after;

            if let Some(bucket) = session
                .pending
                .iter_mut()
                .find(|b| b.day == day && b.hour == hour)
            {
                bucket.played_ms += ms;
                bucket.play_count += play_count;
            } else {
                session.pending.push(PendingBucket {
                    day,
                    hour,
                    played_ms: ms,
                    play_count,
                });
            }
        }
    }

    fn flush_pending(&mut self) -> Vec<ListeningDelta> {
        let Some(session) = self.session.as_mut() else {
            return Vec::new();
        };
        if session.pending.is_empty() {
            return Vec::new();
        }
        let pending = std::mem::take(&mut session.pending);
        pending
            .into_iter()
            .filter(|b| b.played_ms > 0 || b.play_count > 0)
            .map(|b| ListeningDelta {
                day: b.day,
                hour: b.hour,
                track_key: session.track_key.clone(),
                title: session.title.clone(),
                artist: session.artist.clone(),
                album: session.album.clone(),
                played_ms: b.played_ms,
                play_count: b.play_count,
            })
            .collect()
    }
}

impl Library {
    /// Upsert listening deltas into `listening_daily` and `listening_hours` in
    /// one transaction. Rows with `hour >= 24` or empty `track_key` are skipped.
    pub fn record_listening(&mut self, deltas: &[ListeningDelta]) -> Result<()> {
        if deltas.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction().map_err(schema::db)?;
        for delta in deltas {
            if delta.hour >= 24 || delta.track_key.is_empty() {
                continue;
            }
            tx.execute(
                "INSERT INTO listening_daily (day, track_key, title, artist, album, played_ms, plays) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                 ON CONFLICT (day, track_key) DO UPDATE SET \
                     played_ms = played_ms + excluded.played_ms, \
                     plays = plays + excluded.plays, \
                     title = CASE WHEN excluded.title <> '' THEN excluded.title ELSE listening_daily.title END, \
                     artist = CASE WHEN excluded.artist <> '' THEN excluded.artist ELSE listening_daily.artist END, \
                     album = CASE WHEN excluded.album <> '' THEN excluded.album ELSE listening_daily.album END",
                params![
                    delta.day,
                    delta.track_key,
                    delta.title,
                    delta.artist,
                    delta.album,
                    delta.played_ms as i64,
                    delta.play_count as i64,
                ],
            )
            .map_err(schema::db)?;
            tx.execute(
                "INSERT INTO listening_hours (day, hour, played_ms) VALUES (?1, ?2, ?3) \
                 ON CONFLICT (day, hour) DO UPDATE SET played_ms = played_ms + excluded.played_ms",
                params![delta.day, delta.hour, delta.played_ms as i64],
            )
            .map_err(schema::db)?;
        }
        tx.commit().map_err(schema::db)?;
        Ok(())
    }

    /// Aggregate listening statistics directly from the ledger tables.
    ///
    /// `now_ms` is Unix epoch milliseconds and `tz_offset_secs` is the local
    /// UTC offset (e.g. `8 * 3600` for UTC+8). The 24-hour clock sums all-time
    /// hours (`SUM(played_ms) GROUP BY hour` over `listening_hours`).
    pub fn listening_stats(&self, now_ms: i64, tz_offset_secs: i32) -> Result<ListeningStats> {
        let day_num = local_day_number(now_ms, tz_offset_secs);
        let today = day_string_from_number(day_num);
        let cutoff_7d = day_string_from_number(day_num - (TOP_WINDOW_DAYS - 1));

        let total_ms: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(SUM(played_ms), 0) FROM listening_daily",
                [],
                |r| r.get(0),
            )
            .map_err(schema::db)?;
        let total_plays: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(SUM(plays), 0) FROM listening_daily",
                [],
                |r| r.get(0),
            )
            .map_err(schema::db)?;

        let top_tracks_7d = self.top_tracks(Some((&cutoff_7d, &today)))?;
        let top_tracks_all = self.top_tracks(None)?;
        let top_artists_7d = self.top_artists(Some((&cutoff_7d, &today)))?;
        let top_artists_all = self.top_artists(None)?;
        let top_albums_7d = self.top_albums(Some((&cutoff_7d, &today)))?;
        let top_albums_all = self.top_albums(None)?;

        let first_day = day_string_from_number(day_num - (HEATMAP_DAYS as i64 - 1));
        let mut by_day: HashMap<String, u64> = HashMap::new();
        {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT day, SUM(played_ms) FROM listening_daily \
                     WHERE day >= ?1 AND day <= ?2 GROUP BY day",
                )
                .map_err(schema::db)?;
            let rows = stmt
                .query_map(params![first_day, today], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })
                .map_err(schema::db)?;
            for row in rows {
                let (day, sum) = row.map_err(schema::db)?;
                by_day.insert(day, u64::try_from(sum).unwrap_or(0));
            }
        }
        let heatmap_35d = (0..HEATMAP_DAYS)
            .map(|i| {
                let day = day_string_from_number(day_num - (HEATMAP_DAYS as i64 - 1 - i as i64));
                let played_ms = by_day.get(&day).copied().unwrap_or(0);
                DayActivity { day, played_ms }
            })
            .collect();

        let mut clock_24h = [0u64; 24];
        {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT hour, SUM(played_ms) FROM listening_hours \
                     WHERE hour >= 0 AND hour < 24 GROUP BY hour",
                )
                .map_err(schema::db)?;
            let rows = stmt
                .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
                .map_err(schema::db)?;
            for row in rows {
                let (hour, sum) = row.map_err(schema::db)?;
                if (0..24).contains(&hour) {
                    clock_24h[hour as usize] = u64::try_from(sum).unwrap_or(0);
                }
            }
        }

        Ok(ListeningStats {
            total_ms: u64::try_from(total_ms).unwrap_or(0),
            total_plays: u64::try_from(total_plays).unwrap_or(0),
            top_tracks_7d,
            top_tracks_all,
            top_artists_7d,
            top_artists_all,
            top_albums_7d,
            top_albums_all,
            heatmap_35d,
            clock_24h,
            generated_at_ms: now_ms,
        })
    }

    fn top_tracks(&self, window: Option<(&str, &str)>) -> Result<Vec<StatRow>> {
        let (sql, bounded): (&str, bool) = match window {
            Some(_) => (
                "SELECT track_key, MAX(title), MAX(artist), MAX(album), SUM(played_ms), SUM(plays) \
                 FROM listening_daily WHERE day >= ?1 AND day <= ?2 \
                 GROUP BY track_key ORDER BY SUM(played_ms) DESC, track_key ASC LIMIT ?3",
                true,
            ),
            None => (
                "SELECT track_key, MAX(title), MAX(artist), MAX(album), SUM(played_ms), SUM(plays) \
                 FROM listening_daily GROUP BY track_key \
                 ORDER BY SUM(played_ms) DESC, track_key ASC LIMIT ?1",
                false,
            ),
        };
        let map = |row: &rusqlite::Row<'_>| -> rusqlite::Result<StatRow> {
            Ok(StatRow {
                key: row.get(0)?,
                title: row.get(1)?,
                artist: row.get(2)?,
                album: row.get(3)?,
                played_ms: u64::try_from(row.get::<_, i64>(4)?).unwrap_or(0),
                plays: u64::try_from(row.get::<_, i64>(5)?).unwrap_or(0),
            })
        };
        let mut stmt = self.conn.prepare(sql).map_err(schema::db)?;
        let rows = if bounded {
            let (from, to) = window.unwrap_or_default();
            stmt.query_map(params![from, to, TOP_LIMIT as i64], map)
                .map_err(schema::db)?
        } else {
            stmt.query_map(params![TOP_LIMIT as i64], map)
                .map_err(schema::db)?
        };
        collect_rows(rows)
    }

    fn top_artists(&self, window: Option<(&str, &str)>) -> Result<Vec<StatRow>> {
        let (sql, bounded) = match window {
            Some(_) => (
                "SELECT artist, SUM(played_ms), SUM(plays) FROM listening_daily \
                 WHERE artist <> '' AND day >= ?1 AND day <= ?2 \
                 GROUP BY artist ORDER BY SUM(played_ms) DESC, artist ASC LIMIT ?3",
                true,
            ),
            None => (
                "SELECT artist, SUM(played_ms), SUM(plays) FROM listening_daily \
                 WHERE artist <> '' GROUP BY artist \
                 ORDER BY SUM(played_ms) DESC, artist ASC LIMIT ?1",
                false,
            ),
        };
        let map = |row: &rusqlite::Row<'_>| -> rusqlite::Result<StatRow> {
            let artist: String = row.get(0)?;
            Ok(StatRow {
                key: artist.clone(),
                title: artist.clone(),
                artist,
                album: String::new(),
                played_ms: u64::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
                plays: u64::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
            })
        };
        let mut stmt = self.conn.prepare(sql).map_err(schema::db)?;
        let rows = if bounded {
            let (from, to) = window.unwrap_or_default();
            stmt.query_map(params![from, to, TOP_LIMIT as i64], map)
                .map_err(schema::db)?
        } else {
            stmt.query_map(params![TOP_LIMIT as i64], map)
                .map_err(schema::db)?
        };
        collect_rows(rows)
    }

    fn top_albums(&self, window: Option<(&str, &str)>) -> Result<Vec<StatRow>> {
        let (sql, bounded) = match window {
            Some(_) => (
                "SELECT artist, album, SUM(played_ms), SUM(plays) FROM listening_daily \
                 WHERE album <> '' AND day >= ?1 AND day <= ?2 \
                 GROUP BY artist, album ORDER BY SUM(played_ms) DESC, artist ASC, album ASC LIMIT ?3",
                true,
            ),
            None => (
                "SELECT artist, album, SUM(played_ms), SUM(plays) FROM listening_daily \
                 WHERE album <> '' GROUP BY artist, album \
                 ORDER BY SUM(played_ms) DESC, artist ASC, album ASC LIMIT ?1",
                false,
            ),
        };
        let map = |row: &rusqlite::Row<'_>| -> rusqlite::Result<StatRow> {
            let artist: String = row.get(0)?;
            let album: String = row.get(1)?;
            Ok(StatRow {
                key: format!("{artist}||{album}"),
                title: album.clone(),
                artist,
                album,
                played_ms: u64::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
                plays: u64::try_from(row.get::<_, i64>(3)?).unwrap_or(0),
            })
        };
        let mut stmt = self.conn.prepare(sql).map_err(schema::db)?;
        let rows = if bounded {
            let (from, to) = window.unwrap_or_default();
            stmt.query_map(params![from, to, TOP_LIMIT as i64], map)
                .map_err(schema::db)?
        } else {
            stmt.query_map(params![TOP_LIMIT as i64], map)
                .map_err(schema::db)?
        };
        collect_rows(rows)
    }
}

fn collect_rows<F>(rows: rusqlite::MappedRows<'_, F>) -> Result<Vec<StatRow>>
where
    F: FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<StatRow>,
{
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(schema::db)?);
    }
    Ok(out)
}

/// Render a human-readable UTF-8 summary of listening statistics (totals,
/// 7d/all top lists, 35-day heatmap and 24-hour clock).
pub fn listening_stats_text(stats: &ListeningStats) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "听歌统计（总计 {}，计次播放 {} 次）\n",
        format_duration_ms(stats.total_ms),
        stats.total_plays
    ));
    let sections = [
        ("近7天单曲 TOP", &stats.top_tracks_7d),
        ("全部单曲 TOP", &stats.top_tracks_all),
        ("近7天歌手 TOP", &stats.top_artists_7d),
        ("全部歌手 TOP", &stats.top_artists_all),
        ("近7天专辑 TOP", &stats.top_albums_7d),
        ("全部专辑 TOP", &stats.top_albums_all),
    ];
    for (label, rows) in sections {
        out.push_str(&format!("\n{label}:\n"));
        if rows.is_empty() {
            out.push_str("  （暂无记录）\n");
        }
        for (idx, row) in rows.iter().enumerate() {
            out.push_str(&format!(
                "  {}. {} — {} [{}] ({} 次)\n",
                idx + 1,
                row.title,
                row.artist,
                format_duration_ms(row.played_ms),
                row.plays
            ));
        }
    }
    out.push_str("\n近 35 天活跃热力:\n");
    for activity in &stats.heatmap_35d {
        out.push_str(&format!(
            "  {}  {}\n",
            activity.day,
            format_duration_ms(activity.played_ms)
        ));
    }
    out.push_str("\n24 小时分布:\n");
    for (hour, ms) in stats.clock_24h.iter().enumerate() {
        out.push_str(&format!("  {hour:02}时  {}\n", format_duration_ms(*ms)));
    }
    out
}

/// Serialize listening statistics to pretty UTF-8 JSON.
pub fn listening_stats_json(stats: &ListeningStats) -> Result<String> {
    serde_json::to_string_pretty(stats)
        .map_err(|err| MError::other(format!("listening stats json failed: {err}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::civil_from_ms;

    #[test]
    fn civil_dates_match_known_instants_including_leap_days() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(day_string_from_number(0), "1970-01-01");
        let leap_day_num = 1_709_212_800_000i64 / 86_400_000; // 2024-02-29T00:00:00Z
        assert_eq!(day_string_from_number(leap_day_num), "2024-02-29");
        // Cross-check against crate::time::civil_from_ms for a range of days.
        for days in [-20_000i64, -1, 0, leap_day_num, 20_454, 25_000] {
            let (y, m, d, ..) = civil_from_ms(days * 86_400_000);
            assert_eq!(civil_from_days(days), (y, m, d));
        }
    }

    #[test]
    fn local_day_hour_and_windows_respect_timezone_offset() {
        // 2024-01-02T16:30:00Z -> UTC+8 is 2024-01-03 00:30 local.
        let ms = 1_704_213_000_000i64;
        assert_eq!(local_day_string(ms, 0), "2024-01-02");
        assert_eq!(local_day_string(ms, 8 * 3600), "2024-01-03");
        assert_eq!(local_hour(ms, 8 * 3600), 0);
        assert_eq!(local_day_string(ms, -9 * 3600), "2024-01-02");
        assert_eq!(local_hour(ms, -9 * 3600), 7);
        assert_eq!(window_7d_start(ms, 8 * 3600), "2023-12-28");
    }

    #[test]
    fn split_interval_across_hour_and_midnight() {
        // 2024-01-01 10:59:50 UTC -> 11:00:10 UTC.
        let base = 1_704_088_800_000i64; // check via local_day_string/local_hour below
        let base = base - base.rem_euclid(86_400_000) + 10 * 3_600_000 + 59 * 60_000 + 50_000;
        let parts = split_listening_delta(base, base + 20_000, 0);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].2, 10_000);
        assert_eq!(parts[1].2, 10_000);
        assert_eq!(parts[0].1, 10);
        assert_eq!(parts[1].1, 11);
        assert_eq!(parts[0].0, parts[1].0);

        // 23:59:55 -> 00:00:05 next day.
        let day_ms = base - base.rem_euclid(86_400_000);
        let s = day_ms + 23 * 3_600_000 + 59 * 60_000 + 55_000;
        let cross_midnight = split_listening_delta(s, s + 10_000, 0);
        assert_eq!(cross_midnight.len(), 2);
        assert_eq!(cross_midnight[0].1, 23);
        assert_eq!(cross_midnight[1].1, 0);
        assert_eq!(cross_midnight[0].2, 5_000);
        assert_eq!(cross_midnight[1].2, 5_000);
        assert_ne!(cross_midnight[0].0, cross_midnight[1].0);

        assert!(split_listening_delta(100, 100, 0).is_empty());
        assert!(split_listening_delta(200, 100, 0).is_empty());
    }

    fn feed(
        tracker: &mut ListeningTracker,
        start_ms: i64,
        ticks: u32,
        step_ms: u64,
        key: &str,
    ) -> Vec<ListeningDelta> {
        let mut out = Vec::new();
        for i in 0..ticks {
            out.extend(tracker.on_sample(
                start_ms + i as i64 * step_ms as i64,
                i as u64 * step_ms,
                true,
                false,
                Some(key),
                &format!("Title {key}"),
                "Artist",
                "Album",
                600_000,
            ));
        }
        out
    }

    #[test]
    fn tracker_counts_audible_time_and_play_once_across_flushes() {
        let mut tracker = ListeningTracker::new(0, 10_000);
        // 11 playing ticks (k = 0..=10) -> 10 intervals of 1000 ms = 10_000 ms audible,
        // crossing the 10_000 ms threshold inside continuous playback.
        let mut emitted = feed(&mut tracker, 1_000_000, 11, 1_000, "A");
        assert!(
            emitted.is_empty(),
            "nothing flushed while playing continuously"
        );

        // Pause flushes 10_000 ms with play_count = 1.
        let flushed = tracker.on_sample(
            1_011_000,
            11_000,
            false,
            false,
            Some("A"),
            "Title A",
            "Artist",
            "Album",
            600_000,
        );
        emitted.extend(flushed);
        assert_eq!(emitted.iter().map(|d| d.played_ms).sum::<u64>(), 10_000);
        assert_eq!(emitted.iter().map(|d| d.play_count).sum::<u32>(), 1);

        // Resume from 10_000 (baseline tick at t=1_020_000, then two advancing ticks).
        tracker.on_sample(
            1_020_000,
            10_000,
            true,
            false,
            Some("A"),
            "Title A",
            "Artist",
            "Album",
            600_000,
        );
        tracker.on_sample(
            1_021_000,
            11_000,
            true,
            false,
            Some("A"),
            "Title A",
            "Artist",
            "Album",
            600_000,
        );
        tracker.on_sample(
            1_022_000,
            12_000,
            true,
            false,
            Some("A"),
            "Title A",
            "Artist",
            "Album",
            600_000,
        );
        let resumed_flush = tracker.on_sample(
            1_023_000,
            13_000,
            false,
            false,
            Some("A"),
            "Title A",
            "Artist",
            "Album",
            600_000,
        );
        assert_eq!(
            resumed_flush.iter().map(|d| d.played_ms).sum::<u64>(),
            2_000
        );
        assert_eq!(
            resumed_flush.iter().map(|d| d.play_count).sum::<u32>(),
            0,
            "no second play in same session"
        );
    }

    #[test]
    fn tracker_excludes_pause_stall_seek_and_suspend_gaps() {
        let mut tracker = ListeningTracker::new(0, 30_000);
        feed(&mut tracker, 1_000_000, 3, 1_000, "A"); // 2 intervals = 2000ms
        // Seek forward by 30s: wall 1000ms, pos jumped 30000ms -> excluded.
        tracker.on_sample(
            1_003_000,
            32_000,
            true,
            false,
            Some("A"),
            "T",
            "Ar",
            "Al",
            600_000,
        );
        // Next tick 1000ms advances normally -> counted.
        tracker.on_sample(
            1_004_000,
            33_000,
            true,
            false,
            Some("A"),
            "T",
            "Ar",
            "Al",
            600_000,
        );
        // Stalled tick: interval before it not counted, plus flush.
        let mut flushed = tracker.on_sample(
            1_005_000,
            33_200,
            true,
            true,
            Some("A"),
            "T",
            "Ar",
            "Al",
            600_000,
        );
        // Resume from stall for 1000ms then suspend jump (10s later) then stop.
        tracker.on_sample(
            1_006_000,
            34_200,
            true,
            false,
            Some("A"),
            "T",
            "Ar",
            "Al",
            600_000,
        );
        tracker.on_sample(
            1_016_000,
            44_200,
            true,
            false,
            Some("A"),
            "T",
            "Ar",
            "Al",
            600_000,
        );
        flushed.extend(tracker.on_sample(
            1_017_000,
            45_200,
            false,
            false,
            Some("A"),
            "T",
            "Ar",
            "Al",
            600_000,
        ));

        let ms: u64 = flushed.iter().map(|d| d.played_ms).sum();
        assert_eq!(
            ms,
            2_000 + 1_000,
            "only pre-seek 2s and post-stall 1s counted"
        );
        assert_eq!(flushed.iter().map(|d| d.play_count).sum::<u32>(), 0);

        // Switching track flushes old session and starts fresh session for B.
        feed(&mut tracker, 2_000_000, 3, 1_000, "A");
        let switch = tracker.on_sample(
            2_002_000,
            2_000,
            true,
            false,
            Some("B"),
            "B",
            "Ar",
            "Al",
            600_000,
        );
        assert!(switch.iter().all(|d| d.track_key == "A"));
        assert_eq!(switch.iter().map(|d| d.played_ms).sum::<u64>(), 2_000);
        // None track (player empty) drops baseline cleanly.
        tracker.on_sample(2_003_000, 0, false, false, None, "", "", "", 0);
        assert!(
            tracker
                .on_sample(
                    2_004_000,
                    0,
                    true,
                    false,
                    Some("B"),
                    "B",
                    "Ar",
                    "Al",
                    600_000
                )
                .is_empty()
        );
    }

    #[test]
    fn tracker_buckets_hour_crossing_into_separate_deltas() {
        // 2024-01-01 23:59:59.5 UTC (tz = 0).
        let start = 1_704_153_599_500i64;
        assert_eq!(local_hour(start, 0), 23);
        let mut tracker = ListeningTracker::new(0, 100_000);
        tracker.on_sample(start, 0, true, false, Some("K"), "K", "Ar", "Al", 600_000);
        tracker.on_sample(
            start + 1_000,
            1_000,
            true,
            false,
            Some("K"),
            "K",
            "Ar",
            "Al",
            600_000,
        );
        let deltas = tracker.flush();
        assert_eq!(deltas.len(), 2);
        assert_eq!(deltas[0].hour, 23);
        assert_eq!(deltas[1].hour, 0);
        assert_eq!(deltas[0].played_ms, 500);
        assert_eq!(deltas[1].played_ms, 500);
        assert_ne!(deltas[0].day, deltas[1].day);
    }
}
