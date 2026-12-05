//! Matching a lyric search result against what the caller knows about the track.
//!
//! The lyric search endpoint answers a title/artist query with several
//! renditions (live versions, remasters, covers). Their durations are the only
//! reliable discriminator, so the caller's own length decides which one the
//! file actually is.

use crate::models::LyricCandidate;

/// Pick the lyric candidate whose duration is closest to `duration_ms`.
///
/// Only candidates within `tolerance_ms` count; among those the smallest
/// difference wins, and ties keep the earlier candidate (server order is by
/// relevance). `tolerance_ms == 0` disables the filter.
///
/// A candidate whose duration is unknown (`0`) is skipped while a real length
/// is being matched, but is returned as a last resort when nothing else is
/// within tolerance.
pub fn pick_candidate<'a>(
    candidates: &'a [LyricCandidate],
    duration_ms: u64,
    tolerance_ms: u64,
) -> Option<&'a LyricCandidate> {
    let first = candidates.first()?;
    if duration_ms == 0 {
        return Some(first);
    }
    let mut best: Option<(u64, &'a LyricCandidate)> = None;
    let mut unknown: Option<&'a LyricCandidate> = None;
    for candidate in candidates {
        let duration = candidate.duration.get();
        if duration == 0 {
            unknown.get_or_insert(candidate);
            continue;
        }
        let diff = duration.abs_diff(duration_ms);
        if tolerance_ms != 0 && diff > tolerance_ms {
            continue;
        }
        if best.is_none_or(|(best_diff, _)| diff < best_diff) {
            best = Some((diff, candidate));
        }
    }
    best.map(|(_, candidate)| candidate).or(unknown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Num, Text};

    fn candidate(id: &str, duration: u64) -> LyricCandidate {
        LyricCandidate {
            id: Text(id.to_string()),
            accesskey: Text(format!("key-{id}")),
            song: Text(format!("song-{id}")),
            singer: Text("周杰伦".to_string()),
            duration: Num(duration),
        }
    }

    fn id_of(candidate: Option<&LyricCandidate>) -> Option<&str> {
        candidate.map(|item| item.id.as_str())
    }

    #[test]
    fn empty_slice_matches_nothing() {
        assert!(pick_candidate(&[], 240_000, 5_000).is_none());
    }

    #[test]
    fn exact_match_wins() {
        let candidates = [
            candidate("a", 240_000),
            candidate("b", 287_000),
            candidate("c", 300_000),
        ];
        assert_eq!(
            id_of(pick_candidate(&candidates, 287_000, 5_000)),
            Some("b")
        );
    }

    #[test]
    fn nothing_in_tolerance_returns_none() {
        let candidates = [candidate("a", 180_000), candidate("b", 300_000)];
        assert!(pick_candidate(&candidates, 240_000, 5_000).is_none());
    }

    #[test]
    fn smallest_difference_wins() {
        let candidates = [
            candidate("far", 244_000),
            candidate("near", 241_000),
            candidate("mid", 243_000),
        ];
        assert_eq!(
            id_of(pick_candidate(&candidates, 240_000, 5_000)),
            Some("near")
        );
    }

    #[test]
    fn a_tie_keeps_the_earlier_candidate() {
        let candidates = [candidate("first", 235_000), candidate("second", 245_000)];
        assert_eq!(
            id_of(pick_candidate(&candidates, 240_000, 5_000)),
            Some("first")
        );
    }

    #[test]
    fn unknown_duration_picks_the_first_candidate() {
        let candidates = [candidate("a", 200_000), candidate("b", 240_000)];
        assert_eq!(id_of(pick_candidate(&candidates, 0, 5_000)), Some("a"));
        let unknown = [candidate("x", 0), candidate("y", 0)];
        assert_eq!(id_of(pick_candidate(&unknown, 0, 5_000)), Some("x"));
    }

    #[test]
    fn zero_tolerance_disables_the_filter() {
        let candidates = [candidate("a", 200_000), candidate("b", 900_000)];
        assert_eq!(id_of(pick_candidate(&candidates, 240_000, 0)), Some("a"));
    }

    #[test]
    fn unknown_duration_is_the_last_resort() {
        let candidates = [candidate("unknown", 0), candidate("out", 900_000)];
        assert_eq!(
            id_of(pick_candidate(&candidates, 240_000, 5_000)),
            Some("unknown")
        );
        let dominated = [candidate("unknown", 0), candidate("hit", 241_000)];
        assert_eq!(
            id_of(pick_candidate(&dominated, 240_000, 5_000)),
            Some("hit")
        );
    }
}
