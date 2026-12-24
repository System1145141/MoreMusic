//! Personal-FM session state machine.
//!
//! FM is an independent playback source: it keeps its own current track and
//! buffer, remembers the ordinary queue it replaced, and never writes FM
//! tracks into that queue. The state machine is pure so next/reject/error/exit
//! transitions can be unit tested without audio or network.

use std::collections::VecDeque;

use mm_core::{RemoteTrack, Track};

/// Personal-FM playback session.
#[derive(Debug, Default)]
pub struct FmState {
    active: bool,
    current: Option<RemoteTrack>,
    buffer: VecDeque<RemoteTrack>,
    waiting: bool,
    message: Option<String>,
    saved_queue: Vec<Track>,
    saved_index: usize,
}

impl FmState {
    /// True while FM is the active source.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// True while a next-track request is in flight.
    pub fn is_waiting(&self) -> bool {
        self.waiting
    }

    /// Current FM track.
    pub fn current(&self) -> Option<&RemoteTrack> {
        self.current.as_ref()
    }

    /// Latest FM status/error message.
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// Start a fresh session, remembering the ordinary queue and cursor.
    pub fn start(&mut self, queue: Vec<Track>, index: usize) -> bool {
        if self.active {
            return false;
        }
        self.active = true;
        self.current = None;
        self.buffer.clear();
        self.waiting = true;
        self.message = None;
        self.saved_queue = queue;
        self.saved_index = index;
        true
    }

    /// Start a fresh session even if FM was already active (re-login/restart);
    /// the previously saved ordinary queue is kept when queue is empty.
    pub fn restart(&mut self, queue: Vec<Track>, index: usize) {
        self.active = true;
        self.current = None;
        self.buffer.clear();
        self.waiting = true;
        self.message = None;
        if queue.is_empty() && !self.saved_queue.is_empty() {
            return;
        }
        self.saved_queue = queue;
        self.saved_index = index;
    }

    /// Mark a next-track request as in flight.
    pub fn mark_waiting(&mut self) {
        self.waiting = true;
    }

    /// Accept a provider response.
    ///
    /// Returns the first buffered track to play; None means the response was
    /// empty (a rejected / exhausted recommendation) and the message records
    /// why. The remaining tracks stay buffered for subsequent next requests.
    pub fn accept_tracks(&mut self, tracks: Vec<RemoteTrack>) -> Option<RemoteTrack> {
        self.waiting = false;
        if !self.active {
            return None;
        }
        if tracks.is_empty() {
            self.message = Some("FM 暂无推荐歌曲".to_string());
            return None;
        }
        self.buffer.extend(tracks);
        self.next_buffered()
    }

    /// Pop the next buffered track and make it current.
    pub fn next_buffered(&mut self) -> Option<RemoteTrack> {
        let track = self.buffer.pop_front()?;
        self.current = Some(track.clone());
        self.message = None;
        Some(track)
    }

    /// True when no buffered track is available for the next advance.
    pub fn needs_request(&self) -> bool {
        self.active && self.buffer.is_empty() && !self.waiting
    }

    /// Record that the player actually switched to this track.
    pub fn set_current(&mut self, track: RemoteTrack) {
        self.current = Some(track);
        self.message = None;
    }

    /// Record a provider/playback error; FM stays active so the user can retry.
    pub fn fail(&mut self, message: impl Into<String>) {
        self.waiting = false;
        self.message = Some(message.into());
    }

    /// Exit FM and return the ordinary queue that was saved on start.
    ///
    /// Returns None when FM was not active.
    pub fn exit(&mut self) -> Option<(Vec<Track>, usize)> {
        if !self.active {
            return None;
        }
        self.active = false;
        self.current = None;
        self.buffer.clear();
        self.waiting = false;
        self.message = None;
        let queue = std::mem::take(&mut self.saved_queue);
        let index = std::mem::take(&mut self.saved_index);
        Some((queue, index))
    }

    /// Drop FM state without restoring the saved queue (the user chose a new
    /// local or online context).
    pub fn abandon(&mut self) {
        self.active = false;
        self.current = None;
        self.buffer.clear();
        self.waiting = false;
        self.message = None;
        self.saved_queue.clear();
        self.saved_index = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(id: &str) -> RemoteTrack {
        RemoteTrack {
            id: id.to_string(),
            title: format!("FM {id}"),
            ..RemoteTrack::default()
        }
    }

    fn local(id: i64) -> Track {
        Track {
            id: mm_core::TrackId(id),
            title: format!("Local {id}"),
            ..Track::default()
        }
    }

    #[test]
    fn start_saves_the_ordinary_queue_and_waits_for_tracks() {
        let mut fm = FmState::default();
        let queue = vec![local(1), local(2)];
        assert!(fm.start(queue.clone(), 1));
        assert!(fm.is_active());
        assert!(fm.is_waiting());
        assert!(fm.current().is_none());
        assert!(!fm.start(queue, 0), "double start is ignored");
        let first = fm
            .accept_tracks(vec![remote("a"), remote("b")])
            .expect("first");
        assert_eq!(first.id, "a");
        assert!(!fm.is_waiting());
        assert_eq!(fm.current().map(|t| t.id.as_str()), Some("a"));
        let next = fm.next_buffered().expect("buffered next");
        assert_eq!(next.id, "b");
        assert!(fm.next_buffered().is_none());
        assert!(fm.needs_request());
    }

    #[test]
    fn empty_response_is_rejected_with_a_message_and_stays_active() {
        let mut fm = FmState::default();
        fm.start(vec![], 0);
        assert!(fm.accept_tracks(Vec::new()).is_none());
        assert!(fm.is_active());
        assert_eq!(fm.message(), Some("FM 暂无推荐歌曲"));
        assert!(!fm.is_waiting());
        let retry = fm.accept_tracks(vec![remote("c")]).expect("retry succeeds");
        assert_eq!(retry.id, "c");
        assert!(fm.message().is_none());
    }

    #[test]
    fn failure_keeps_the_session_for_retry() {
        let mut fm = FmState::default();
        fm.start(vec![local(1)], 0);
        fm.mark_waiting();
        fm.fail("网络失败");
        assert!(fm.is_active());
        assert!(!fm.is_waiting());
        assert_eq!(fm.message(), Some("网络失败"));
        assert!(fm.accept_tracks(vec![remote("ok")]).is_some());
    }

    #[test]
    fn exit_restores_the_saved_queue_and_abandon_does_not() {
        let mut fm = FmState::default();
        let queue = vec![local(7), local(8)];
        fm.start(queue.clone(), 1);
        fm.accept_tracks(vec![remote("a")]);
        let (restored, index) = fm.exit().expect("exit");
        assert_eq!(index, 1);
        assert_eq!(
            restored.iter().map(|t| t.id.0).collect::<Vec<_>>(),
            vec![7, 8]
        );
        assert!(!fm.is_active());
        assert!(fm.exit().is_none());

        fm.start(queue, 0);
        fm.accept_tracks(vec![remote("b")]);
        fm.abandon();
        assert!(!fm.is_active());
        assert!(fm.current().is_none());
        assert!(fm.exit().is_none());
    }
}
