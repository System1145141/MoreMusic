//! Streaming playback stall recovery state machine (M5-07).
//!
//! Pure policy code, decoupled from the network and the player thread so it can
//! be unit-tested with an injectable clock. The app layer feeds it playback/byte
//! progress ticks and `PlayerEvent::StreamStalled` events; it answers with:
//!
//! * `Wait` while still inside the backoff window,
//! * `Refetch { attempt, backoff_ms, bypass_cache: true }` when a stream URL must
//!   be re-resolved (bypassing the provider's URL cache) and playback restarted
//!   at the stalled position,
//! * `EnterError` (explicit error state) or `SkipNextTrack` when retries are
//!   exhausted (`audio.autoNextOnStreamError` decides which).
//!
//! Retry attempts reset only once real progress is observed, so a refetch that
//! returns a still-stalled URL cannot cause an infinite re-fetch storm.

/// Tunables for [`StreamRecovery`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryConfig {
    /// Maximum re-fetch attempts before giving up on the track.
    pub max_retries: u32,
    /// First backoff delay in milliseconds (doubles per attempt).
    pub base_backoff_ms: u64,
    /// Upper bound for the exponential backoff, in milliseconds.
    pub max_backoff_ms: u64,
    /// No progress for this long counts as a stall.
    pub stall_timeout_ms: u64,
    /// When retries are exhausted, skip to the next track instead of entering
    /// the explicit error state.
    pub auto_next_on_stream_error: bool,
}

impl Default for RecoveryConfig {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_backoff_ms: 500,
            max_backoff_ms: 5_000,
            stall_timeout_ms: 10_000,
            auto_next_on_stream_error: false,
        }
    }
}

impl RecoveryConfig {
    /// Backoff delay before attempt `attempt` (1-based), capped at `max_backoff_ms`.
    pub fn backoff_ms(&self, attempt: u32) -> u64 {
        let shift = attempt.saturating_sub(1).min(16);
        let raw = self.base_backoff_ms.saturating_mul(1u64 << shift);
        raw.min(self.max_backoff_ms)
    }
}

/// Observable recovery state for UI status text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryState {
    /// Normal playback: no stall pending.
    Normal,
    /// Waiting for the backoff timer before the next re-fetch.
    Waiting { attempt: u32, until_ms: i64 },
    /// A re-fetch was issued and its result is pending.
    Refetching { attempt: u32 },
    /// Retries exhausted; explicit terminal error for this track.
    Error { reason: String },
}

/// What the app layer should do after feeding an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryAction {
    /// Nothing to do.
    None,
    /// Still buffering/waiting; check again on the next tick.
    Wait,
    /// Re-resolve the stream URL bypassing any URL cache, then restart at the
    /// last known position after `backoff_ms` (issue immediately when 0).
    Refetch {
        attempt: u32,
        backoff_ms: u64,
        position_ms: u64,
        bypass_cache: bool,
    },
    /// Enter the explicit error state and show `reason`.
    EnterError { reason: String },
    /// Automatically advance to the next track.
    SkipNextTrack,
}

/// Pure stall/refetch state machine with an injected clock (milliseconds).
#[derive(Debug, Clone)]
pub struct StreamRecovery {
    config: RecoveryConfig,
    state: RecoveryState,
    /// Attempts used since the last observed forward progress.
    attempts: u32,
    last_position_ms: u64,
    last_bytes: u64,
    last_progress_at_ms: Option<i64>,
    last_stall_position_ms: u64,
    /// True after a refetch was granted; cleared when progress resumes.
    refetch_pending: bool,
}

impl StreamRecovery {
    /// Create a fresh machine in [`RecoveryState::Normal`].
    pub fn new(config: RecoveryConfig) -> Self {
        Self {
            config,
            state: RecoveryState::Normal,
            attempts: 0,
            last_position_ms: 0,
            last_bytes: 0,
            last_progress_at_ms: None,
            last_stall_position_ms: 0,
            refetch_pending: false,
        }
    }

