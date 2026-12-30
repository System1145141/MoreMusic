//! Query types, row mapping and SQL fragment builders for the library.
//!
//! Everything here is pure: no I/O and no connection state, so the filters and the
//! ordering can be unit tested in isolation.

use std::path::PathBuf;

use mm_core::{SortKey, SourceKind, Track, TrackId};
use rusqlite::Row;
use rusqlite::types::Value;

/// One browse/search request against the local library.
///
/// Filters combine with AND; `text` matches any of title, artist, album and
/// album artist. `limit`/None means "everything".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackQuery {
    /// Free text matched case-insensitively against title/artist/album.
    pub text: Option<String>,
    /// Exact (case-insensitive) album name.
    pub album: Option<String>,
    /// Exact (case-insensitive) artist, matching artist or album artist.
    pub artist: Option<String>,
    /// Restrict to one playlist id.
    pub playlist: Option<i64>,
    /// Only tracks in the favorites list.
    pub favorites_only: bool,
    /// Primary sort column.
    pub sort: SortKey,
    /// Reverse the sort.
    pub descending: bool,
    /// Maximum rows, `None` for all.
    pub limit: Option<usize>,
    /// Rows to skip.
    pub offset: usize,
}

impl TrackQuery {
    /// An unfiltered query sorted by title.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the free-text filter.
    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.text = Some(text.into());
        self
    }

    /// Restrict to an album.
    pub fn album(mut self, album: impl Into<String>) -> Self {
        self.album = Some(album.into());
        self
    }

    /// Restrict to an artist.
    pub fn artist(mut self, artist: impl Into<String>) -> Self {
        self.artist = Some(artist.into());
        self
    }

    /// Restrict to a playlist.
    pub fn playlist(mut self, id: i64) -> Self {
        self.playlist = Some(id);
        self
    }

    /// Only favorites.
    pub fn favorites(mut self) -> Self {
        self.favorites_only = true;
        self
    }

    /// Choose the sort column.
    pub fn sort(mut self, sort: SortKey) -> Self {
        self.sort = sort;
        self
    }

    /// Reverse the order.
    pub fn descending(mut self, descending: bool) -> Self {
        self.descending = descending;
        self
    }

    /// Cap the result count.
    pub fn take(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Skip the first `offset` rows.
    pub fn skip(mut self, offset: usize) -> Self {
        self.offset = offset;
        self
    }
}

/// A row of the album browser.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlbumEntry {
    /// Row id in `albums`.
    pub id: i64,
    /// Album name.
    pub name: String,
    /// Album artist (may be empty for compilations).
    pub artist: String,
    /// Release year, when tagged.
    pub year: Option<i32>,
    /// Cached cover path, when the scanner extracted one.
    pub cover: Option<PathBuf>,
    /// Number of indexed tracks in this album.
    pub track_count: u64,
    /// Summed track duration.
    pub duration_ms: u64,
}

/// A row of the artist browser.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArtistEntry {
    /// Row id in `artists`.
    pub id: i64,
    /// Artist name.
    pub name: String,
    /// Number of indexed tracks.
    pub track_count: u64,
    /// Number of distinct albums.
    pub album_count: u64,
}

/// One play-history row joined with its track.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryEntry {
    /// The track that was played.
    pub track: Track,
    /// Unix milliseconds of the play.
    pub played_at: i64,
}

/// One completed (or in-flight) scan record.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanRecord {
    /// Row id in `scans`.
    pub id: i64,
    /// Root directory that was scanned.
    pub root: PathBuf,
    /// Start time (Unix milliseconds).
    pub started_at: i64,
    /// Finish time, `None` while running.
    pub finished_at: Option<i64>,
    /// Files visited.
    pub files_seen: u64,
    /// Files indexed.
    pub files_indexed: u64,
    /// Files that failed.
    pub errors: u64,
}

/// Library-wide counters for the home screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryStats {
    /// Tracks indexed.
    pub tracks: u64,
    /// Artist rows.
    pub artists: u64,
    /// Album rows.
    pub albums: u64,
    /// User playlists.
    pub playlists: u64,
    /// Favorited tracks.
    pub favorites: u64,
    /// History rows (capped at [crate::HISTORY_CAP]).
    pub history: u64,
    /// Total runtime of every indexed track.
    pub total_duration_ms: u64,
    /// Total size of every indexed file.
    pub total_size_bytes: u64,
    /// Most recent scan, if any.
    pub last_scan: Option<ScanRecord>,
}

