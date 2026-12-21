//! CJK bigram segmentation and the `tracks_cjk` FTS5 index.
//!
//! SQLite's `unicode61` tokenizer treats a whole run of Han characters as **one**
//! token, so `MATCH '"杰伦"'` never finds 「周杰伦」 (only the full string or a
//! prefix does). Every CJK run is therefore pre-segmented into overlapping
//! bigrams — 「周杰伦」 becomes `周杰 杰伦` — and stored space separated in
//! [crate::schema]'s `tracks_cjk` table, where `unicode61` sees each bigram as
//! its own token. A two-character query becomes one bigram, a longer one becomes
//! an `AND` of bigrams, and `bm25()` still provides the ranking.
//!
//! Single CJK characters cannot be expressed as a bigram; those queries fall
//! back to the ranked `LIKE` scan in [crate::library::Library::search].

use rusqlite::{Connection, params};

use mm_core::Result;

use crate::schema;

/// `kv` marker holding "1" once `tracks_cjk` has been backfilled.
pub(crate) const INDEX_MARKER: &str = "cjk-index";

/// True for code points that are segmented into bigrams.
///
/// Han (incl. extension A and the compatibility block), kana and hangul
/// syllables: all of them are written without spaces, so they need the same
/// treatment.
pub fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x11FF        // hangul jamo
        | 0x3040..=0x30FF      // hiragana + katakana
        | 0x31F0..=0x31FF      // katakana phonetic extensions
        | 0x3400..=0x4DBF      // CJK extension A
        | 0x4E00..=0x9FFF      // CJK unified ideographs
        | 0xAC00..=0xD7AF      // hangul syllables
        | 0xF900..=0xFAFF      // CJK compatibility ideographs
    )
}