    #[allow(dead_code)] // part of the recovery API; used by tests/diagnostics
    /// Current configuration.
    pub fn config(&self) -> &RecoveryConfig {
        &self.config
    }

    #[allow(dead_code)] // part of the recovery API; used by tests/diagnostics
    /// Current observable state.
    pub fn state(&self) -> &RecoveryState {
        &self.state
    }

    #[allow(dead_code)] // part of the recovery API; used by tests/diagnostics
    /// Number of refetch attempts since the last forward progress.
    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    /// True while an error state is active for the current track.
    pub fn in_error(&self) -> bool {
        matches!(self.state, RecoveryState::Error { .. })
    }

    #[allow(dead_code)] // part of the recovery API; used by tests/diagnostics
    /// Reset everything for a new track.
    pub fn reset(&mut self, now_ms: i64, position_ms: u64) {
        self.state = RecoveryState::Normal;
        self.attempts = 0;
        self.last_position_ms = position_ms;
        self.last_bytes = 0;
        self.last_progress_at_ms = Some(now_ms);
        self.last_stall_position_ms = position_ms;
        self.refetch_pending = false;
    }

    /// Feed playback/byte progress at `now_ms`.
    ///
    /// Any forward movement (position or downloaded bytes) clears the attempt
    /// counter and the pending refetch. If nothing moves for
    /// `stall_timeout_ms`, this synthesises a stall even when the player did not
    /// emit one (for example a stalled download whose read has not timed out).
    pub fn observe_progress(
        &mut self,
        now_ms: i64,
        position_ms: u64,
        bytes_written: u64,
    ) -> RecoveryAction {
        if self.in_error() {
            return RecoveryAction::None;
        }
        let advanced = position_ms > self.last_position_ms || bytes_written > self.last_bytes;
        if advanced {
            self.last_position_ms = self.last_position_ms.max(position_ms);
            self.last_bytes = self.last_bytes.max(bytes_written);
            self.last_progress_at_ms = Some(now_ms);
            self.last_stall_position_ms = position_ms;
            if self.attempts > 0 || self.refetch_pending {
                tracing::info!(
                    position_ms,
                    bytes_written,
                    attempts = self.attempts,
                    "stream progress resumed; recovery counter reset"
                );
            }
            self.attempts = 0;
            self.refetch_pending = false;
            self.state = RecoveryState::Normal;
            return RecoveryAction::None;
        }
        let reference = self.last_progress_at_ms.unwrap_or(now_ms);
        let elapsed = now_ms.saturating_sub(reference).max(0) as u64;
        if elapsed >= self.config.stall_timeout_ms {
            return self.on_stall(now_ms, position_ms, "no progress before stall timeout");
        }
        if matches!(
            self.state,
            RecoveryState::Waiting { .. } | RecoveryState::Refetching { .. }
        ) {
            RecoveryAction::Wait
        } else {
            RecoveryAction::None
        }
    }

    /// Pause/idle baseline (FIX-03): move the progress timestamp to `now_ms`
    /// without counting the idle period as a stall. Called while playback is not
    /// running so a long pause does not trigger a refetch on resume.
    pub fn mark_idle(&mut self, now_ms: i64, position_ms: u64, bytes_written: u64) {
        if self.in_error() {
            return;
        }
        self.last_progress_at_ms = Some(now_ms);
        let _ = (position_ms, bytes_written);
    }

    /// Resume baseline (FIX-03): playback returned to `Playing`, restart the
    /// stall timer from the current position/byte counters without treating
    /// counters left over from before the pause as new progress.
    pub fn on_resume(&mut self, now_ms: i64, position_ms: u64, bytes_written: u64) {
        if self.in_error() {
            return;
        }
        self.last_position_ms = position_ms;
        self.last_bytes = bytes_written;
        self.last_progress_at_ms = Some(now_ms);
        self.last_stall_position_ms = position_ms;
    }

