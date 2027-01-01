//! Feather: decides what happens to a window that was closed while its agents worked. It knows no
//! window and no process, only what the sessions of the window do at each check.

use agent_ui::{KeptRunning, ThreadWork};
use collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// How long everything must be quiet before the agents end.
pub const IDLE_TIME: Duration = Duration::from_secs(60);
/// How long a command runs by itself before it is named. An agent that is done often needs a moment
/// to end its last one, and Claude Code asks the Git remotes and runs a status line on its own.
const COMMANDS_SETTLE_TIME: Duration = Duration::from_secs(30);
/// An agent plans its jobs one after the other.
const JOBS_SETTLE_TIME: Duration = Duration::from_secs(10);
/// What an agent waits for can come at once.
const KEEP_SETTLE_TIME: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionReport {
    pub id: u64,
    pub work: ThreadWork,
    /// The commands that the agent left running. Only an idle session reports them.
    pub commands: Vec<String>,
    /// The jobs that an idle agent waits for. They run only while its process runs.
    pub jobs: Vec<WaitingJob>,
    /// Who wants the session to go on while its agent is idle, whatever it does now.
    pub kept: KeptRunning,
    /// Whether no other session can share the process of its agent, as in a terminal.
    pub has_own_process: bool,
}

impl SessionReport {
    fn is_done(&self) -> bool {
        self.work == ThreadWork::Idle
            && self.commands.is_empty()
            && self.jobs.is_empty()
            && !self.kept.is_kept()
    }