/// Extra derived state the scanner needs from a stored row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StoredStat {
    /// File size in bytes at the time of the last scan.
    pub file_size: i64,
    /// Modification time in nanoseconds.
    pub mtime_ns: i64,
}

/// Map one `TRACK_COLUMNS` row into a [Track].
pub(crate) fn map_track(row: &Row<'_>) -> rusqlite::Result<Track> {
    let source: String = row.get(22)?;
    let path: String = row.get(1)?;
    let remote_id = path
        .strip_prefix("kugou:")
        .filter(|id| source == "remote" && !id.trim().is_empty());
    Ok(Track {
        id: TrackId(row.get(0)?),
        source: if source == "remote" {
            SourceKind::Remote
        } else {
            SourceKind::Local
        },
        provider: remote_id.map(|_| "kugou".to_string()),
        remote_id: remote_id.map(str::to_owned),
        path: Some(PathBuf::from(path)),
        title: row.get(2)?,
        artist: row.get(3)?,
        album_artist: row.get(4)?,
        album: row.get(5)?,
        duration_ms: unsigned(row.get(6)?),
        track_no: row
            .get::<_, Option<i64>>(7)?
            .and_then(|v| u32::try_from(v).ok()),
        disc_no: row
            .get::<_, Option<i64>>(8)?
            .and_then(|v| u32::try_from(v).ok()),
        year: row
            .get::<_, Option<i64>>(9)?
            .and_then(|v| i32::try_from(v).ok()),
        genre: row.get(10)?,
        sample_rate: row
            .get::<_, Option<i64>>(11)?
            .and_then(|v| u32::try_from(v).ok()),
        channels: row
            .get::<_, Option<i64>>(12)?
            .and_then(|v| u8::try_from(v).ok()),
        bitrate_kbps: row
            .get::<_, Option<i64>>(13)?
            .and_then(|v| u32::try_from(v).ok()),
        format: row.get(14)?,
        cover: row.get::<_, Option<String>>(15)?.map(PathBuf::from),
        cover_url: None,
        added_at: row.get(18)?,
        play_count: u32::try_from(unsigned(row.get(20)?)).unwrap_or(u32::MAX),
        rating: row.get::<_, i64>(21)?.clamp(0, 5) as u8,
        audio_path: row.get::<_, Option<String>>(23)?.map(PathBuf::from),
        cue_path: row.get::<_, Option<String>>(24)?.map(PathBuf::from),
        segment_start_ms: unsigned(row.get(25)?),
        segment_end_ms: row
            .get::<_, Option<i64>>(26)?
            .and_then(|value| u64::try_from(value).ok()),
        segment_pregap_ms: unsigned(row.get(27)?),
    })
}

/// Clamp a non-negative SQL integer.
fn unsigned(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// FROM + WHERE clauses with their bound values, assembled for one query.
pub(crate) struct Filter {
    /// ` FROM tracks t ...` including any joins.
    pub from: String,
    /// `WHERE` clauses joined with AND.
    pub clauses: Vec<String>,
    /// Values for the `?` placeholders, in order.
    pub args: Vec<Value>,
}

impl Filter {
    /// ` WHERE ...` or an empty string.
    pub fn where_clause(&self) -> String {
        if self.clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", self.clauses.join(" AND "))
        }
    }
}

/// Translate a [TrackQuery] into SQL fragments.
pub(crate) fn build_filter(q: &TrackQuery) -> Filter {
    let mut f = Filter {
        from: String::from(" FROM tracks t"),
        clauses: Vec::new(),
        args: Vec::new(),
    };
    if q.playlist.is_some() {
        f.from
            .push_str(" JOIN playlist_items pi ON pi.track_id = t.id");
    }
    if q.favorites_only {
        f.from
            .push_str(" JOIN favorites fav ON fav.track_id = t.id");
    }
    if let Some(text) = q.text.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        let like = format!("%{}%", escape_like(text));
        f.clauses.push(
            "(t.title LIKE ? ESCAPE '\\' OR t.artist LIKE ? ESCAPE '\\' \
             OR t.album LIKE ? ESCAPE '\\' OR t.album_artist LIKE ? ESCAPE '\\')"
                .to_string(),
        );
        for _ in 0..4 {
            f.args.push(Value::Text(like.clone()));
        }
    }
    if let Some(album) = q.album.as_deref() {
        f.clauses.push("t.album = ? COLLATE NOCASE".to_string());
        f.args.push(Value::Text(album.to_string()));
    }
    if let Some(artist) = q.artist.as_deref() {
        f.clauses
            .push("(t.artist = ? COLLATE NOCASE OR t.album_artist = ? COLLATE NOCASE)".to_string());
        f.args.push(Value::Text(artist.to_string()));
        f.args.push(Value::Text(artist.to_string()));
    }
    if let Some(id) = q.playlist {
        f.clauses.push("pi.playlist_id = ?".to_string());
        f.args.push(Value::Integer(id));
    }
    f
}