    /// Manual recovery exit from the terminal `Error` state (FIX-03): reset the
    /// counters and schedule an immediate refetch from `position_ms`.
    pub fn manual_retry(&mut self, now_ms: i64, position_ms: u64) -> RecoveryAction {
        if !self.in_error() {
            return RecoveryAction::None;
        }
        self.state = RecoveryState::Normal;
        self.attempts = 0;
        self.refetch_pending = false;
        self.last_position_ms = position_ms;
        self.last_bytes = 0;
        self.last_progress_at_ms = Some(now_ms);
        self.last_stall_position_ms = position_ms;
        self.attempts = 1;
        self.refetch_pending = true;
        self.state = RecoveryState::Refetching { attempt: 1 };
        RecoveryAction::Refetch {
            attempt: 1,
            backoff_ms: 0,
            position_ms,
            bypass_cache: true,
        }
    }

    /// Handle a detected stall (from the player's `StreamStalled` event or the
    /// timeout above). Returns the action to execute.
    pub fn on_stall(&mut self, now_ms: i64, position_ms: u64, reason: &str) -> RecoveryAction {
        if self.in_error() {
            return RecoveryAction::None;
        }
        // Already waiting/refetching for this stall episode: do not issue a
        // second refetch until the current attempt completes.
        if self.refetch_pending {
            if let RecoveryState::Waiting { until_ms, .. } = self.state {
                if now_ms < until_ms {
                    return RecoveryAction::Wait;
                }
                if let RecoveryState::Waiting { attempt, .. } = self.state {
                    self.state = RecoveryState::Refetching { attempt };
                    return RecoveryAction::Refetch {
                        attempt,
                        backoff_ms: 0,
                        position_ms: self.last_stall_position_ms.max(position_ms),
                        bypass_cache: true,
                    };
                }
            }
            return RecoveryAction::Wait;
        }
        self.attempts = self.attempts.saturating_add(1);
        self.last_stall_position_ms = position_ms;
        if self.attempts > self.config.max_retries {
            let message = format!("流式播放停滞且重试已用尽（{reason}）");
            self.state = RecoveryState::Error {
                reason: message.clone(),
            };
            tracing::warn!(
                attempts = self.attempts,
                position_ms,
                reason,
                "stream recovery exhausted"
            );
            return if self.config.auto_next_on_stream_error {
                RecoveryAction::SkipNextTrack
            } else {
                RecoveryAction::EnterError { reason: message }
            };
        }
        let attempt = self.attempts;
        let backoff = self.config.backoff_ms(attempt);
        let until = now_ms.saturating_add(backoff as i64);
        self.state = RecoveryState::Waiting {
            attempt,
            until_ms: until,
        };
        self.refetch_pending = true;
        tracing::warn!(
            attempt,
            max = self.config.max_retries,
            backoff_ms = backoff,
            position_ms,
            reason,
            "stream stalled; scheduling URL-cache-bypassing refetch"
        );
        if backoff == 0 {
            self.state = RecoveryState::Refetching { attempt };
            RecoveryAction::Refetch {
                attempt,
                backoff_ms: 0,
                position_ms: self.last_stall_position_ms,
                bypass_cache: true,
            }
        } else {
            RecoveryAction::Wait
        }
    }

    /// Tick the backoff timer; returns `Refetch` once `now_ms` reached the due time.
    pub fn tick(&mut self, now_ms: i64) -> RecoveryAction {
        if let RecoveryState::Waiting { attempt, until_ms } = self.state.clone()
            && now_ms >= until_ms
        {
            self.state = RecoveryState::Refetching { attempt };
            return RecoveryAction::Refetch {
                attempt,
                backoff_ms: 0,
                position_ms: self.last_stall_position_ms,
                bypass_cache: true,
            };
        }
        RecoveryAction::None
    }

