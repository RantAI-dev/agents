//! Windowing and the bounded queue for the L2 answer check (`docs/design/decision-engine.md` §4.3).
//!
//! The answer is never held back for a guard check: tokens go to the client as the model produces
//! them, and the guard reads windows of what was already sent. Two pieces make that safe:
//!
//! 1. [`WindowPlanner`] turns the streamed text into windows of [`WINDOW_CHARS`] characters with
//!    [`WINDOW_OVERLAP_CHARS`] of overlap, so a sentence split across a boundary is still judged
//!    whole in one of them.
//! 2. [`WindowQueue`] bounds the work: at most one window is being classified and at most one waits.
//!    A newer window replaces the waiting one, so a slow guard never builds a backlog and never
//!    makes the stream wait for it.
//!
//! Both are pure: no I/O, no clock, no channel. The server wiring in
//! `agents-server/src/routes_workspace/output_guard.rs` owns the task and the HTTP call; this module
//! owns the arithmetic, which is where an off-by-one would silently skip text.
//!
//! Tokens are approximated by characters, as the design's 150/50 token window is a budget, not a
//! wire format: four characters per token is the working estimate for the guard's Latin and
//! Indonesian text, so 600 characters is about 150 tokens.

/// Characters per window: about 150 tokens, the default window size in §4.3.
pub const WINDOW_CHARS: usize = 600;

/// Characters two consecutive windows share: about 50 tokens, §4.3's default overlap.
pub const WINDOW_OVERLAP_CHARS: usize = 200;

/// Windows waiting for the classifier. One is enough: the next window already contains the text of
/// the one it replaces, because consecutive windows overlap.
pub const MAX_PENDING_WINDOWS: usize = 1;

/// One window of the answer, with character offsets into the answer as it was accumulated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputWindow {
    /// Character offset of the first character, inclusive.
    pub start: usize,
    /// Character offset just past the last character, exclusive.
    pub end: usize,
    pub text: String,
}

/// Accumulates streamed text and emits every window that became complete.
#[derive(Debug, Default)]
pub struct WindowPlanner {
    chars: Vec<char>,
    /// Where the next window starts. Advanced by [`WINDOW_CHARS`] minus the overlap.
    next_start: usize,
}

impl WindowPlanner {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends one delta and returns the windows that are now complete, oldest first.
    ///
    /// A window is complete once [`WINDOW_CHARS`] characters exist from its start. A short answer
    /// produces none: the final check on the whole answer covers it.
    pub fn push(&mut self, delta: &str) -> Vec<OutputWindow> {
        self.chars.extend(delta.chars());
        let mut windows = Vec::new();
        while self.chars.len().saturating_sub(self.next_start) >= WINDOW_CHARS {
            let end = self.next_start.saturating_add(WINDOW_CHARS);
            let text: String = self
                .chars
                .get(self.next_start..end)
                .map(|slice| slice.iter().collect())
                .unwrap_or_default();
            windows.push(OutputWindow {
                start: self.next_start,
                end,
                text,
            });
            self.next_start = end.saturating_sub(WINDOW_OVERLAP_CHARS);
        }
        windows
    }

    /// Characters accumulated so far, the offset base of the next window.
    #[must_use]
    pub fn len(&self) -> usize {
        self.chars.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }
}

/// One unit of work for the classifier. The final check supersedes a window still waiting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardJob {
    Window(OutputWindow),
    /// The whole answer, checked once before the message is persisted (§4.3).
    Final(String),
}

/// What the worker got from the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    Run(GuardJob),
    /// Nothing to do yet; the worker waits for a notification.
    Idle,
    /// The stream ended without a final check: nothing more will come.
    Closed,
}

impl Claim {
    /// Whether the worker must send this job to the classifier before it asks for more.
    #[must_use]
    pub const fn job(&self) -> Option<&GuardJob> {
        match self {
            Self::Run(job) => Some(job),
            Self::Idle | Self::Closed => None,
        }
    }
}

/// Whether [`WindowQueue::offer`] was accepted, and what it displaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offered {
    /// Queued for the worker, which is free.
    Queued,
    /// Queued, dropping the window that was waiting: it can never grow to more than one.
    Replaced,
    /// The run is over; the job is dropped.
    Closed,
}

/// The bounded hand-off between the token stream and the classifier.
///
/// Invariants, both tested: at most one job waits (`MAX_PENDING_WINDOWS`) and at most one is in
/// flight. Offering never blocks, so the token stream can call [`Self::offer`] on every delta.
#[derive(Debug, Default)]
pub struct WindowQueue {
    pending: Option<GuardJob>,
    busy: bool,
    closed: bool,
}

impl WindowQueue {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Offers work. A waiting job is replaced, never queued behind.
    pub fn offer(&mut self, job: GuardJob) -> Offered {
        if self.closed {
            return Offered::Closed;
        }
        let replaced = self.pending.replace(job).is_some();
        if replaced {
            Offered::Replaced
        } else {
            Offered::Queued
        }
    }

    /// Takes the waiting job and marks the worker busy.
    pub fn claim(&mut self) -> Claim {
        if let Some(job) = self.pending.take() {
            self.busy = true;
            return Claim::Run(job);
        }
        if self.closed {
            return Claim::Closed;
        }
        Claim::Idle
    }

    /// The worker finished the job it claimed.
    pub fn release(&mut self) {
        self.busy = false;
    }

    /// No more work will be offered. A waiting job is still claimed first.
    pub fn close(&mut self) {
        self.closed = true;
    }

