use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StopReason {
    /// Nobody waits for the outcome.
    Cancelled,
    RanTooLong,
    WaitedTooLong,
}

/// Measures the time that the scripts of a run use, and tells them to stop.
pub(crate) struct Clock {
    running_limit: Duration,
    waiting_limit: Duration,
    state: Mutex<ClockState>,
    changed: Condvar,
}

struct ClockState {
    /// `None` while the script waits.
    running_since: Option<Instant>,
    running: Duration,
    waiting: Duration,
    reason: Option<StopReason>,
}

impl ClockState {
    fn running_time(&self) -> Duration {
        self.running
            + self
                .running_since
                .map(|since| since.elapsed())
                .unwrap_or_default()
    }
}

impl Clock {
    pub fn new(running_limit: Duration, waiting_limit: Duration) -> Self {
        Self {
            running_limit,
            waiting_limit,
            state: Mutex::new(ClockState {
                running_since: Some(Instant::now()),
                running: Duration::ZERO,
                waiting: Duration::ZERO,
                reason: None,
            }),
            changed: Condvar::new(),
        }
    }

    pub fn cancel(&self) {
        self.state
            .lock()
            .reason
            .get_or_insert(StopReason::Cancelled);
        self.changed.notify_all();
    }

    /// Why the script has to stop, which stays the same from then on.
    pub fn stop_reason(&self) -> Option<StopReason> {
        let mut state = self.state.lock();
        if state.reason.is_none() && state.running_time() > self.running_limit {
            state.reason = Some(StopReason::RanTooLong);
        }
        state.reason
    }

    /// Whether the script still runs, although it was told to stop long ago.
    pub fn is_overdue(&self, patience: Duration) -> bool {
        self.state.lock().running_time() > self.running_limit + patience
    }

    /// Waits for the time, for the end of the limit or for `cancel`.
    pub fn wait(&self, duration: Duration) {
        let mut state = self.state.lock();
        state.running = state.running_time();
        state.running_since = None;
        let started = Instant::now();
        let allowed = self.waiting_limit.saturating_sub(state.waiting);
        let deadline = started + duration.min(allowed);
        while state.reason.is_none() && !self.changed.wait_until(&mut state, deadline).timed_out() {
        }
        state.waiting += started.elapsed();
        if duration > allowed {
            state.reason.get_or_insert(StopReason::WaitedTooLong);
        }
        state.running_since = Some(Instant::now());
    }

    pub fn describe(&self, reason: StopReason) -> String {
        match reason {
            StopReason::Cancelled => "The script was cancelled".to_string(),
            StopReason::RanTooLong => format!(
                "The script ran longer than {} and was stopped",
                describe_duration(self.running_limit)
            ),
            StopReason::WaitedTooLong => format!(
                "The script waited longer than {} and was stopped",
                describe_duration(self.waiting_limit)
            ),
        }
    }
}

pub(crate) fn describe_duration(duration: Duration) -> String {
    if duration.subsec_millis() == 0 {
        format!("{} s", duration.as_secs())
    } else {
        format!("{} ms", duration.as_millis())
    }
}
