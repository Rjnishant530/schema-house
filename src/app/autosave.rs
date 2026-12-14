//! Autosave debounce (KTD9): layout edits are saved about 1 s after the
//! last change; the save shortcut flushes immediately. One save runs at a
//! time; an edit during a save schedules another one. A failed save keeps
//! the edits dirty and is retried with a growing delay (capped at
//! [`MAX_RETRY_DELAY`]), so the exit flush still sees them.

use std::time::{Duration, Instant};

/// Quiet time before an autosave.
pub const AUTOSAVE_DELAY: Duration = Duration::from_secs(1);

/// Longest wait between retries of a failing save.
pub const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct Autosave {
    delay: Duration,
    /// Time of the last unsaved edit.
    dirty_since: Option<Instant>,
    /// A save is in flight.
    saving: bool,
    /// Flush requested (save shortcut): ignore the debounce.
    flush: bool,
    /// Consecutive failed saves.
    failures: u32,
    /// After a failure: no automatic retry before this time.
    retry_at: Option<Instant>,
}

impl Default for Autosave {
    fn default() -> Self {
        Autosave::new(AUTOSAVE_DELAY)
    }
}

impl Autosave {
    pub fn new(delay: Duration) -> Self {
        Autosave {
            delay,
            dirty_since: None,
            saving: false,
            flush: false,
            failures: 0,
            retry_at: None,
        }
    }

    /// Records an edit at `now`.
    pub fn touch(&mut self, now: Instant) {
        self.dirty_since = Some(now);
    }

    /// Asks for an immediate save of pending edits.
    pub fn request_flush(&mut self) {
        if self.dirty_since.is_some() {
            self.flush = true;
        }
    }

    /// A save is in flight.
    pub fn in_flight(&self) -> bool {
        self.saving
    }

    /// Unsaved edits exist (in memory only, or in flight).
    pub fn is_dirty(&self) -> bool {
        self.dirty_since.is_some() || self.saving
    }

    /// Whether a save should start now. When it returns true the caller
    /// must start the save and call [`Autosave::finished`] when done.
    pub fn take_due(&mut self, now: Instant) -> bool {
        if self.saving {
            return false;
        }
        let Some(since) = self.dirty_since else {
            return false;
        };
        let backing_off = self.retry_at.is_some_and(|t| now < t);
        if self.flush || (!backing_off && now.duration_since(since) >= self.delay) {
            self.dirty_since = None;
            self.flush = false;
            self.saving = true;
            true
        } else {
            false
        }
    }

    /// The in-flight save succeeded.
    pub fn finished(&mut self) {
        self.saving = false;
        self.failures = 0;
        self.retry_at = None;
    }

    /// The in-flight save failed at `now`: the edits stay dirty and are
    /// retried after a delay that doubles per consecutive failure.
    pub fn failed(&mut self, now: Instant) {
        self.saving = false;
        self.failures = self.failures.saturating_add(1);
        self.dirty_since.get_or_insert(now);
        let backoff = self
            .delay
            .saturating_mul(1 << self.failures.min(5))
            .min(MAX_RETRY_DELAY);
        self.retry_at = Some(now + backoff);
    }

    /// The in-flight save was refused (the file must be fixed or merged
    /// first): the edits stay dirty, with no backoff. The caller pauses
    /// saving until the file is usable again.
    pub fn refused(&mut self, now: Instant) {
        self.saving = false;
        self.dirty_since.get_or_insert(now);
    }

    /// Consecutive failed saves (0 after a success).
    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// Time until the pending save is due (for `request_repaint_after`).
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        if self.saving {
            return None;
        }
        let since = self.dirty_since?;
        let due = self.delay.saturating_sub(now.duration_since(since));
        let retry = self.retry_at.map_or(Duration::ZERO, |t| t - now.min(t));
        Some(due.max(retry))
    }

    /// Drops pending edits (document replaced).
    pub fn reset(&mut self) {
        self.dirty_since = None;
        self.flush = false;
        self.failures = 0;
        self.retry_at = None;
    }

    /// The developer chose to discard unsaved edits: nothing is dirty, and a
    /// save still in flight no longer counts.
    pub fn discard(&mut self) {
        self.reset();
        self.saving = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debounce_flush_and_single_flight() {
        let t0 = Instant::now();
        let mut a = Autosave::new(Duration::from_secs(1));
        assert!(!a.take_due(t0));
        a.touch(t0);
        assert!(!a.take_due(t0 + Duration::from_millis(500)));
        a.touch(t0 + Duration::from_millis(600));
        assert!(!a.take_due(t0 + Duration::from_millis(1200)));
        assert!(a.take_due(t0 + Duration::from_millis(1700)));
        // An edit during the save waits for it.
        a.touch(t0 + Duration::from_millis(1800));
        a.request_flush();
        assert!(!a.take_due(t0 + Duration::from_millis(1800)));
        a.finished();
        assert!(
            a.take_due(t0 + Duration::from_millis(1800)),
            "flush skips debounce"
        );
        a.finished();
        assert!(!a.is_dirty());
    }

    #[test]
    fn a_failed_save_stays_dirty_and_retries_with_backoff() {
        let t0 = Instant::now();
        let s = Duration::from_secs(1);
        let mut a = Autosave::new(s);
        a.touch(t0);
        assert!(a.take_due(t0 + s));
        a.failed(t0 + s);
        assert!(a.is_dirty(), "the edits are still unsaved");
        assert_eq!(a.failures(), 1);
        // 2 s backoff after the first failure (the plain 1 s debounce has
        // passed, but the retry waits).
        assert!(!a.take_due(t0 + s * 2));
        assert_eq!(a.wait(t0 + s * 2), Some(s));
        assert!(a.take_due(t0 + s * 3));
        a.failed(t0 + s * 3);
        assert!(!a.take_due(t0 + s * 6), "4 s after the second failure");
        // The save shortcut retries right away.
        a.request_flush();
        assert!(a.take_due(t0 + s * 6));
        a.finished();
        assert!(!a.is_dirty());
        assert_eq!(a.failures(), 0);
    }

    #[test]
    fn a_refused_save_stays_dirty_until_asked_again() {
        let t0 = Instant::now();
        let mut a = Autosave::new(Duration::from_secs(1));
        a.touch(t0);
        assert!(a.take_due(t0 + Duration::from_secs(1)));
        a.refused(t0 + Duration::from_secs(1));
        assert!(a.is_dirty());
        a.discard();
        assert!(!a.is_dirty());
    }
}