/// `ORDER BY ...` for a sort key, always ending in a stable `t.id` tiebreak.
pub(crate) fn order_clause(sort: SortKey, descending: bool) -> String {
    let columns: &[&str] = match sort {
        SortKey::Title => &["t.title COLLATE NOCASE"],
        SortKey::Artist => &[
            "t.artist COLLATE NOCASE",
            "t.album COLLATE NOCASE",
            "t.disc_no",
            "t.track_no",
        ],
        SortKey::Album => &[
            "t.album COLLATE NOCASE",
            "t.disc_no",
            "t.track_no",
            "t.title COLLATE NOCASE",
        ],
        SortKey::Duration => &["t.duration_ms"],
        SortKey::Modified => &["t.mtime_ns"],
        SortKey::Added => &["t.added_at"],
        SortKey::Plays => &["t.play_count"],
    };
    let dir = if descending { " DESC" } else { "" };
    let mut sql = String::from(" ORDER BY ");
    for (i, column) in columns.iter().enumerate() {
        if i > 0 {
            sql.push_str(", ");
        }
        sql.push_str(column);
        sql.push_str(dir);
    }
    sql.push_str(if descending {
        ", t.id DESC"
    } else {
        ", t.id ASC"
    });
    sql
}

/// Escape `LIKE` wildcards so user text matches literally.
pub(crate) fn escape_like(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Turn free text into an FTS5 `MATCH` expression, or `None` when there is nothing
/// searchable. Every term is quoted and prefix-matched, so user input can never be
/// interpreted as FTS syntax.
pub(crate) fn fts_query(text: &str) -> Option<String> {
    let terms: Vec<String> = text
        .split_whitespace()
        .map(|term| term.replace(['"', '*', '(', ')', ':', '^', '-', '+', '{', '}'], " "))
        .map(|term| term.trim().to_string())
        .filter(|term| !term.is_empty())
        .map(|term| format!("\"{term}\"*"))
        .collect();
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" AND "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_escapes_wildcards() {
        assert_eq!(escape_like("100%"), "100\\%");
        assert_eq!(escape_like("a_b"), "a\\_b");
        assert_eq!(escape_like("plain"), "plain");
    }

    #[test]
    fn fts_terms_are_quoted_and_prefixed() {
        assert_eq!(
            fts_query("love song").as_deref(),
            Some("\"love\"* AND \"song\"*")
        );
        assert_eq!(fts_query("   ").as_deref(), None);
        // FTS operators in user text are neutralised.
        let q = fts_query("a AND (b)").unwrap_or_default();
        assert!(!q.contains('('), "got {q}");
        assert_eq!(
            q.matches('"').count() % 2,
            0,
            "quotes must be balanced: {q}"
        );
    }

    #[test]
    fn filters_combine_with_and() {
        let q = TrackQuery::new()
            .text("x")
            .album("A")
            .artist("B")
            .playlist(3)
            .favorites();
        let f = build_filter(&q);
        assert_eq!(f.clauses.len(), 4);
        assert_eq!(f.args.len(), 4 + 1 + 2 + 1);
        assert!(f.from.contains("playlist_items"));
        assert!(f.from.contains("favorites"));
        assert!(f.where_clause().starts_with(" WHERE "));
    }

    #[test]
    fn empty_query_has_no_where() {
        let f = build_filter(&TrackQuery::new());
        assert!(f.where_clause().is_empty());
        assert!(!f.from.contains("JOIN"));
    }

    #[test]
    fn ordering_is_stable_and_directional() {
        let asc = order_clause(SortKey::Title, false);
        assert!(asc.ends_with("t.id ASC"), "got {asc}");
        let desc = order_clause(SortKey::Album, true);
        assert!(desc.contains(" DESC"), "got {desc}");
        assert!(desc.ends_with("t.id DESC"));
        // Album ordering keeps disc/track order inside one album.
        assert!(desc.contains("t.disc_no") && desc.contains("t.track_no"));
    }
}
