//! Feather: keeps the computer awake for agents, in chats and in terminals, with the window open and
//! closed. `feather_background_windows` looks at the sessions and says whether one needs it.

use agent_settings::AgentSettings;
use agent_ui::{ScheduledJob, ThreadWork};
use feather_schedules::pause_among;
use gpui::{ActivityGuard, App, Global, Task};
use settings::Settings as _;
use std::time::{Duration, Instant};

/// How long the computer stays awake after the last session stopped to need it. One state ends a
/// moment before the next is known: a command is looked up after the turn that left it, and an agent
/// that goes on after a pause needs a moment to say so. Windows puts a computer that nobody uses to
/// sleep within seconds once nothing holds it.
const LINGER: Duration = Duration::from_secs(60);
/// Nothing says when a pause has passed, and a request that failed is made again.
const CHECK_INTERVAL: Duration = Duration::from_secs(15);

/// Whether the work of a session stops when the computer sleeps, and nobody has to do something
/// first. `jobs` are those that an idle agent still waits for.
pub fn needs_computer(work: ThreadWork, runs_commands: bool, jobs: &[ScheduledJob]) -> bool {
    match work {
        ThreadWork::Working => true,
        ThreadWork::WaitingForAnswer => false,
        ThreadWork::Idle => runs_commands || pause_among(jobs).is_some(),
    }
}

#[derive(Default)]
struct Rule {
    needed_at: Option<Instant>,
}

impl Rule {
    fn holds(&mut self, is_needed: bool, now: Instant) -> bool {
        if is_needed {
            self.needed_at = Some(now);
        }
        self.needed_at
            .is_some_and(|needed_at| now.duration_since(needed_at) < LINGER)
    }
}

#[derive(Default)]
struct KeepAwake {
    rule: Rule,
    request: Request,
    has_logged_failure: bool,
    ticker: Option<Task<()>>,
}

impl Global for KeepAwake {}

#[derive(Default)]
enum Request {
    #[default]
    None,
    Starting {
        _task: Task<()>,
    },
    Active {
        _guard: ActivityGuard,
    },
}

/// Call it after each look at the sessions. `look_again` asks for the next one.
pub fn update(is_needed: bool, look_again: fn(&mut App), cx: &mut App) {
    let is_on = AgentSettings::get_global(cx).prevent_idle_sleep;
    let now = cx.background_executor().now();
    let state = cx.default_global::<KeepAwake>();
    if !is_on {
        *state = KeepAwake::default();
        return;
    }
    if !state.rule.holds(is_needed, now) {
        state.request = Request::None;
        state.ticker = None;
        return;
    }
    if state.ticker.is_none() {
        let ticker = cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(CHECK_INTERVAL).await;
                cx.update(look_again);
            }
        });
        cx.global_mut::<KeepAwake>().ticker = Some(ticker);
    }
    if matches!(cx.global::<KeepAwake>().request, Request::None) {
        let starting = cx.prevent_idle_sleep("Agents work, or wait for their usage limit");
        let task = cx.spawn(async move |cx| {
            let result = starting.await;
            cx.update(|cx| {
                let state = cx.global_mut::<KeepAwake>();
                state.request = match result {
                    Ok(guard) => {
                        state.has_logged_failure = false;
                        Request::Active { _guard: guard }
                    }
                    Err(error) => {
                        if !std::mem::replace(&mut state.has_logged_failure, true) {
                            log::error!("could not keep the computer awake: {error:#}");
                        }
                        Request::None
                    }
                };
            });
        });
        cx.global_mut::<KeepAwake>().request = Request::Starting { _task: task };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeDelta;

    fn job(prompt: &str, recurring: bool) -> ScheduledJob {
        let now = feather_schedules::now();
        ScheduledJob::new("1a2b3c4d", "53 15 * * *", recurring, prompt, now).unwrap()
    }

    #[test]
    fn only_work_that_goes_on_by_itself_needs_the_computer() {
        let pause = ScheduledJob::limit_reset(feather_schedules::now() + TimeDelta::hours(2));
        let own_timer = job("The limit was reset, go on", false);
        let other_jobs = [job("Check the build", false), job("Check the build", true)];

        assert!(needs_computer(ThreadWork::Working, false, &[]));
        assert!(!needs_computer(ThreadWork::WaitingForAnswer, false, &[]));
        assert!(!needs_computer(ThreadWork::Idle, false, &[]));
        assert!(needs_computer(ThreadWork::Idle, true, &[]));
        assert!(needs_computer(ThreadWork::Idle, false, &[pause]));
        assert!(needs_computer(ThreadWork::Idle, false, &[own_timer]));
        assert!(!needs_computer(ThreadWork::Idle, false, &other_jobs));
    }

    #[test]
    fn there_is_no_gap_between_two_states() {
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        let mut rule = Rule::default();
        assert!(!rule.holds(false, start));
        assert!(rule.holds(true, after(10)));
        // The turn is over, and nothing is known yet of the command that it left.
        assert!(rule.holds(false, after(11)));
        assert!(rule.holds(false, after(69)));
        assert!(rule.holds(true, after(69)));
        assert!(rule.holds(false, after(128)));
        assert!(!rule.holds(false, after(129)));
        assert!(!rule.holds(false, after(200)));
        // The computer slept for hours, because the user wanted it.
        assert!(rule.holds(true, after(300)));
        assert!(!rule.holds(false, after(30_000)));
    }
}