/// Overlapping bigrams of every CJK run in `text`, de-duplicated, in order.
///
/// ASCII and other non-CJK characters are separators: `周杰伦 Jay` yields
/// `["周杰", "杰伦"]`.
pub fn bigrams(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut run: Vec<char> = Vec::new();
    fn flush(run: &mut Vec<char>, out: &mut Vec<String>) {
        if run.len() >= 2 {
            for pair in run.windows(2) {
                let gram: String = pair.iter().collect();
                if !out.contains(&gram) {
                    out.push(gram);
                }
            }
        }
        run.clear();
    }
    for c in text.chars() {
        if is_cjk(c) {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// Space-separated bigrams for one field, or an empty string when the field has
/// no CJK at all (that row keeps `tracks_fts` handling it).
pub fn segment(text: &str) -> String {
    bigrams(text).join(" ")
}

/// Split a user query into `(cjk bigrams, ascii terms, cjk terms with no bigram)`.
///
/// The bigrams are matched with `AND` against `tracks_cjk`; the ASCII terms are
/// applied as per-term `LIKE` filters on top, so `"jay 晴天"` still narrows
/// correctly. A term that contains CJK but produces no bigram (a single
/// character like `"天"`, or a run broken by punctuation) is returned
/// separately instead of being silently dropped: the bigram/FTS stages cannot
/// match it, but a required substring `LIKE` can.
pub fn split_query_with_singles(text: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut grams: Vec<String> = Vec::new();
    let mut ascii: Vec<String> = Vec::new();
    let mut singles: Vec<String> = Vec::new();
    for term in text.split_whitespace() {
        let term_grams = bigrams(term);
        if !term_grams.is_empty() {
            for gram in term_grams {
                if !grams.contains(&gram) {
                    grams.push(gram);
                }
            }
        } else if term.chars().any(is_cjk) {
            if !singles.contains(&term.to_string()) {
                singles.push(term.to_string());
            }
        } else {
            ascii.push(term.to_string());
        }
    }
    (grams, ascii, singles)
}

/// Split a user query into `(cjk bigrams, ascii terms)`, dropping single
/// characters (use [`split_query_with_singles`] when they must be kept).
pub fn split_query(text: &str) -> (Vec<String>, Vec<String>) {
    let (grams, ascii, _) = split_query_with_singles(text);
    (grams, ascii)
}

/// Quote one bigram for a `MATCH` expression (bigrams never contain quotes, but
/// the escaping keeps the builder safe if the definition ever changes).
fn quote(gram: &str) -> String {
    format!("\"{}\"", gram.replace('"', " "))
}

/// `MATCH` expression for a set of bigrams: every gram must appear.
pub fn match_expression(grams: &[String]) -> Option<String> {
    if grams.is_empty() {
        return None;
    }
    Some(
        grams
            .iter()
            .map(|gram| quote(gram))
            .collect::<Vec<_>>()
            .join(" AND "),
    )
}

/// Replace the CJK index rows of one track. Safe to call repeatedly.
pub(crate) fn reindex_track(
    conn: &Connection,
    id: i64,
    title: &str,
    artist: &str,
    album: &str,
) -> Result<()> {
    conn.execute("DELETE FROM tracks_cjk WHERE rowid = ?1", params![id])
        .map_err(schema::db)?;
    let (title, artist, album) = (segment(title), segment(artist), segment(album));
    if title.is_empty() && artist.is_empty() && album.is_empty() {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO tracks_cjk (rowid, title, artist, album) VALUES (?1, ?2, ?3, ?4)",
        params![id, title, artist, album],
    )
    .map_err(schema::db)?;
    Ok(())
}

/// Drop and rebuild the whole index; returns the number of tracks visited.
pub(crate) fn rebuild(conn: &Connection) -> Result<usize> {
    conn.execute("DELETE FROM tracks_cjk", [])
        .map_err(schema::db)?;
    let rows: Vec<(i64, String, String, String)> = {
        let mut stmt = conn
            .prepare("SELECT id, title, artist, album FROM tracks ORDER BY id")
            .map_err(schema::db)?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .map_err(schema::db)?;
        let mut out = Vec::new();
        for row in mapped {
            out.push(row.map_err(schema::db)?);
        }
        out
    };
    let mut written = 0usize;
    for (id, title, artist, album) in rows {
        reindex_track(conn, id, &title, &artist, &album)?;
        written += 1;
    }
    Ok(written)
}

/// Backfill the index once per database, then remember that it is complete.
///
/// Called on open: an existing library (schema v1/v2) has tracks but no bigram
/// rows, and re-running this is a no-op because of the `kv` marker.
pub(crate) fn ensure_index(conn: &Connection) -> Result<()> {
    if index_ready(conn)? {
        return Ok(());
    }
    let written = rebuild(conn)?;
    conn.execute(
        "INSERT INTO kv (key, value) VALUES (?1, '1') \
         ON CONFLICT (key) DO UPDATE SET value = '1'",
        params![INDEX_MARKER],
    )
    .map_err(schema::db)?;
    tracing::info!(tracks = written, "built the CJK bigram search index");
    Ok(())
}

/// True when the current database already has a complete CJK index.
pub(crate) fn index_ready(conn: &Connection) -> Result<bool> {
    let value: Option<String> = conn
        .query_row(
            "SELECT value FROM kv WHERE key = ?1",
            params![INDEX_MARKER],
            |row| row.get(0),
        )
        .ok();
    Ok(value.as_deref() == Some("1"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_han_runs_into_bigrams() {
        assert_eq!(bigrams("周杰伦"), ["周杰", "杰伦"]);
        assert_eq!(bigrams("晴天"), ["晴天"]);
        assert_eq!(bigrams("天"), Vec::<String>::new());
        // Non-CJK characters break the run.
        assert_eq!(bigrams("周杰伦 Jay 晴天"), ["周杰", "杰伦", "晴天"]);
        // Duplicates are collapsed.
        assert_eq!(bigrams("啦啦啦啦"), ["啦啦"]);
        // Kana and hangul are segmented too.
        assert_eq!(bigrams("さくら"), ["さく", "くら"]);
        assert_eq!(bigrams("사랑해"), ["사랑", "랑해"]);
    }

    #[test]
    fn segments_fields_for_the_index() {
        assert_eq!(segment("周杰伦"), "周杰 杰伦");
        assert_eq!(segment("Sunny Day"), "");
        assert_eq!(segment(""), "");
    }

    #[test]
    fn query_split_keeps_both_scripts() {
        let (grams, ascii) = split_query("杰伦");
        assert_eq!(grams, ["杰伦"]);
        assert!(ascii.is_empty());

        let (grams, ascii) = split_query("jay 晴天");
        assert_eq!(grams, ["晴天"]);
        assert_eq!(ascii, ["jay"]);

        let (grams, ascii) = split_query("周杰伦 晴天");
        assert_eq!(grams, ["周杰", "杰伦", "晴天"]);
        assert!(ascii.is_empty());

        let (grams, ascii) = split_query("   ");
        assert!(grams.is_empty() && ascii.is_empty());

        // Single CJK characters are kept as their own required terms.
        let (grams, ascii, singles) = split_query_with_singles("jay 天");
        assert!(grams.is_empty());
        assert_eq!(ascii, ["jay"]);
        assert_eq!(singles, ["天"]);
        let (grams, ascii, singles) = split_query_with_singles("周杰伦 伦");
        assert_eq!(grams, ["周杰", "杰伦"]);
        assert!(ascii.is_empty());
        assert_eq!(singles, ["伦"]);
    }

    #[test]
    fn match_expression_is_an_and_of_quoted_grams() {
        assert_eq!(
            match_expression(&["周杰".to_string(), "杰伦".to_string()]).as_deref(),
            Some("\"周杰\" AND \"杰伦\"")
        );
        assert_eq!(match_expression(&[]), None);
    }
}
