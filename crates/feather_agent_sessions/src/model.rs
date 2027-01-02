//! What the list shows and in which order, without a window.

use std::rc::Rc;

use agent_ui::{
    CostSource, SessionConversation, SessionExtras, SessionGroupId, StoredCost, ThreadWork,
    feather_outside_sessions::OutsideSession,
};
use chrono::{DateTime, Utc};
use collections::{HashMap, HashSet};
use feather_terminal_agents::claude_sessions::RunningState;
use gpui::SharedString;
use remote::RemoteConnectionOptions;
use serde::{Deserialize, Serialize};
use util::path_list::PathList;

const PICOS_PER_CENT: i64 = 10_000_000_000;

/// A project as the list groups by it: the main checkouts, so that the sessions of its worktrees
/// stand under it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProjectKey {
    pub folders: PathList,
    pub host: Option<SharedString>,
}

impl ProjectKey {
    pub fn new(folders: PathList, remote: Option<&RemoteConnectionOptions>) -> Self {
        Self {
            folders,
            host: remote.map(|remote| remote.host_key().into()),
        }
    }

    pub fn name(&self) -> String {
        let names = self
            .folders
            .ordered_paths()
            .map(|folder| {
                folder.file_name().map_or_else(
                    || folder.display().to_string(),
                    |name| name.to_string_lossy().into_owned(),
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        if self.host.is_some() {
            format!("{names} (remote)")
        } else {
            names
        }
    }
}

#[derive(Clone, Debug)]
pub struct Session {
    pub conversation: SessionConversation,
    pub project: ProjectKey,
    /// The folders the agent works in, which are those of a worktree for some sessions.
    pub folders: PathList,
    pub remote: Option<RemoteConnectionOptions>,
    pub title: SharedString,
    /// The id of the agent, empty for a plain terminal.
    pub agent: SharedString,
    /// The id under which the agent knows the conversation.
    pub external_id: Option<SharedString>,
    pub time: DateTime<Utc>,
    pub archived: bool,
    pub work: ThreadWork,
    pub extras: SessionExtras,
    pub elsewhere: Elsewhere,
}

/// What is known about a session from its agent, and not from Feather.
#[derive(Clone, Debug, Default)]
pub struct Elsewhere {
    /// Set for a session that was not started in Feather.
    pub session: Option<Rc<OutsideSession>>,
    /// Feather has never opened it and has no entry for it.
    pub is_unopened: bool,
    /// Another program has it open right now.
    pub running: Option<RunningState>,
    /// That program is Claude Code itself, which runs it in the background.
    pub is_in_background: bool,
    pub branch: Option<SharedString>,
}

impl Session {
    pub fn status(&self) -> Status {
        match (self.work, self.elsewhere.running) {
            (ThreadWork::WaitingForAnswer, _) | (ThreadWork::Idle, Some(RunningState::Waiting)) => {
                Status::NeedsInput
            }
            (ThreadWork::Working, _) | (ThreadWork::Idle, Some(RunningState::Working)) => {
                Status::Working
            }
            (ThreadWork::Idle, _) if self.extras.unread => Status::Done,
            (ThreadWork::Idle, _) => Status::Idle,
        }
    }

    /// Whether an agent of Feather works or waits.
    pub fn is_busy(&self) -> bool {
        self.work != ThreadWork::Idle
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Status {
    NeedsInput,
    Working,
    /// Done and not read.
    Done,
    Idle,
}

impl Status {
    pub const ALL: [Status; 4] = [Self::NeedsInput, Self::Working, Self::Done, Self::Idle];

    pub fn label(self) -> &'static str {
        match self {
            Self::NeedsInput => "Needs Input",
            Self::Working => "Working",
            Self::Done => "Done, Not Read",
            Self::Idle => "Earlier",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Project {
    pub key: ProjectKey,
    pub remote: Option<RemoteConnectionOptions>,
    pub last_opened: Option<DateTime<Utc>>,
    /// Recent or added by the user, so that it is listed without a session.
    pub listed: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    #[default]
    Active,
    Archived,
    All,
}

impl Scope {
    fn holds(self, archived: bool) -> bool {
        match self {
            Self::Active => !archived,
            Self::Archived => archived,
            Self::All => true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grouping {
    #[default]
    Project,
    State,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewOptions {
    pub scope: Scope,
    pub show_cost: bool,
    pub show_changes: bool,
    pub grouping: Grouping,
    pub rows_per_project: usize,
}

impl Default for ViewOptions {
    fn default() -> Self {
        Self {
            scope: Scope::Active,
            show_cost: true,
            show_changes: false,
            grouping: Grouping::Project,
            rows_per_project: 5,
        }
    }
}

/// How many rows "Show more…" adds.
pub const MORE_ROWS: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    Pinned,
    Group(SessionGroupId),
    Project(ProjectKey),
    State(Status),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Section(Section),
    Session {
        conversation: SessionConversation,
        with_project: bool,
    },
    ShowMore {
        project: ProjectKey,
        hidden: usize,
    },
}

/// Names a row in a way that outlives a rebuild of the rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowId {
    Section(Section),
    Session(SessionConversation),
    ShowMore(ProjectKey),
}

impl Row {
    pub fn id(&self) -> RowId {
        match self {
            Self::Section(section) => RowId::Section(section.clone()),
            Self::Session { conversation, .. } => RowId::Session(*conversation),
            Self::ShowMore { project, .. } => RowId::ShowMore(project.clone()),
        }
    }

    pub fn is(&self, id: &RowId) -> bool {
        match (self, id) {
            (Self::Section(section), RowId::Section(other)) => section == other,
            (Self::Session { conversation, .. }, RowId::Session(other)) => conversation == other,
            (Self::ShowMore { project, .. }, RowId::ShowMore(other)) => project == other,
            _ => false,
        }
    }
}

pub struct View<'a> {
    pub options: ViewOptions,
    pub query: &'a str,
    pub status: Option<Status>,
    pub collapsed: &'a HashSet<Section>,
    /// How many more rows than usual each project shows.
    pub more: &'a HashMap<ProjectKey, usize>,
    /// The project of this window.
    pub current: Option<&'a ProjectKey>,
    /// The session whose tab is shown. It is not left out for the limit of rows.
    pub shown: Option<SessionConversation>,
}

/// The pinned sessions, then the groups, then the projects or the states.
pub fn build_rows(
    sessions: &[Session],
    projects: &[Project],
    groups: &[(SessionGroupId, SharedString)],
    view: &View,
) -> Vec<Row> {
    let query = view.query.trim().to_lowercase();
    let is_narrowed = !query.is_empty() || view.status.is_some();

    let mut keys = Vec::<(&ProjectKey, Option<&Project>)>::new();
    let mut known = HashSet::default();
    for project in projects {
        if known.insert(&project.key) {
            keys.push((&project.key, Some(project)));
        }
    }
    for key in sessions
        .iter()
        .map(|session| &session.project)
        .chain(view.current)
    {
        if known.insert(key) {
            keys.push((key, None));
        }
    }
    let named = keys
        .iter()
        .filter(|(key, _)| !query.is_empty() && key.name().to_lowercase().contains(&query))
        .map(|(key, _)| *key)
        .collect::<HashSet<_>>();

    let mut shown = sessions
        .iter()
        .filter(|session| {
            view.options.scope.holds(session.archived)
                && view.status.is_none_or(|status| session.status() == status)
                && (query.is_empty()
                    || named.contains(&session.project)
                    || session.title.to_lowercase().contains(&query))
        })
        .collect::<Vec<_>>();
    shown.sort_by(|first, second| {
        second
            .time
            .cmp(&first.time)
            .then_with(|| first.title.cmp(&second.title))
    });

    let mut rows = Vec::new();
    let is_expanded = |section: &Section| is_narrowed || !view.collapsed.contains(section);
    let push_section = |rows: &mut Vec<Row>, section: Section, members: &[&Session]| {
        let expanded = is_expanded(&section);
        rows.push(Row::Section(section));
        if expanded {
            rows.extend(members.iter().map(|session| Row::Session {
                conversation: session.conversation,
                with_project: true,
            }));
        }
    };

    let mut pinned = Vec::new();
    let mut grouped = HashMap::<SessionGroupId, Vec<&Session>>::default();
    let mut rest = Vec::new();
    for &session in &shown {
        let group = session
            .extras
            .group
            .filter(|group| groups.iter().any(|(id, _)| id == group));
        if session.extras.pinned_at.is_some() {
            pinned.push(session);
        } else if let Some(group) = group {
            grouped.entry(group).or_default().push(session);
        } else {
            rest.push(session);
        }
    }
    pinned.sort_by_key(|session| session.extras.pinned_at);
    if !pinned.is_empty() {
        push_section(&mut rows, Section::Pinned, &pinned);
    }
    for (group, _) in groups {
        let members = grouped.get(group).map_or(&[][..], Vec::as_slice);
        // An empty group stays reachable, to be renamed or deleted.
        if !members.is_empty() || (!is_narrowed && view.options.scope != Scope::Archived) {
            push_section(&mut rows, Section::Group(*group), members);
        }
    }

    if view.options.grouping == Grouping::State {
        for status in Status::ALL {
            let members = rest
                .iter()
                .filter(|session| session.status() == status)
                .copied()
                .collect::<Vec<_>>();
            if !members.is_empty() {
                push_section(&mut rows, Section::State(status), &members);
            }
        }
        return rows;
    }

    let mut latest = HashMap::<&ProjectKey, DateTime<Utc>>::default();
    for session in &shown {
        let time = latest.entry(&session.project).or_insert(session.time);
        *time = (*time).max(session.time);
    }
    let mut members = HashMap::<&ProjectKey, Vec<&Session>>::default();
    for session in rest {
        members.entry(&session.project).or_default().push(session);
    }
    let mut listed = keys
        .into_iter()
        .filter(|(key, project)| {
            if members.contains_key(key) {
                return true;
            }
            if view.status.is_some() || view.options.scope == Scope::Archived {
                return false;
            }
            if !query.is_empty() {
                return named.contains(key) && !latest.contains_key(key);
            }
            view.current == Some(*key)
                || latest.contains_key(key)
                || project.is_some_and(|project| project.listed)
        })
        .map(|(key, project)| {
            let is_other = view.current != Some(key);
            let activity = latest.get(key).copied();
            let opened = project.and_then(|project| project.last_opened);
            // The project of this window, then those with sessions, then the rest.
            let order = (
                is_other,
                activity.is_none(),
                std::cmp::Reverse(activity.or(opened)),
                key.name().to_lowercase(),
            );
            (order, key)
        })
        .collect::<Vec<_>>();
    listed.sort_by(|(first, _), (second, _)| first.cmp(second));

    for (_, key) in listed {
        let section = Section::Project(key.clone());
        let expanded = is_expanded(&section);
        rows.push(Row::Section(section));
        if !expanded {
            continue;
        }
        let limit = if is_narrowed {
            usize::MAX
        } else {
            view.options
                .rows_per_project
                .saturating_add(view.more.get(key).copied().unwrap_or(0))
        };
        let mut hidden = 0;
        for (position, session) in members.get(key).into_iter().flatten().enumerate() {
            if position < limit || view.shown == Some(session.conversation) {
                rows.push(Row::Session {
                    conversation: session.conversation,
                    with_project: false,
                });
            } else {
                hidden += 1;
            }
        }
        if hidden > 0 {
            rows.push(Row::ShowMore {
                project: key.clone(),
                hidden,
            });
        }
    }
    rows
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub needs_input: usize,
    pub working: usize,
    pub done: usize,
}

/// Over the sessions that are not archived.
pub fn counters(sessions: &[Session]) -> Counters {
    let mut counters = Counters::default();
    for session in sessions.iter().filter(|session| !session.archived) {
        match session.status() {
            Status::NeedsInput => counters.needs_input += 1,
            Status::Working => counters.working += 1,
            Status::Done => counters.done += 1,
            Status::Idle => {}
        }
    }
    counters
}

pub fn age(then: DateTime<Utc>, now: DateTime<Utc>) -> String {
    const MINUTE: i64 = 60;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    const WEEK: i64 = 7 * DAY;
    let seconds = now.signed_duration_since(then).num_seconds();
    if seconds < MINUTE {
        "now".to_string()
    } else if seconds < HOUR {
        format!("{}m", seconds / MINUTE)
    } else if seconds < DAY {
        format!("{}h", seconds / HOUR)
    } else if seconds < WEEK {
        format!("{}d", seconds / DAY)
    } else {
        format!("{}w", seconds / WEEK)
    }
}

/// What was reported, as it was reported: amounts of different sources and currencies are not added,
/// and an amount that an agent reports about itself has a tilde. `None` when nothing was reported.
pub fn cost_text(costs: &[StoredCost]) -> Option<String> {
    if costs.is_empty() {
        return None;
    }
    let mut costs = costs.iter().collect::<Vec<_>>();
    costs.sort_by_key(|cost| (cost.source == CostSource::Agent, cost.currency.clone()));
    Some(
        costs
            .into_iter()
            .map(amount_text)
            .collect::<Vec<_>>()
            .join(" · "),
    )
}

fn amount_text(cost: &StoredCost) -> String {
    let picos = cost.picos.max(0);
    let cents = picos.saturating_add(PICOS_PER_CENT / 2) / PICOS_PER_CENT;
    let (below, cents) = if cents == 0 && picos > 0 {
        ("<", 1)
    } else {
        ("", cents)
    };
    let number = format!("{}.{:02}", cents / 100, cents % 100);
    let amount = match cost.currency.as_str() {
        "USD" => format!("${number}"),
        "EUR" => format!("€{number}"),
        "GBP" => format!("£{number}"),
        currency => format!("{number} {currency}"),
    };
    match cost.source {
        CostSource::Provider => format!("{below}{amount}"),
        CostSource::Agent => format!("~{below}{amount}"),
    }
}

/// Where the amounts of [`cost_text`] come from.
pub fn cost_source_text(costs: &[StoredCost], agent: &str) -> String {
    let from_agent = costs.iter().any(|cost| cost.source == CostSource::Agent);
    let from_provider = costs.iter().any(|cost| cost.source == CostSource::Provider);
    let agent_sentence = format!("~ Reported by {agent} about itself, which can be an estimate.");
    match (from_provider, from_agent) {
        (true, true) => format!("Reported by the provider of the model. {agent_sentence}"),
        (_, true) => agent_sentence,
        _ => "Reported by the provider of the model.".to_string(),
    }
}