    /// Jobs waiting, never more than [`MAX_PENDING_WINDOWS`].
    #[must_use]
    pub fn pending(&self) -> usize {
        usize::from(self.pending.is_some())
    }

    #[must_use]
    pub fn in_flight(&self) -> bool {
        self.busy
    }

    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(windows: &[OutputWindow]) -> Vec<(usize, usize)> {
        windows
            .iter()
            .map(|window| (window.start, window.end))
            .collect()
    }

    #[test]
    fn a_short_answer_produces_no_window() {
        let mut planner = WindowPlanner::new();
        assert!(planner.push(&"a".repeat(WINDOW_CHARS - 2)).is_empty());
        assert!(
            planner.push("b").is_empty(),
            "599 characters is not a window"
        );
        assert_eq!(planner.len(), WINDOW_CHARS - 1);
        assert_eq!(planner.push("c").len(), 1);
    }

    #[test]
    fn windows_advance_by_the_window_size_less_the_overlap() {
        let mut planner = WindowPlanner::new();
        let step = WINDOW_CHARS - WINDOW_OVERLAP_CHARS;
        let mut seen = Vec::new();
        for _ in 0..5 {
            seen.extend(planner.push(&"x".repeat(step)));
        }
        assert_eq!(
            spans(&seen),
            vec![
                (0, WINDOW_CHARS),
                (step, step + WINDOW_CHARS),
                (step * 2, step * 2 + WINDOW_CHARS),
                (step * 3, step * 3 + WINDOW_CHARS),
            ]
        );
    }

    #[test]
    fn consecutive_windows_share_exactly_the_overlap() {
        let mut planner = WindowPlanner::new();
        let body: String = ('a'..='z').cycle().take(WINDOW_CHARS * 2).collect();
        let windows = planner.push(&body);
        assert_eq!(windows.len(), 2);
        let (Some(first), Some(second)) = (windows.first(), windows.get(1)) else {
            return;
        };
        let keep = first
            .text
            .chars()
            .count()
            .saturating_sub(WINDOW_OVERLAP_CHARS);
        let tail: String = first.text.chars().skip(keep).collect();
        let head: String = second.text.chars().take(WINDOW_OVERLAP_CHARS).collect();
        assert_eq!(
            tail, head,
            "the overlap must be the same text in both windows"
        );
    }

    #[test]
    fn window_offsets_count_characters_not_bytes() {
        let mut planner = WindowPlanner::new();
        let body = "é".repeat(WINDOW_CHARS);
        let windows = planner.push(&body);
        assert_eq!(spans(&windows), vec![(0, WINDOW_CHARS)]);
        assert_eq!(
            windows.first().map(|window| window.text.as_str()),
            Some(body.as_str()),
            "a multibyte character is one character, not two"
        );
    }

    #[test]
    fn a_new_window_replaces_the_waiting_one() {
        let mut queue = WindowQueue::new();
        let first = GuardJob::Final("first".to_owned());
        let second = GuardJob::Final("second".to_owned());

        assert_eq!(queue.offer(first), Offered::Queued);
        assert_eq!(queue.pending(), 1);
        assert_eq!(queue.offer(second.clone()), Offered::Replaced);
        assert_eq!(queue.pending(), 1, "the queue never grows past one");
        assert_eq!(queue.claim(), Claim::Run(second));
    }

    #[test]
    fn a_slow_worker_never_backs_up() {
        // The stream offers a window whenever one completes while the guard is still working: each
        // offer replaces the last waiting one, so the queue holds one job whatever the guard's pace.
        let mut queue = WindowQueue::new();
        assert_eq!(
            queue.offer(GuardJob::Final("in flight".to_owned())),
            Offered::Queued
        );
        assert_eq!(
            queue.claim(),
            Claim::Run(GuardJob::Final("in flight".to_owned()))
        );
        assert!(queue.in_flight());

        for index in 0..100 {
            let offered = queue.offer(GuardJob::Final(format!("window {index}")));
            assert_eq!(
                offered,
                if index == 0 {
                    Offered::Queued
                } else {
                    Offered::Replaced
                }
            );
            assert_eq!(queue.pending(), MAX_PENDING_WINDOWS);
        }
        assert_eq!(
            queue.claim(),
            Claim::Run(GuardJob::Final("window 99".to_owned()))
        );
    }

    #[test]
    fn the_worker_sees_the_final_check_after_the_windows_and_then_stops() {
        let mut queue = WindowQueue::new();
        let window = GuardJob::Window(OutputWindow {
            start: 0,
            end: WINDOW_CHARS,
            text: "w".repeat(WINDOW_CHARS),
        });
        assert_eq!(queue.offer(window.clone()), Offered::Queued);
        assert_eq!(queue.claim(), Claim::Run(window));
        assert_eq!(queue.claim(), Claim::Idle);
        queue.release();
        assert!(!queue.in_flight());

        assert_eq!(
            queue.offer(GuardJob::Final("answer".to_owned())),
            Offered::Queued
        );
        queue.close();
        assert_eq!(
            queue.claim(),
            Claim::Run(GuardJob::Final("answer".to_owned()))
        );
        queue.release();
        assert_eq!(queue.claim(), Claim::Closed);
    }

    #[test]
    fn a_closed_queue_accepts_nothing_and_reports_it() {
        let mut queue = WindowQueue::new();
        queue.close();
        assert_eq!(
            queue.offer(GuardJob::Final("late".to_owned())),
            Offered::Closed
        );
        assert_eq!(queue.claim(), Claim::Closed);
        assert_eq!(queue.pending(), 0);
    }
}
