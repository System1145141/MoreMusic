//! The playback queue: pure ordering logic, no audio and no I/O.
//!
//! The queue owns the track list, the RepeatMode, the shuffle order and a history stack so
//! that [`Queue::prev_index`] can walk back over tracks that were actually played (which is
//! not the same as `current - 1` when shuffle is on).
//!
//! Shuffle is a Fisher-Yates shuffle driven by [`rand::rngs::StdRng`] seeded with
//! [`Queue::seed`], so a given seed always produces the same order on every platform. The seed
//! is stored in the queue (and echoed in the session file by the application), which makes the
//! order reproducible across restarts.

use std::path::Path;

use mm_core::{RepeatMode, Track};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

/// Seed used by [`Queue::new`]; mirrored in the session file so the order survives a restart.
pub const DEFAULT_SEED: u64 = 0x4D4D_4155_4449_4F01;

/// Deterministic Fisher-Yates permutation of `0..len` for `seed`.
pub fn shuffle_order(len: usize, seed: u64) -> Vec<usize> {
    let mut order: Vec<usize> = (0..len).collect();
    let mut rng = StdRng::seed_from_u64(seed);
    for i in (1..len).rev() {
        let j = rng.random_range(0..=i);
        order.swap(i, j);
    }
    order
}

/// The play queue.
#[derive(Debug, Clone)]
pub struct Queue {
    tracks: Vec<Track>,
    current: Option<usize>,
    repeat: RepeatMode,
    shuffle: bool,
    seed: u64,
    order: Vec<usize>,
    history: Vec<usize>,
    /// Persistent "stop after this pass of the queue" setting (PART-01):
    /// takes priority over Repeat-All wrapping and Repeat-One looping without
    /// rewriting `repeat`; manual `next_index_manual` ignores it.
    stop_after_queue: bool,
}

impl Default for Queue {
    fn default() -> Self {
        Self::new()
    }
}

impl Queue {
    /// An empty queue with [`DEFAULT_SEED`], repeat Off and shuffle off.
    pub fn new() -> Self {
        Self::with_seed(DEFAULT_SEED)
    }

    /// An empty queue whose shuffle order is derived from `seed`.
    pub fn with_seed(seed: u64) -> Self {
        Self {
            tracks: Vec::new(),
            current: None,
            repeat: RepeatMode::Off,
            shuffle: false,
            seed,
            order: Vec::new(),
            history: Vec::new(),
            stop_after_queue: false,
        }
    }

    /// Set the "stop after queue" setting without changing `repeat`.
    pub fn set_stop_after_queue(&mut self, enabled: bool) {
        self.stop_after_queue = enabled;
    }