    /// Report the result of a refetch (URL resolution / restart).
    ///
    /// On success the state returns to `Normal` but the attempt counter is only
    /// reset by real progress via [`StreamRecovery::observe_progress`]. On failure
    /// the next backoff attempt is scheduled, or the terminal error/skip action
    /// is returned when retries are exhausted.
    pub fn on_refetch_result(
        &mut self,
        now_ms: i64,
        ok: bool,
        message: Option<&str>,
        position_ms: u64,
        bytes_written: u64,
    ) -> RecoveryAction {
        if self.in_error() {
            return RecoveryAction::None;
        }
        if ok {
            self.refetch_pending = false;
            self.state = RecoveryState::Normal;
            // FIX-03: a new `.part` file starts at byte 0. Reset the baseline to
            // the new attempt's counters instead of keeping the old high-water
            // marks, otherwise bytes from 0 up to the old mark never count as
            // progress and a healthy download is mistaken for a stall.
            self.last_bytes = bytes_written;
            self.last_position_ms = position_ms;
            self.last_progress_at_ms = Some(now_ms);
            self.last_stall_position_ms = position_ms;
            return RecoveryAction::None;
        }
        let detail = message.unwrap_or("重新解析播放地址失败");
        if self.attempts >= self.config.max_retries {
            let reason = format!("流式播放重试失败：{detail}");
            self.state = RecoveryState::Error {
                reason: reason.clone(),
            };
            self.refetch_pending = false;
            return if self.config.auto_next_on_stream_error {
                RecoveryAction::SkipNextTrack
            } else {
                RecoveryAction::EnterError { reason }
            };
        }
        self.attempts = self.attempts.saturating_add(1);
        let attempt = self.attempts;
        let backoff = self.config.backoff_ms(attempt);
        self.state = RecoveryState::Waiting {
            attempt,
            until_ms: now_ms.saturating_add(backoff as i64),
        };
        self.refetch_pending = true;
        let _ = position_ms;
        RecoveryAction::Wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> RecoveryConfig {
        RecoveryConfig {
            max_retries: 3,
            base_backoff_ms: 500,
            max_backoff_ms: 2_000,
            stall_timeout_ms: 10_000,
            auto_next_on_stream_error: false,
        }
    }

    #[test]
    fn backoff_doubles_and_caps() {
        let c = cfg();
        assert_eq!(c.backoff_ms(1), 500);
        assert_eq!(c.backoff_ms(2), 1_000);
        assert_eq!(c.backoff_ms(3), 2_000);
        assert_eq!(c.backoff_ms(4), 2_000);
        assert_eq!(c.backoff_ms(0), 500);
        let default_cfg = RecoveryConfig::default();
        assert_eq!(default_cfg.backoff_ms(4), 4_000);
        assert_eq!(default_cfg.backoff_ms(5), 5_000);
    }

    #[test]
    fn stall_timeout_triggers_refetch_with_cache_bypass_and_backoff() {
        let mut rec = StreamRecovery::new(cfg());
        rec.reset(0, 1_000);
        assert_eq!(
            rec.observe_progress(5_000, 1_000, 100),
            RecoveryAction::None
        );
        // No progress for 10s from last progress (t=5000) -> stall at t=15000.
        assert_eq!(
            rec.observe_progress(14_999, 1_000, 100),
            RecoveryAction::None
        );
        let action = rec.observe_progress(15_000, 1_000, 100);
        assert_eq!(action, RecoveryAction::Wait);
        assert_eq!(
            rec.state(),
            &RecoveryState::Waiting {
                attempt: 1,
                until_ms: 15_500
            }
        );
        // Still inside backoff window.
        assert_eq!(rec.tick(15_499), RecoveryAction::None);
        let action = rec.tick(15_500);
        assert_eq!(
            action,
            RecoveryAction::Refetch {
                attempt: 1,
                backoff_ms: 0,
                position_ms: 1_000,
                bypass_cache: true,
            }
        );
        assert_eq!(rec.state(), &RecoveryState::Refetching { attempt: 1 });
    }

    #[test]
    fn player_stall_event_schedules_retry_then_escalates_to_error_or_skip() {
        let mut rec = StreamRecovery::new(cfg());
        rec.reset(0, 2_000);
        // First stall -> waiting attempt 1.
        assert_eq!(rec.on_stall(1_000, 2_000, "timeout"), RecoveryAction::Wait);
        // Duplicate stall while waiting does not increment attempts.
        assert_eq!(rec.on_stall(1_200, 2_000, "timeout"), RecoveryAction::Wait);
        assert_eq!(
            rec.tick(1_500),
            RecoveryAction::Refetch {
                attempt: 1,
                backoff_ms: 0,
                position_ms: 2_000,
                bypass_cache: true
            }
        );
        // Refetch result failed -> attempt 2 scheduled with doubled backoff.
        assert_eq!(
            rec.on_refetch_result(1_600, false, Some("HTTP 403"), 2_000, 0),
            RecoveryAction::Wait
        );
        assert_eq!(
            rec.state(),
            &RecoveryState::Waiting {
                attempt: 2,
                until_ms: 2_600
            }
        );
        assert_eq!(
            rec.tick(2_600),
            RecoveryAction::Refetch {
                attempt: 2,
                backoff_ms: 0,
                position_ms: 2_000,
                bypass_cache: true
            }
        );
        // Second refetch ok, but no progress yet: a stall again must not reset attempts.
        assert_eq!(
            rec.on_refetch_result(2_700, true, None, 2_000, 0),
            RecoveryAction::None
        );
        assert_eq!(rec.state(), &RecoveryState::Normal);
        assert_eq!(rec.attempts(), 2);
        assert_eq!(rec.on_stall(2_800, 2_000, "timeout"), RecoveryAction::Wait);
        assert_eq!(
            rec.state(),
            &RecoveryState::Waiting {
                attempt: 3,
                until_ms: 4_800
            }
        );
        assert_eq!(
            rec.tick(4_800),
            RecoveryAction::Refetch {
                attempt: 3,
                backoff_ms: 0,
                position_ms: 2_000,
                bypass_cache: true
            }
        );
        // Third refetch fails -> attempts (3) >= max (3) -> terminal.
        let action = rec.on_refetch_result(4_900, false, Some("still 403"), 2_000, 0);
        assert!(
            matches!(action, RecoveryAction::EnterError { .. }),
            "{action:?}"
        );
        assert!(rec.in_error());
        // Terminal state ignores further events.
        assert_eq!(rec.on_stall(5_000, 2_000, "timeout"), RecoveryAction::None);
        assert_eq!(
            rec.observe_progress(20_000, 5_000, 999),
            RecoveryAction::None
        );
    }

    #[test]
    fn exhaustion_skips_track_when_auto_next_enabled() {
        let mut c = cfg();
        c.auto_next_on_stream_error = true;
        c.max_retries = 1;
        let mut rec = StreamRecovery::new(c);
        rec.reset(0, 0);
        assert_eq!(rec.on_stall(100, 0, "stall"), RecoveryAction::Wait);
        assert_eq!(
            rec.tick(600),
            RecoveryAction::Refetch {
                attempt: 1,
                backoff_ms: 0,
                position_ms: 0,
                bypass_cache: true
            }
        );
        assert_eq!(
            rec.on_refetch_result(700, false, Some("404"), 0, 0),
            RecoveryAction::SkipNextTrack
        );
        assert!(rec.in_error());
    }

    #[test]
    fn progress_resets_attempts_only_when_it_actually_moves() {
        let mut c = cfg();
        c.stall_timeout_ms = 1_000;
        let mut rec = StreamRecovery::new(c);
        rec.reset(0, 100);
        rec.on_stall(0, 100, "x");
        assert_eq!(rec.attempts(), 1);
        // Same position/bytes is not progress.
        assert_eq!(rec.observe_progress(1, 100, 0), RecoveryAction::Wait);
        // Position advanced -> reset to normal and attempts 0.
        assert_eq!(rec.observe_progress(2, 500, 0), RecoveryAction::None);
        assert_eq!(rec.attempts(), 0);
        assert_eq!(rec.state(), &RecoveryState::Normal);
        // Bytes advanced alone also counts as progress.
        rec.reset(0, 0);
        assert_eq!(rec.observe_progress(10, 0, 1_000), RecoveryAction::None);
        assert_eq!(rec.observe_progress(500, 0, 1_500), RecoveryAction::None);
    }

    #[test]
    fn reset_on_new_track_clears_error_state() {
        let mut c = cfg();
        c.max_retries = 0;
        let mut rec = StreamRecovery::new(c);
        rec.reset(0, 0);
        assert!(matches!(
            rec.on_stall(1, 0, "x"),
            RecoveryAction::EnterError { .. }
        ));
        rec.reset(10, 0);
        assert!(!rec.in_error());
        assert_eq!(rec.state(), &RecoveryState::Normal);
        assert_eq!(rec.attempts(), 0);
    }

    #[test]
    fn new_part_bytes_from_zero_are_not_suppressed_by_old_high_water() {
        let mut rec = StreamRecovery::new(cfg());
        rec.reset(0, 1_000);
        // Old attempt had already downloaded 50 KB.
        assert_eq!(
            rec.observe_progress(10, 1_000, 50_000),
            RecoveryAction::None
        );
        assert_eq!(rec.on_stall(20, 1_000, "stall"), RecoveryAction::Wait);
        // Refetch succeeds with a fresh .part at byte 0.
        assert_eq!(
            rec.on_refetch_result(30, true, None, 1_000, 0),
            RecoveryAction::None
        );
        // Growth from 0 is real progress and clears the attempt counter.
        assert_eq!(rec.observe_progress(40, 1_000, 500), RecoveryAction::None);
        assert_eq!(rec.attempts(), 0);
        assert_eq!(rec.state(), &RecoveryState::Normal);
    }

    #[test]
    fn idle_pause_does_not_count_as_stall() {
        let mut rec = StreamRecovery::new(cfg());
        rec.reset(0, 1_000);
        assert_eq!(
            rec.observe_progress(5_000, 1_000, 100),
            RecoveryAction::None
        );
        // Paused for longer than stall_timeout: mark_idle keeps pushing the baseline.
        rec.mark_idle(14_000, 1_000, 100);
        assert_eq!(
            rec.observe_progress(20_000, 1_000, 100),
            RecoveryAction::None
        );
        assert_eq!(rec.state(), &RecoveryState::Normal);
    }

    #[test]
    fn resume_resets_progress_baseline() {
        let mut rec = StreamRecovery::new(cfg());
        rec.reset(0, 1_000);
        rec.observe_progress(1_000, 1_000, 500);
        // Resumed from an earlier position with a fresh part file.
        rec.on_resume(2_000, 0, 0);
        assert_eq!(rec.observe_progress(2_000, 0, 0), RecoveryAction::None);
        assert_eq!(rec.observe_progress(2_100, 300, 0), RecoveryAction::None);
    }

    #[test]
    fn manual_retry_exits_error_and_schedules_immediate_refetch() {
        let mut c = cfg();
        c.max_retries = 0;
        let mut rec = StreamRecovery::new(c);
        rec.reset(0, 0);
        assert!(matches!(
            rec.on_stall(1, 500, "x"),
            RecoveryAction::EnterError { .. }
        ));
        assert!(rec.in_error());
        let action = rec.manual_retry(10, 500);
        assert_eq!(
            action,
            RecoveryAction::Refetch {
                attempt: 1,
                backoff_ms: 0,
                position_ms: 500,
                bypass_cache: true,
            }
        );
        assert!(!rec.in_error());
        assert_eq!(rec.state(), &RecoveryState::Refetching { attempt: 1 });
        assert_eq!(rec.manual_retry(11, 500), RecoveryAction::None);
        assert_eq!(
            rec.on_refetch_result(20, true, None, 500, 0),
            RecoveryAction::None
        );
        assert_eq!(rec.state(), &RecoveryState::Normal);
    }
}