    /// What the agent of an idle session waits for by its own words.
    fn reason_of_agent(&self) -> Option<&str> {
        let keep = self.kept.by_agent.as_ref()?;
        (self.work == ThreadWork::Idle).then_some(keep.reason.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitingJob {
    /// The same for every run of a job, unlike its time.
    pub name: String,
    /// The name with the time, for the user.
    pub text: String,
    /// The pause at the usage limit. The user has read of it when it began.
    pub is_limit_reset: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Tell the user that this session waits.
    AskForAnswer(u64),
    /// Nobody answered in time: end this session.
    GiveUp(u64),
    /// Name the commands that are the only thing left.
    ShowCommands(Vec<String>),
    /// Name the jobs that an agent waits for.
    ShowJobs(Vec<String>),
    /// Say that the agents of these sessions keep them.
    ShowKept(Vec<u64>),
    /// This session is done, and the window goes on for others.
    End(u64),
    /// Everything is done: remove the window.
    Close,
}

/// One hidden window.
#[derive(Debug, Default)]
pub struct WindowWatch {
    idle_since: Option<Instant>,
    /// Since when each session with a process of its own is done.
    done_since: HashMap<u64, Instant>,
    commands_since: HashMap<String, Instant>,
    jobs_since: Option<Instant>,
    kept_since: Option<Instant>,
    waiting_since: HashMap<u64, Instant>,
    shown_commands: HashSet<String>,
    shown_jobs: HashSet<String>,
    /// The sessions that their agents keep, with the reasons. A later end is no news.
    shown_reasons: HashSet<(u64, String)>,
    ended_sessions: HashSet<u64>,
    /// A session was ended on purpose, and nothing has worked since.
    skips_idle_time: bool,
    /// The sessions that were done when the window closed, and have not worked since. The user has
    /// closed the window on what they left, so it is no news.
    done_at_closing: HashSet<u64>,
}

impl WindowWatch {
    /// `at_closing` is what the sessions did when the window closed.
    pub fn new(at_closing: &[SessionReport]) -> Self {
        Self {
            done_at_closing: at_closing
                .iter()
                .filter(|session| session.work == ThreadWork::Idle)
                .map(|session| session.id)
                .collect(),
            // The user was there when the agent said it.
            shown_reasons: at_closing
                .iter()
                .filter_map(|session| {
                    let keep = session.kept.by_agent.as_ref()?;
                    Some((session.id, keep.reason.clone()))
                })
                .collect(),
            ..Self::default()
        }
    }

    /// `answer_limit` is `None` when an agent may wait forever.
    pub fn check(
        &mut self,
        sessions: &[SessionReport],
        answer_limit: Option<Duration>,
        now: Instant,
    ) -> Vec<Step> {
        let mut steps = Vec::new();
        self.waiting_since.retain(|id, _| {
            sessions
                .iter()
                .any(|session| session.id == *id && session.work == ThreadWork::WaitingForAnswer)
        });
        for session in self.live_sessions(sessions) {
            if session.work != ThreadWork::WaitingForAnswer {
                continue;
            }
            match self.waiting_since.get(&session.id) {
                None => {
                    self.waiting_since.insert(session.id, now);
                    steps.push(Step::AskForAnswer(session.id));
                }
                Some(since) => {
                    if answer_limit.is_some_and(|limit| now.duration_since(*since) >= limit) {
                        self.end_session(session.id);
                        steps.push(Step::GiveUp(session.id));
                    }
                }
            }
        }

        let sessions = self.live_sessions(sessions);
        steps.extend(self.done_sessions(&sessions, now));
        for session in &sessions {
            if session.work != ThreadWork::Idle {
                self.done_at_closing.remove(&session.id);
            } else if self.done_at_closing.contains(&session.id) {
                // Some of it can show only later, such as jobs that are read meanwhile.
                self.shown_jobs
                    .extend(session.jobs.iter().map(|job| job.name.clone()));
                self.shown_commands.extend(session.commands.iter().cloned());
            }
        }
        if sessions
            .iter()
            .any(|session| session.work != ThreadWork::Idle)
        {
            self.idle_since = None;
            self.commands_since.clear();
            self.jobs_since = None;
            self.kept_since = None;
            if sessions
                .iter()
                .any(|session| session.work == ThreadWork::Working)
            {
                self.skips_idle_time = false;
            }
            return steps;
        }

        let commands = commands_of(&sessions);
        let jobs = sessions
            .iter()
            .flat_map(|session| &session.jobs)
            .collect::<Vec<_>>();
        self.commands_since
            .retain(|name, _| commands.contains(name));
        if sessions.iter().any(|session| !session.is_done()) {
            self.idle_since = None;
            steps.extend(self.news_about_keeps(&sessions, now));
            let mut lasting = Vec::new();
            for command in commands {
                let since = *self.commands_since.entry(command.clone()).or_insert(now);
                if now.duration_since(since) >= COMMANDS_SETTLE_TIME {
                    lasting.push(command);
                }
            }
            if lasting
                .iter()
                .any(|command| !self.shown_commands.contains(command))
            {
                self.shown_commands.extend(lasting.iter().cloned());
                steps.push(Step::ShowCommands(lasting));
            }
            if jobs.is_empty() {
                self.jobs_since = None;
                return steps;
            }
            let jobs_since = *self.jobs_since.get_or_insert(now);
            let named = jobs
                .iter()
                .filter(|job| !job.is_limit_reset)
                .collect::<Vec<_>>();
            if now.duration_since(jobs_since) >= JOBS_SETTLE_TIME
                && named.iter().any(|job| !self.shown_jobs.contains(&job.name))
            {
                self.shown_jobs
                    .extend(named.iter().map(|job| job.name.clone()));
                steps.push(Step::ShowJobs(
                    named.iter().map(|job| job.text.clone()).collect(),
                ));
            }
            return steps;
        }

        self.jobs_since = None;
        self.kept_since = None;
        let idle_since = *self.idle_since.get_or_insert(now);
        let idle_time = if self.skips_idle_time {
            Duration::ZERO
        } else {
            IDLE_TIME
        };
        // A session that ends in this check still saves what its cancelled turn left.
        if steps.is_empty() && now.duration_since(idle_since) >= idle_time {
            steps.push(Step::Close);
        }
        steps
    }

    /// The sessions that end alone. Nobody sees or can stop one that stays with the others, and its
    /// process would stay as long as they do. A process that others share ends by its own limit.
    fn done_sessions(&mut self, sessions: &[SessionReport], now: Instant) -> Vec<Step> {
        self.done_since.retain(|id, _| {
            sessions
                .iter()
                .any(|session| session.id == *id && session.is_done())
        });
        // The window ends soon with all that is in it.
        let goes_on = sessions.iter().any(|session| !session.is_done());
        let mut ended = Vec::new();
        for session in sessions {
            if !session.has_own_process || !session.is_done() {
                continue;
            }
            let since = *self.done_since.entry(session.id).or_insert(now);
            if goes_on && now.duration_since(since) >= IDLE_TIME {
                ended.push(Step::End(session.id));
            }
        }
        ended
    }

    fn news_about_keeps(&mut self, sessions: &[SessionReport], now: Instant) -> Option<Step> {
        let kept = sessions
            .iter()
            .filter_map(|session| Some((session.id, session.reason_of_agent()?.to_string())))
            .collect::<Vec<_>>();
        if kept.is_empty() {
            self.kept_since = None;
            return None;
        }
        let since = *self.kept_since.get_or_insert(now);
        let is_news = kept.iter().any(|kept| !self.shown_reasons.contains(kept));
        if !is_news || now.duration_since(since) < KEEP_SETTLE_TIME {
            return None;
        }
        self.shown_reasons.extend(kept.iter().cloned());
        Some(Step::ShowKept(kept.into_iter().map(|(id, _)| id).collect()))
    }

    /// The user, or a limit, ended this session. It does not count any more, whatever its agent
    /// still says.
    pub fn end_session(&mut self, id: u64) {
        self.ended_sessions.insert(id);
        self.skips_idle_time = true;
    }

    pub fn has_ended(&self, id: u64) -> bool {
        self.ended_sessions.contains(&id)
    }

    fn live_sessions(&self, sessions: &[SessionReport]) -> Vec<SessionReport> {
        sessions
            .iter()
            .filter(|session| !self.ended_sessions.contains(&session.id))
            .cloned()
            .collect()
    }
}

fn commands_of(sessions: &[SessionReport]) -> Vec<String> {
    let mut commands = Vec::<String>::new();
    for command in sessions.iter().flat_map(|session| &session.commands) {
        if !commands.contains(command) {
            commands.push(command.clone());
        }
    }
    commands
}

/// Whether a window with these sessions stays alive when the user closes it.
pub fn keeps_window_alive(sessions: &[SessionReport]) -> bool {
    working_sessions(sessions) > 0
}

/// How many of the sessions work, wait for the user or for a job, left commands running, or are
/// kept running.
pub fn working_sessions(sessions: &[SessionReport]) -> usize {
    sessions.iter().filter(|session| !session.is_done()).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_ui::AgentKeep;
    use chrono::{Local, TimeDelta};

    const LIMIT: Option<Duration> = Some(Duration::from_secs(30 * 60));

    const NOTHING: [Step; 0] = [];

    fn session(id: u64, work: ThreadWork) -> SessionReport {
        SessionReport {
            id,
            work,
            commands: Vec::new(),
            jobs: Vec::new(),
            kept: KeptRunning::default(),
            has_own_process: false,
        }
    }

    fn in_terminal(report: SessionReport) -> SessionReport {
        SessionReport {
            has_own_process: true,
            ..report
        }
    }

    fn kept_by_user(id: u64) -> SessionReport {
        SessionReport {
            kept: KeptRunning {
                by_user: true,
                by_agent: None,
            },
            ..session(id, ThreadWork::Idle)
        }
    }

    fn kept_by_agent(id: u64, reason: &str) -> SessionReport {
        SessionReport {
            kept: KeptRunning {
                by_user: false,
                by_agent: Some(AgentKeep {
                    reason: reason.into(),
                    until: Local::now() + TimeDelta::hours(1),
                }),
            },
            ..session(id, ThreadWork::Idle)
        }
    }

    fn with_job(id: u64, name: &str, time: &str) -> SessionReport {
        SessionReport {
            jobs: vec![WaitingJob {
                name: name.into(),
                text: format!("{name}, {time}"),
                is_limit_reset: false,
            }],
            ..session(id, ThreadWork::Idle)
        }
    }

    fn with_commands(id: u64, commands: &[&str]) -> SessionReport {
        SessionReport {
            commands: commands.iter().map(|name| name.to_string()).collect(),
            ..session(id, ThreadWork::Idle)
        }
    }

    fn after(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    #[test]
    fn test_a_window_stays_alive_only_for_work() {
        assert!(!keeps_window_alive(&[]));
        assert!(!keeps_window_alive(&[session(1, ThreadWork::Idle)]));
        for work in [ThreadWork::Working, ThreadWork::WaitingForAnswer] {
            assert!(keeps_window_alive(&[
                session(1, ThreadWork::Idle),
                session(2, work)
            ]));
        }
        assert!(keeps_window_alive(&[with_commands(1, &["npm run dev"])]));
        assert_eq!(
            working_sessions(&[
                session(1, ThreadWork::Working),
                session(2, ThreadWork::Idle),
                with_commands(3, &["vite"]),
            ]),
            2
        );
    }

    #[test]
    fn test_the_window_closes_after_a_minute_of_rest() {
        let start = Instant::now();
        let mut watch = WindowWatch::default();
        let working = [session(1, ThreadWork::Working)];
        let idle = [session(1, ThreadWork::Idle)];
        assert_eq!(watch.check(&working, LIMIT, start), NOTHING);
        assert_eq!(watch.check(&working, LIMIT, after(start, 7200)), NOTHING);
        assert_eq!(watch.check(&idle, LIMIT, after(start, 7205)), NOTHING);
        assert_eq!(watch.check(&idle, LIMIT, after(start, 7260)), NOTHING);
        assert_eq!(watch.check(&idle, LIMIT, after(start, 7265)), [Step::Close]);
        // A close that did not work is tried again.
        assert_eq!(watch.check(&idle, LIMIT, after(start, 7270)), [Step::Close]);
    }

    #[test]
    fn test_new_work_starts_the_minute_again() {
        let start = Instant::now();
        let mut watch = WindowWatch::default();
        let working = [
            session(1, ThreadWork::Idle),
            session(2, ThreadWork::Working),
        ];
        let idle = [session(1, ThreadWork::Idle), session(2, ThreadWork::Idle)];
        assert_eq!(watch.check(&idle, LIMIT, start), NOTHING);
        assert_eq!(watch.check(&working, LIMIT, after(start, 55)), NOTHING);
        assert_eq!(watch.check(&idle, LIMIT, after(start, 60)), NOTHING);
        assert_eq!(watch.check(&idle, LIMIT, after(start, 115)), NOTHING);
        assert_eq!(watch.check(&idle, LIMIT, after(start, 120)), [Step::Close]);
    }

    #[test]
    fn test_commands_are_named_once_and_keep_the_window() {
        let start = Instant::now();
        let mut watch = WindowWatch::default();
        let left = [with_commands(1, &["npm run dev", "vite"])];
        assert_eq!(watch.check(&left, LIMIT, start), NOTHING);
        assert_eq!(watch.check(&left, LIMIT, after(start, 25)), NOTHING);
        assert_eq!(
            watch.check(&left, LIMIT, after(start, 30)),
            [Step::ShowCommands(vec![
                "npm run dev".into(),
                "vite".into()
            ])]
        );
        // There is no time limit.
        assert_eq!(watch.check(&left, LIMIT, after(start, 1_000_000)), NOTHING);

        let done = [session(1, ThreadWork::Idle)];
        assert_eq!(watch.check(&done, LIMIT, after(start, 1_000_005)), NOTHING);
        assert_eq!(
            watch.check(&done, LIMIT, after(start, 1_000_065)),
            [Step::Close]
        );
    }

    #[test]
    fn test_a_job_that_waits_keeps_the_window_without_a_limit() {
        let start = Instant::now();
        let mut watch = WindowWatch::default();
        let waits = [with_job(1, "Check the build", "today at 15:10")];
        assert!(keeps_window_alive(&waits));
        assert_eq!(watch.check(&waits, LIMIT, start), NOTHING);
        assert_eq!(
            watch.check(&waits, LIMIT, after(start, 10)),
            [Step::ShowJobs(vec![
                "Check the build, today at 15:10".into()
            ])]
        );
        assert_eq!(watch.check(&waits, LIMIT, after(start, 1_000_000)), NOTHING);

        // A loop that plans its next run is no news.
        let working = [session(1, ThreadWork::Working)];
        watch.check(&working, LIMIT, after(start, 1_000_005));
        let waits_again = [with_job(1, "Check the build", "today at 15:30")];
        for seconds in [1_000_010, 1_000_020, 1_000_100] {
            assert_eq!(
                watch.check(&waits_again, LIMIT, after(start, seconds)),
                NOTHING
            );
        }

        let done = [session(1, ThreadWork::Idle)];
        assert_eq!(watch.check(&done, LIMIT, after(start, 1_000_200)), NOTHING);
        assert_eq!(
            watch.check(&done, LIMIT, after(start, 1_000_260)),
            [Step::Close]
        );
    }

    #[test]
    fn test_stopping_an_agent_that_waits_for_a_job_closes_the_window() {
        let start = Instant::now();
        let mut watch = WindowWatch::default();
        let waits = [with_job(1, "Check the build", "every hour at :23")];
        watch.check(&waits, LIMIT, start);
        watch.end_session(1);
        assert_eq!(watch.check(&waits, LIMIT, after(start, 5)), [Step::Close]);
    }

    #[test]
    fn test_a_session_that_the_user_keeps_stays_without_a_toast() {
        let start = Instant::now();
        let mut watch = WindowWatch::new(&[session(1, ThreadWork::Working)]);
        let kept = [kept_by_user(1), session(2, ThreadWork::Idle)];
        assert_eq!(working_sessions(&kept), 1);
        for seconds in [0, 10, 60, 1_000_000] {
            assert_eq!(watch.check(&kept, LIMIT, after(start, seconds)), NOTHING);
        }

        // The user turned the switch off elsewhere, and the ordinary minute begins.
        let idle = [session(1, ThreadWork::Idle), session(2, ThreadWork::Idle)];
        assert_eq!(watch.check(&idle, LIMIT, after(start, 1_000_005)), NOTHING);
        assert_eq!(watch.check(&idle, LIMIT, after(start, 1_000_060)), NOTHING);
        assert_eq!(
            watch.check(&idle, LIMIT, after(start, 1_000_065)),
            [Step::Close]
        );
    }

    #[test]
    fn test_an_agent_that_keeps_its_session_after_the_closing_is_named_once() {
        let start = Instant::now();
        let working = [session(1, ThreadWork::Working), kept_by_user(2)];
        let mut watch = WindowWatch::new(&working);
        assert_eq!(watch.check(&working, LIMIT, start), NOTHING);
        let kept = [kept_by_agent(1, "waits for a message"), kept_by_user(2)];
        assert_eq!(watch.check(&kept, LIMIT, after(start, 5)), NOTHING);
        assert_eq!(
            watch.check(&kept, LIMIT, after(start, 15)),
            [Step::ShowKept(vec![1])]
        );
        // Its next turn keeps it for the same reason.
        assert_eq!(watch.check(&working, LIMIT, after(start, 100)), NOTHING);
        assert_eq!(watch.check(&kept, LIMIT, after(start, 105)), NOTHING);
        assert_eq!(watch.check(&kept, LIMIT, after(start, 1000)), NOTHING);
        let other = [kept_by_agent(1, "waits for the review"), kept_by_user(2)];
        assert_eq!(
            watch.check(&other, LIMIT, after(start, 1005)),
            [Step::ShowKept(vec![1])]
        );

        watch.end_session(1);
        assert_eq!(watch.check(&other, LIMIT, after(start, 1010)), NOTHING);
        watch.end_session(2);
        assert_eq!(
            watch.check(&other, LIMIT, after(start, 1015)),
            [Step::Close]
        );
    }

    #[test]
    fn test_a_session_that_nobody_keeps_ends_beside_a_kept_one() {
        let start = Instant::now();
        let working = [
            in_terminal(session(1, ThreadWork::Working)),
            in_terminal(kept_by_user(2)),
            // Its process can be shared.
            session(3, ThreadWork::Idle),
        ];
        let done = [
            in_terminal(session(1, ThreadWork::Idle)),
            working[1].clone(),
            working[2].clone(),
        ];
        let mut watch = WindowWatch::new(&working);
        assert_eq!(watch.check(&working, LIMIT, start), NOTHING);
        assert_eq!(watch.check(&done, LIMIT, after(start, 5)), NOTHING);
        assert_eq!(watch.check(&done, LIMIT, after(start, 60)), NOTHING);
        // New work starts the minute again.
        assert_eq!(watch.check(&working, LIMIT, after(start, 65)), NOTHING);
        assert_eq!(watch.check(&done, LIMIT, after(start, 70)), NOTHING);
        assert_eq!(watch.check(&done, LIMIT, after(start, 125)), NOTHING);
        assert_eq!(watch.check(&done, LIMIT, after(start, 130)), [Step::End(1)]);
        let left = [working[1].clone(), working[2].clone()];
        assert_eq!(watch.check(&left, LIMIT, after(start, 135)), NOTHING);

        // Commands, jobs and a keep are something to stay for.
        for goes_on in [
            with_commands(1, &["vite"]),
            with_job(1, "Check the build", "today at 15:10"),
            kept_by_agent(1, "waits for a message"),
        ] {
            let sessions = [in_terminal(goes_on), working[1].clone()];
            let mut watch = WindowWatch::new(&sessions);
            for seconds in [0, 60, 120, 1_000_000] {
                assert_eq!(
                    watch.check(&sessions, LIMIT, after(start, seconds)),
                    NOTHING
                );
            }
        }
    }

    #[test]
    fn test_the_last_sessions_end_with_their_window() {
        let start = Instant::now();
        let mut watch = WindowWatch::default();
        let done = [
            in_terminal(session(1, ThreadWork::Idle)),
            in_terminal(session(2, ThreadWork::Idle)),
        ];
        assert_eq!(watch.check(&done, LIMIT, start), NOTHING);
        assert_eq!(watch.check(&done, LIMIT, after(start, 60)), [Step::Close]);
    }

    #[test]
    fn test_what_an_agent_kept_before_the_closing_is_no_news() {
        let start = Instant::now();
        let mut in_its_turn = kept_by_agent(1, "waits for a message");
        in_its_turn.work = ThreadWork::Working;
        let kept = [kept_by_agent(1, "waits for a message")];
        for at_closing in [[in_its_turn], kept.clone()] {
            let mut watch = WindowWatch::new(&at_closing);
            for seconds in [0, 10, 60, 1_000_000] {
                assert_eq!(watch.check(&kept, LIMIT, after(start, seconds)), NOTHING);
            }
        }
    }

    #[test]
    fn test_a_question_in_a_kept_session_has_the_same_limit() {
        let start = Instant::now();
        let mut asks = kept_by_user(1);
        asks.work = ThreadWork::WaitingForAnswer;
        let asks = [asks];
        let mut watch = WindowWatch::new(&asks);
        assert_eq!(watch.check(&asks, LIMIT, start), [Step::AskForAnswer(1)]);
        assert_eq!(
            watch.check(&asks, LIMIT, after(start, 1800)),
            [Step::GiveUp(1)]
        );
        assert_eq!(watch.check(&asks, LIMIT, after(start, 1805)), [Step::Close]);
    }

    #[test]
    fn test_what_was_left_when_the_window_closed_is_no_news() {
        let start = Instant::now();
        let at_closing = [
            with_job(1, "Check the build", "today at 15:10"),
            with_commands(2, &["vite"]),
            session(3, ThreadWork::Working),
        ];
        let mut watch = WindowWatch::new(&at_closing);
        assert_eq!(watch.check(&at_closing, LIMIT, start), NOTHING);
        assert_eq!(watch.check(&at_closing, LIMIT, after(start, 600)), NOTHING);

        let mut finished = at_closing.clone();
        finished[2] = SessionReport {
            commands: vec!["npm run dev".into()],
            ..with_job(3, "Water the plants", "today at 16:00")
        };
        assert_eq!(watch.check(&finished, LIMIT, after(start, 605)), NOTHING);
        assert_eq!(
            watch.check(&finished, LIMIT, after(start, 615)),
            [Step::ShowJobs(vec![
                "Check the build, today at 15:10".into(),
                "Water the plants, today at 16:00".into()
            ])]
        );
        assert_eq!(
            watch.check(&finished, LIMIT, after(start, 635)),
            [Step::ShowCommands(vec![
                "vite".into(),
                "npm run dev".into()
            ])]
        );

        let done = [
            with_job(1, "Check the build", "today at 15:10"),
            with_commands(2, &["vite"]),
        ];
        let mut watch = WindowWatch::new(&done);
        for seconds in [0, 10, 30, 1_000_000] {
            assert_eq!(watch.check(&done, LIMIT, after(start, seconds)), NOTHING);
        }
    }

    #[test]
    fn test_a_command_that_ends_at_once_is_not_named() {
        let start = Instant::now();
        let mut watch = WindowWatch::default();
        let left = [with_commands(1, &["cargo check"])];
        let done = [session(1, ThreadWork::Idle)];
        assert_eq!(watch.check(&left, LIMIT, start), NOTHING);
        assert_eq!(watch.check(&done, LIMIT, after(start, 20)), NOTHING);
        assert_eq!(watch.check(&left, LIMIT, after(start, 35)), NOTHING);
    }

    #[test]
    fn test_a_short_command_beside_a_job_is_not_named() {
        let start = Instant::now();
        let mut watch = WindowWatch::default();
        let waits = [with_job(1, "Check the build", "today at 15:10")];
        assert_eq!(watch.check(&waits, LIMIT, start), NOTHING);
        assert!(matches!(
            watch.check(&waits, LIMIT, after(start, 10)).as_slice(),
            [Step::ShowJobs(_)]
        ));

        let mut with_helper = waits.clone();
        with_helper[0].commands = vec!["git remote-https origin".into()];
        assert_eq!(watch.check(&with_helper, LIMIT, after(start, 600)), NOTHING);
        assert_eq!(watch.check(&with_helper, LIMIT, after(start, 605)), NOTHING);
        assert_eq!(watch.check(&waits, LIMIT, after(start, 610)), NOTHING);
        assert_eq!(watch.check(&with_helper, LIMIT, after(start, 900)), NOTHING);
        assert_eq!(
            watch.check(&with_helper, LIMIT, after(start, 930)),
            [Step::ShowCommands(vec!["git remote-https origin".into()])]
        );
    }

    #[test]
    fn test_a_question_without_an_answer_ends_the_session() {
        let start = Instant::now();
        let mut watch = WindowWatch::default();
        let waiting = [session(1, ThreadWork::WaitingForAnswer)];
        assert_eq!(watch.check(&waiting, LIMIT, start), [Step::AskForAnswer(1)]);
        assert_eq!(watch.check(&waiting, LIMIT, after(start, 1799)), NOTHING);
        assert_eq!(
            watch.check(&waiting, LIMIT, after(start, 1800)),
            [Step::GiveUp(1)]
        );
        // The agent may not notice that its turn was cancelled.
        assert_eq!(
            watch.check(&waiting, LIMIT, after(start, 1805)),
            [Step::Close]
        );
    }

    #[test]
    fn test_an_answer_starts_the_limit_again() {
        let start = Instant::now();
        let mut watch = WindowWatch::default();
        let waiting = [session(1, ThreadWork::WaitingForAnswer)];
        let working = [session(1, ThreadWork::Working)];
        watch.check(&waiting, LIMIT, start);
        assert_eq!(watch.check(&working, LIMIT, after(start, 1700)), NOTHING);
        assert_eq!(
            watch.check(&waiting, LIMIT, after(start, 1800)),
            [Step::AskForAnswer(1)]
        );
    }

    #[test]
    fn test_an_agent_can_wait_without_a_limit() {
        let start = Instant::now();
        let mut watch = WindowWatch::default();
        let waiting = [session(1, ThreadWork::WaitingForAnswer)];
        watch.check(&waiting, None, start);
        assert_eq!(
            watch.check(&waiting, None, after(start, 1_000_000)),
            NOTHING
        );
    }

    #[test]
    fn test_a_session_that_gave_up_does_not_end_the_others() {
        let start = Instant::now();
        let mut watch = WindowWatch::default();
        let sessions = [
            session(1, ThreadWork::WaitingForAnswer),
            session(2, ThreadWork::Working),
        ];
        watch.check(&sessions, LIMIT, start);
        assert_eq!(
            watch.check(&sessions, LIMIT, after(start, 1800)),
            [Step::GiveUp(1)]
        );
        assert_eq!(watch.check(&sessions, LIMIT, after(start, 1805)), NOTHING);
        assert!(watch.has_ended(1));

        // The other session gets its minute.
        let idle = [
            session(1, ThreadWork::WaitingForAnswer),
            session(2, ThreadWork::Idle),
        ];
        assert_eq!(watch.check(&idle, LIMIT, after(start, 1810)), NOTHING);
        assert_eq!(watch.check(&idle, LIMIT, after(start, 1870)), [Step::Close]);
    }

    #[test]
    fn test_stopping_the_commands_closes_the_window_at_once() {
        let start = Instant::now();
        let mut watch = WindowWatch::default();
        let left = [with_commands(1, &["npm run dev"])];
        watch.check(&left, LIMIT, start);
        watch.end_session(1);
        assert_eq!(watch.check(&left, LIMIT, after(start, 5)), [Step::Close]);
    }
}