    /// Whether "stop after queue" is enabled.
    pub fn stop_after_queue(&self) -> bool {
        self.stop_after_queue
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    /// True when there is nothing queued.
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    /// The tracks in queue order.
    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// Point every entry whose path is `from` at `to`.
    ///
    /// Used when a streaming download's growing `.part` file is renamed to its
    /// final cache name, so later preloads (loop, gapless, crossfade, device
    /// reopen) open the file that actually exists. Returns whether any entry
    /// changed.
    pub fn update_path(&mut self, from: &Path, to: &Path) -> bool {
        let mut changed = false;
        for track in &mut self.tracks {
            if track.path.as_deref() == Some(from) {
                track.path = Some(to.to_path_buf());
                changed = true;
            }
        }
        changed
    }

    /// Index of the current entry.
    pub fn current_index(&self) -> Option<usize> {
        self.current
    }

    /// The current track.
    pub fn current(&self) -> Option<&Track> {
        self.current.and_then(|i| self.tracks.get(i))
    }

    /// Index of `id` in the queue.
    pub fn index_of(&self, id: mm_core::types::TrackId) -> Option<usize> {
        self.tracks.iter().position(|t| t.id == id)
    }

    /// The shuffle seed.
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// Reshuffle with a new seed (turning shuffle on does this automatically with the stored
    /// seed, so re-seeding is the only way to get a genuinely different order).
    pub fn reseed(&mut self, seed: u64) {
        self.seed = seed;
        self.reshuffle();
    }

    /// Rebuild the shuffle order from the current seed.
    pub fn reshuffle(&mut self) {
        self.order = shuffle_order(self.tracks.len(), self.seed);
    }

    /// The shuffle order (a permutation of `0..len`).
    pub fn order(&self) -> &[usize] {
        &self.order
    }

    /// Indices visited before the current one, oldest first.
    pub fn history(&self) -> &[usize] {
        &self.history
    }

    /// Current repeat mode.
    pub fn repeat(&self) -> RepeatMode {
        self.repeat
    }

    /// Set the repeat mode.
    ///
    /// `RepeatMode::Shuffle` is EchoMusic's "random" play mode: it turns the
    /// shuffle flag on (reshuffling when it was off) and wraps like `All`.
    /// Leaving `Shuffle` clears the flag again, otherwise cycling back to
    /// 顺序/列表/单曲 kept playing the shuffled order (the status bar and the
    /// queue's own `next_index` disagreed).
    pub fn set_repeat(&mut self, repeat: RepeatMode) {
        if repeat == RepeatMode::Shuffle {
            if !self.shuffle {
                self.reshuffle();
            }
            self.shuffle = true;
        } else if self.repeat == RepeatMode::Shuffle {
            self.shuffle = false;
        }
        self.repeat = repeat;
    }

    /// Whether shuffle is on.
    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    /// Turn shuffle on (reshuffles with the stored seed) or off (order is kept but ignored).
    ///
    /// Turning it off while the queue is in `RepeatMode::Shuffle` demotes the
    /// mode to `RepeatMode::All`: "random" without a shuffled order is just a
    /// list loop, and the two must not disagree.
    pub fn set_shuffle(&mut self, shuffle: bool) {
        if shuffle && !self.shuffle {
            self.reshuffle();
        }
        self.shuffle = shuffle;
        if !shuffle && self.repeat == RepeatMode::Shuffle {
            self.repeat = RepeatMode::All;
        }
    }

    /// Replace the whole queue; the current entry becomes `None`.
    pub fn replace(&mut self, tracks: Vec<Track>) {
        self.tracks = tracks;
        self.current = None;
        self.history.clear();
        self.reshuffle();
    }

    /// Drop every entry but keep repeat/shuffle/seed (so the UI mode does not reset).
    pub fn clear(&mut self) {
        self.tracks.clear();
        self.current = None;
        self.history.clear();
        self.order.clear();
    }

    /// Append one track. It also becomes current when the queue was empty.
    pub fn push(&mut self, track: Track) {
        let index = self.tracks.len();
        self.tracks.push(track);
        self.order.push(index);
        if self.current.is_none() {
            self.current = Some(index);
        }
    }

    /// Append several tracks.
    pub fn extend<I: IntoIterator<Item = Track>>(&mut self, tracks: I) {
        for track in tracks {
            self.push(track);
        }
    }

    /// Insert tracks at `index` (clamped). Inserted entries are appended to the shuffle order.
    pub fn insert_at(&mut self, index: usize, tracks: Vec<Track>) {
        if tracks.is_empty() {
            return;
        }
        let at = index.min(self.tracks.len());
        let count = tracks.len();
        for slot in self.order.iter_mut() {
            if *slot >= at {
                *slot += count;
            }
        }
        for offset in 0..count {
            self.order.push(at + offset);
        }
        for slot in self.history.iter_mut() {
            if *slot >= at {
                *slot += count;
            }
        }
        if let Some(cur) = self.current
            && cur >= at
        {
            self.current = Some(cur + count);
        }
        let mut rest = self.tracks.split_off(at);
        self.tracks.append(&mut tracks.into_iter().collect());
        self.tracks.append(&mut rest);
        if self.current.is_none() {
            self.current = Some(at);
        }
    }

    /// Insert tracks immediately after the current entry (at the end when nothing plays).
    ///
    /// The index bookkeeping (shuffle order, history and the current pointer) is done by
    /// [`Queue::insert_at`], so a "play next" insert cannot drift from a plain insert.
    pub fn insert_next(&mut self, tracks: Vec<Track>) {
        let at = self.current.map_or(self.tracks.len(), |cur| cur + 1);
        self.insert_at(at, tracks);
    }

    /// Remove the entry at `index`.
    ///
    /// When the removed entry was current, the following entry (now at the same index) becomes
    /// current; removing the last entry of the queue stops playback (current becomes `None`).
    pub fn remove_at(&mut self, index: usize) -> Option<Track> {
        if index >= self.tracks.len() {
            return None;
        }
        let removed = self.tracks.remove(index);
        self.order.retain(|slot| *slot != index);
        for slot in self.order.iter_mut() {
            if *slot > index {
                *slot -= 1;
            }
        }
        self.history.retain(|slot| *slot != index);
        for slot in self.history.iter_mut() {
            if *slot > index {
                *slot -= 1;
            }
        }
        match self.current {
            Some(cur) if cur == index => {
                self.current = if index < self.tracks.len() {
                    Some(index)
                } else {
                    None
                };
            }
            Some(cur) if cur > index => self.current = Some(cur - 1),
            _ => {}
        }
        Some(removed)
    }

    /// Move the entry at `from` so that it ends up at `to` (both clamped to the queue length).
    pub fn move_entry(&mut self, from: usize, to: usize) -> bool {
        let len = self.tracks.len();
        if from >= len || to >= len {
            return false;
        }
        if from != to {
            let track = self.tracks.remove(from);
            self.tracks.insert(to, track);
            let remap = |index: usize| -> usize {
                if index == from {
                    to
                } else if from < to && index > from && index <= to {
                    index - 1
                } else if to < from && index >= to && index < from {
                    index + 1
                } else {
                    index
                }
            };
            for slot in self.order.iter_mut() {
                *slot = remap(*slot);
            }
            for slot in self.history.iter_mut() {
                *slot = remap(*slot);
            }
            self.current = self.current.map(remap);
        }
        true
    }

    /// Jump to `index` (clamped), remembering the previous entry for [`Queue::prev_index`].
    pub fn jump(&mut self, index: usize) -> Option<usize> {
        if self.tracks.is_empty() {
            return None;
        }
        let index = index.min(self.tracks.len() - 1);
        if let Some(cur) = self.current
            && cur != index
        {
            self.history.push(cur);
        }
        self.current = Some(index);
        Some(index)
    }

    /// The index a manual "next track" should play, honouring repeat and shuffle.
    ///
    /// Unlike [`Queue::next_index`], Repeat-One does not trap Next on the same
    /// entry: pressing Next in 单曲循环 advances like the list loop (EchoMusic's
    /// `resolveOrderedPlaybackMode('single', explicitAdvance = true) -> 'list'`),
    /// while the natural end of the track still repeats it through
    /// [`Queue::next_index`].
    pub fn next_index_manual(&self) -> Option<usize> {
        let cur = self.current?;
        if self.tracks.is_empty() {
            return None;
        }
        if self.repeat != RepeatMode::One {
            return self.next_index_inner(true);
        }
        if self.shuffle {
            let pos = self.order.iter().position(|slot| *slot == cur)?;
            if let Some(next) = self.order.get(pos + 1) {
                return Some(*next);
            }
            return self.order.first().copied();
        }
        let after = cur + 1;
        if after < self.tracks.len() {
            Some(after)
        } else {
            Some(0)
        }
    }

    /// The index that should play after the current one, honouring repeat and shuffle.
    pub fn next_index(&self) -> Option<usize> {
        self.next_index_inner(false)
    }

    fn next_index_inner(&self, manual: bool) -> Option<usize> {
        let cur = self.current?;
        if self.tracks.is_empty() {
            return None;
        }
        if self.stop_after_queue && !manual {
            // End of the current pass: Repeat-One stops after this track; shuffle
            // stops at the end of the current shuffled permutation; linear modes
            // stop at the last queue entry. Never wrap to the start.
            if self.repeat == RepeatMode::One {
                return None;
            }
            if self.shuffle {
                let pos = self.order.iter().position(|slot| *slot == cur)?;
                return self.order.get(pos + 1).copied();
            }
            let after = cur + 1;
            return if after < self.tracks.len() {
                Some(after)
            } else {
                None
            };
        }
        if self.repeat == RepeatMode::One {
            return Some(cur.min(self.tracks.len() - 1));
        }
        if self.shuffle {
            let pos = self.order.iter().position(|slot| *slot == cur)?;
            if let Some(next) = self.order.get(pos + 1) {
                return Some(*next);
            }
            return match self.repeat {
                RepeatMode::All | RepeatMode::Shuffle => self.order.first().copied(),
                _ => None,
            };
        }
        let after = cur + 1;
        if after < self.tracks.len() {
            Some(after)
        } else if matches!(self.repeat, RepeatMode::All | RepeatMode::Shuffle) {
            Some(0)
        } else {
            None
        }
    }

    /// The index that should play before the current one, honouring the history stack.
    ///
    /// Returns `None` when there is nothing to go back to; the player then restarts the current
    /// track from the beginning (the behaviour of the reference app).
    pub fn prev_index(&mut self) -> Option<usize> {
        while let Some(previous) = self.history.pop() {
            if previous < self.tracks.len() {
                self.current = Some(previous);
                return Some(previous);
            }
        }
        let cur = self.current?;
        if self.tracks.is_empty() {
            return None;
        }
        if self.shuffle {
            let pos = self.order.iter().position(|slot| *slot == cur)?;
            if pos > 0 {
                let target = *self.order.get(pos - 1)?;
                self.current = Some(target);
                return Some(target);
            }
            if matches!(self.repeat, RepeatMode::All | RepeatMode::Shuffle) {
                let target = *self.order.last()?;
                self.current = Some(target);
                return Some(target);
            }
            None
        } else if cur > 0 {
            let target = cur - 1;
            self.current = Some(target);
            Some(target)
        } else if matches!(self.repeat, RepeatMode::All | RepeatMode::Shuffle) {
            let target = self.tracks.len() - 1;
            self.current = Some(target);
            Some(target)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mm_core::types::TrackId;

    fn track(n: i64) -> Track {
        let mut track = Track::local(format!("/music/{n}.flac"));
        track.id = TrackId(n);
        track.title = format!("Track {n}");
        track
    }

    fn queue_of(count: i64) -> Queue {
        let mut queue = Queue::new();
        queue.extend((0..count).map(track));
        queue
    }

    #[test]
    fn repeat_off_stops_at_the_end() {
        let mut queue = queue_of(3);
        queue.jump(0);
        assert_eq!(queue.current_index(), Some(0));
        assert_eq!(queue.next_index(), Some(1));
        queue.jump(1);
        assert_eq!(queue.next_index(), Some(2));
        queue.jump(2);
        assert_eq!(
            queue.next_index(),
            None,
            "repeat off must stop after the last entry"
        );
    }

    #[test]
    fn repeat_all_wraps_to_the_first_entry() {
        let mut queue = queue_of(3);
        queue.set_repeat(RepeatMode::All);
        queue.jump(2);
        assert_eq!(queue.next_index(), Some(0));
        queue.set_repeat(RepeatMode::Off);
        assert_eq!(queue.next_index(), None);
    }

    #[test]
    fn repeat_one_stays_on_the_current_entry() {
        let mut queue = queue_of(3);
        queue.set_repeat(RepeatMode::One);
        queue.jump(1);
        assert_eq!(queue.next_index(), Some(1));
        queue.jump(2);
        assert_eq!(queue.next_index(), Some(2));
        // repeat one also overrides shuffle
        queue.set_shuffle(true);
        assert_eq!(queue.next_index(), Some(2));
    }

    #[test]
    fn shuffle_is_deterministic_for_a_seed() {
        let mut a = queue_of(16);
        let mut b = queue_of(16);
        a.set_shuffle(true);
        b.set_shuffle(true);
        assert_eq!(
            a.order(),
            b.order(),
            "same seed must reproduce the same order"
        );
        let mut seen: Vec<usize> = a.order().to_vec();
        seen.sort_unstable();
        assert_eq!(
            seen,
            (0..16).collect::<Vec<_>>(),
            "order must be a permutation"
        );

        let mut c = queue_of(16);
        c.reseed(0xDEAD_BEEF);
        c.set_shuffle(true);
        assert_ne!(
            a.order(),
            c.order(),
            "a different seed should reorder the queue"
        );

        // next_index walks the shuffle order, wrapping under repeat All.
        a.set_repeat(RepeatMode::All);
        a.jump(0);
        let order = a.order().to_vec();
        let pos = order.iter().position(|slot| *slot == 0).unwrap_or_default();
        let expected = order[(pos + 1) % order.len()];
        assert_eq!(a.next_index(), Some(expected));
    }

    #[test]
    fn prev_returns_to_the_previously_played_entry() {
        let mut queue = queue_of(5);
        queue.jump(0);
        assert_eq!(queue.prev_index(), None, "nothing played yet");
        queue.jump(3);
        queue.jump(4);
        assert_eq!(queue.prev_index(), Some(3));
        assert_eq!(queue.current_index(), Some(3));
        assert_eq!(queue.prev_index(), Some(0));
        assert_eq!(queue.prev_index(), None);
    }

    #[test]
    fn removing_the_current_entry_plays_the_next_one() {
        let mut queue = queue_of(4);
        queue.jump(1);
        let removed = queue.remove_at(1);
        assert_eq!(removed.map(|t| t.title), Some("Track 1".to_string()));
        assert_eq!(queue.len(), 3);
        assert_eq!(queue.current_index(), Some(1));
        assert_eq!(
            queue.current().map(|t| t.title.clone()),
            Some("Track 2".to_string())
        );

        // Removing the last entry leaves nothing to play.
        let mut queue = queue_of(2);
        queue.jump(1);
        queue.remove_at(1);
        assert_eq!(queue.current_index(), None);
        assert_eq!(queue.next_index(), None);
    }

    #[test]
    fn moving_entry_follows_the_current_track() {
        let mut queue = queue_of(4);
        queue.jump(1);
        assert!(queue.move_entry(1, 3));
        assert_eq!(queue.current_index(), Some(3));
        assert_eq!(
            queue.current().map(|t| t.title.clone()),
            Some("Track 1".to_string())
        );
        let titles: Vec<String> = queue.tracks().iter().map(|t| t.title.clone()).collect();
        assert_eq!(titles, vec!["Track 0", "Track 2", "Track 3", "Track 1"]);
        assert!(!queue.move_entry(0, 9), "out of range moves are rejected");
    }

    #[test]
    fn insert_next_lands_right_after_the_current_entry() {
        let mut queue = queue_of(4);
        queue.jump(1);
        queue.insert_next(vec![track(90), track(91)]);
        let titles: Vec<String> = queue.tracks().iter().map(|t| t.title.clone()).collect();
        assert_eq!(
            titles,
            vec![
                "Track 0", "Track 1", "Track 90", "Track 91", "Track 2", "Track 3"
            ],
            "the new tracks must come straight after the playing entry"
        );
        assert_eq!(
            queue.current_index(),
            Some(1),
            "the current entry stays put"
        );
        assert_eq!(
            queue.current().map(|t| t.title.clone()),
            Some("Track 1".to_string())
        );
        assert_eq!(queue.next_index(), Some(2), "play-next is the first insert");
    }

    #[test]
    fn insert_next_appends_when_nothing_plays() {
        let mut queue = Queue::new();
        queue.insert_next(vec![track(1), track(2)]);
        let titles: Vec<String> = queue.tracks().iter().map(|t| t.title.clone()).collect();
        assert_eq!(titles, vec!["Track 1", "Track 2"]);

        // With entries loaded but no current (after `replace`), it still appends.
        let mut queue = queue_of(2);
        queue.replace(queue.tracks().to_vec());
        assert_eq!(queue.current_index(), None);
        queue.insert_next(vec![track(50)]);
        let titles: Vec<String> = queue.tracks().iter().map(|t| t.title.clone()).collect();
        assert_eq!(titles, vec!["Track 0", "Track 1", "Track 50"]);
        assert_eq!(
            queue.current_index(),
            Some(2),
            "insert_at makes the first inserted entry current when nothing was playing"
        );
    }

    #[test]
    fn insert_next_keeps_the_shuffle_order_and_current_valid() {
        let mut queue = queue_of(5);
        queue.set_shuffle(true);
        let order = queue.order().to_vec();
        queue.jump(order[1]);
        let current = order[2];
        queue.jump(current);
        let history_before = queue.history().to_vec();
        assert!(!history_before.is_empty(), "history must be non-trivial");

        queue.insert_next(vec![track(80)]);
        assert_eq!(queue.len(), 6);
        assert_eq!(
            queue.current_index(),
            Some(current),
            "inserting after the current entry must not move it"
        );
        assert_eq!(
            queue.current().map(|t| t.title.clone()),
            Some(format!("Track {current}"))
        );

        let mut slots = queue.order().to_vec();
        let len = slots.len();
        slots.sort_unstable();
        assert_eq!(
            slots,
            (0..len).collect::<Vec<_>>(),
            "the shuffle order must stay a permutation of every slot"
        );
        let history: Vec<usize> = queue
            .history()
            .iter()
            .map(|slot| {
                assert!(*slot < len, "history slots must stay in range");
                *slot
            })
            .collect();
        // History entries at or after the insertion point shift by one, exactly like insert_at.
        let at = current + 1;
        let expected: Vec<usize> = history_before
            .iter()
            .map(|slot| if *slot >= at { slot + 1 } else { *slot })
            .collect();
        assert_eq!(history, expected);

        // Under shuffle the new entry is queued at the tail of the shuffled order, so the
        // playing entry and what comes next are untouched.
        let pos = queue
            .order()
            .iter()
            .position(|slot| *slot == current)
            .expect("current must be in the order");
        assert_eq!(queue.next_index(), queue.order().get(pos + 1).copied());
        assert_eq!(
            queue.order().last().copied(),
            Some(current + 1),
            "the inserted slot is appended to the shuffled order"
        );
    }

    #[test]
    fn history_and_order_survive_structural_edits() {
        let mut queue = queue_of(3);
        queue.jump(0);
        queue.jump(1);
        queue.insert_at(0, vec![track(99)]);
        assert_eq!(queue.len(), 4);
        assert_eq!(
            queue.current_index(),
            Some(2),
            "current follows the inserted entries"
        );
        assert_eq!(
            queue.current().map(|t| t.title.clone()),
            Some("Track 1".to_string())
        );
        let mut order = queue.order().to_vec();
        order.sort_unstable();
        assert_eq!(order, (0..4).collect::<Vec<_>>());
        assert_eq!(
            queue.history(),
            &[1],
            "history indices shift with the insert"
        );
        assert_eq!(queue.prev_index(), Some(1));
        assert_eq!(
            queue.current().map(|t| t.title.clone()),
            Some("Track 0".to_string())
        );
    }

    #[test]
    fn leaving_random_clears_shuffle_and_manual_next_advances_in_single_mode() {
        let mut queue = queue_of(4);
        queue.set_repeat(RepeatMode::Shuffle);
        assert!(queue.shuffle());
        // Cycle back out of random: sequential must be sequential again.
        queue.set_repeat(RepeatMode::Off);
        assert!(
            !queue.shuffle(),
            "leaving random must clear the shuffle flag"
        );
        queue.jump(0);
        assert_eq!(queue.next_index(), Some(1));
        queue.set_repeat(RepeatMode::All);
        assert!(!queue.shuffle());
        queue.jump(1);
        assert_eq!(queue.next_index(), Some(2));

        // Repeat-One keeps auto-advance on the same track ...
        let mut queue = queue_of(4);
        queue.set_repeat(RepeatMode::One);
        queue.jump(2);
        assert_eq!(queue.next_index(), Some(2), "auto end repeats the track");
        // ... but a manual Next moves on (list-style, wrapping).
        assert_eq!(queue.next_index_manual(), Some(3));
        queue.jump(3);
        assert_eq!(queue.next_index_manual(), Some(0));
        // A single-track queue has nowhere else to go.
        let mut one = Queue::new();
        one.push(track(1));
        one.set_repeat(RepeatMode::One);
        assert_eq!(one.next_index_manual(), Some(0));
    }

    #[test]
    fn random_mode_owns_the_shuffle_flag_and_wraps() {
        let mut queue = queue_of(4);
        queue.set_repeat(RepeatMode::Shuffle);
        assert!(queue.shuffle(), "random implies a shuffled order");
        assert_eq!(queue.repeat(), RepeatMode::Shuffle);

        let order = queue.order().to_vec();
        queue.jump(order[0]);
        assert_eq!(queue.next_index(), Some(order[1]));
        queue.jump(*order.last().expect("order"));
        assert_eq!(
            queue.next_index(),
            Some(order[0]),
            "random wraps like the list loop"
        );

        // Turning the shuffle off cannot leave a "random" mode with a fixed
        // order: it demotes to the plain list loop.
        queue.set_shuffle(false);
        assert_eq!(queue.repeat(), RepeatMode::All);
        queue.jump(3);
        assert_eq!(queue.next_index(), Some(0));

        // The single-track loop still wins over the shuffled order.
        let mut queue = queue_of(4);
        queue.set_repeat(RepeatMode::One);
        queue.jump(2);
        assert_eq!(queue.next_index(), Some(2));
    }

    #[test]
    fn update_path_rewrites_only_the_matching_entry() {
        let mut queue = queue_of(2);
        let mut streaming = track(99);
        streaming.path = Some("/cache/streams/song.flac.part".into());
        queue.push(streaming);

        assert!(queue.update_path(
            Path::new("/cache/streams/song.flac.part"),
            Path::new("/cache/streams/song.flac")
        ));
        assert_eq!(
            queue.tracks()[2].path.as_deref(),
            Some(Path::new("/cache/streams/song.flac"))
        );
        assert_eq!(
            queue.tracks()[0].path.as_deref(),
            Some(Path::new("/music/0.flac")),
            "other queue entries must not change"
        );
        assert!(
            !queue.update_path(Path::new("/cache/missing.part"), Path::new("/cache/x")),
            "a missing old path is a no-op"
        );
    }
}

#[cfg(test)]
mod stop_after_queue_tests {
    use super::*;
    use mm_core::types::TrackId;

    fn queue_of(count: i64) -> Queue {
        let mut queue = Queue::new();
        queue.extend((0..count).map(|n| {
            let mut track = Track::local(format!("/music/{n}.flac"));
            track.id = TrackId(n);
            track.title = format!("Track {n}");
            track
        }));
        queue
    }

    #[test]
    fn stop_after_queue_stops_at_the_end_in_linear_modes_without_touching_repeat() {
        for repeat in [RepeatMode::Off, RepeatMode::All] {
            let mut queue = queue_of(3);
            queue.set_repeat(repeat);
            queue.set_stop_after_queue(true);
            assert_eq!(
                queue.repeat(),
                repeat,
                "stop-after-queue must not rewrite repeat"
            );

            queue.jump(0);
            assert_eq!(queue.next_index(), Some(1));
            queue.jump(1);
            assert_eq!(queue.next_index(), Some(2));
            queue.jump(2);
            assert_eq!(
                queue.next_index(),
                None,
                "the current pass ends at the last entry even in repeat-all"
            );
            assert_eq!(
                queue.repeat(),
                repeat,
                "repeat mode stays intact after stopping"
            );
        }
    }

    #[test]
    fn stop_after_queue_stops_repeat_one_after_the_current_track() {
        let mut queue = queue_of(3);
        queue.set_repeat(RepeatMode::One);
        queue.set_stop_after_queue(true);
        queue.jump(1);
        assert_eq!(
            queue.next_index(),
            None,
            "repeat-one must not loop when stop-after-queue is armed"
        );
        assert_eq!(queue.repeat(), RepeatMode::One);
        assert_eq!(
            queue.next_index_manual(),
            Some(2),
            "manual next ignores stop-after-queue"
        );
    }

    #[test]
    fn stop_after_queue_finishes_the_shuffled_pass_without_wrapping() {
        let mut queue = queue_of(5);
        queue.set_repeat(RepeatMode::Shuffle);
        queue.set_stop_after_queue(true);
        let order = queue.order().to_vec();
        queue.jump(order[0]);
        for window in order.windows(2) {
            assert_eq!(queue.next_index(), Some(window[1]));
            queue.jump(window[1]);
        }
        assert_eq!(
            queue.next_index(),
            None,
            "shuffle pass must stop at the end of the permutation"
        );
        assert_eq!(
            queue.next_index_manual(),
            Some(order[0]),
            "manual next still wraps in shuffle mode"
        );
    }

    #[test]
    fn stop_after_queue_can_be_toggled_off_and_manual_next_still_wraps() {
        let mut queue = queue_of(3);
        queue.set_repeat(RepeatMode::All);
        queue.set_stop_after_queue(true);
        queue.jump(2);
        assert_eq!(queue.next_index(), None);
        assert_eq!(
            queue.next_index_manual(),
            Some(0),
            "manual next wraps even with stop-after-queue enabled"
        );
        assert!(queue.stop_after_queue());
        queue.set_stop_after_queue(false);
        assert!(!queue.stop_after_queue());
        assert_eq!(
            queue.next_index(),
            Some(0),
            "normal repeat-all wrapping resumes"
        );
    }
}
