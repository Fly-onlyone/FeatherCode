//! Feather: what the list of agent sessions knows about a session beyond the metadata stores of
//! threads and terminals: pin, group, unread, archive of terminals, changed lines, and the cost
//! that its provider or its agent reported. Feather never calculates a cost.

use std::path::PathBuf;

use acp_thread::KeptByUser;
use agent_client_protocol::v2::schema as acp;
use anyhow::{Context as _, Result, ensure};
use chrono::{DateTime, Utc};
use collections::{HashMap, HashSet};
use db::{
    sqlez::{connection::Connection, domain::Domain, thread_safe_connection::ThreadSafeConnection},
    sqlez_macros::sql,
};
use futures::{FutureExt as _, channel::oneshot, future::Shared};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, Global, SharedString, Subscription, Task,
};
use util::ResultExt as _;
use workspace::{ItemId, PathList, SerializedPathList, WorkspaceId};

use crate::{
    SessionConversation, agent_panel::is_kept_by_user, thread_metadata_store::ThreadMetadataStore,
};

/// The table that `workspace::delete_unloaded_items` cleans up for the tabs of sessions.
pub const SESSION_TABS_TABLE: &str = "feather_agent_session_tabs";

const PICOS_PER_UNIT: f64 = 1e12;

/// Who said what a session cost.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CostSource {
    /// The service that ran the model, with its answer.
    Provider,
    /// The agent program about itself, which can be an estimate.
    Agent,
}

impl CostSource {
    fn key(self) -> &'static str {
        match self {
            Self::Provider => "provider",
            Self::Agent => "agent",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        match key {
            "provider" => Some(Self::Provider),
            "agent" => Some(Self::Agent),
            _ => None,
        }
    }
}

/// An amount in 10⁻¹² of its currency.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredCost {
    pub picos: i64,
    pub currency: SharedString,
    pub source: CostSource,
}

impl StoredCost {
    /// `None` for what is no amount of money: a negative number, or one that is not finite.
    pub fn from_amount(amount: f64, currency: SharedString, source: CostSource) -> Option<Self> {
        let picos = (amount * PICOS_PER_UNIT).round();
        // The largest `i64` has no exact `f64`, and the next one is out of range.
        (0. ..i64::MAX as f64).contains(&picos).then(|| Self {
            picos: picos as i64,
            currency,
            source,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SessionGroupId(pub i64);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LineCounts {
    pub added: u32,
    pub removed: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionExtras {
    pub pinned_at: Option<DateTime<Utc>>,
    pub group: Option<SessionGroupId>,
    pub unread: bool,
    /// Threads have a flag of their own in `ThreadMetadata`. For a session that was not started in
    /// Feather, this says that the user archived it, and not the import.
    pub terminal_archived: bool,
    /// The name that the user gave to a session that Feather has no entry for.
    pub name: Option<SharedString>,
    /// The user took the session off the list. The agent still has it.
    pub hidden: bool,
    /// The commit that each repository, named by its folder, had checked out when the session
    /// began.
    pub start_commits: Vec<(PathBuf, String)>,
    pub lines: Option<LineCounts>,
    /// One entry for each source and currency. Only `SessionStore::report_total_cost` changes it.
    pub costs: Vec<StoredCost>,
    /// When the agent of a terminal last began or ended something. A chat has the time of its
    /// last message.
    pub active_at: Option<DateTime<Utc>>,
    /// The user wants the session to go on when its window closes, also while its agent is idle.
    pub keeps_running: bool,
}

/// The totals of one source in one currency.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CostCount {
    source: CostSource,
    currency: SharedString,
    /// What the counts before the current one came to.
    settled: i64,
    /// The last total that was reported.
    current: i64,
}

impl CostCount {
    fn total(&self) -> StoredCost {
        StoredCost {
            picos: self.settled.saturating_add(self.current),
            currency: self.currency.clone(),
            source: self.source,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct StoredSession {
    extras: SessionExtras,
    counts: Vec<CostCount>,
}

impl StoredSession {
    fn add_count(&mut self, count: CostCount) {
        self.counts.push(count);
        self.refresh_costs();
    }

    fn refresh_costs(&mut self) {
        self.extras.costs = self.counts.iter().map(CostCount::total).collect();
    }
}

/// The user turned the switch that keeps a session running on or off.
pub(crate) struct KeepSwitched {
    pub session: SessionConversation,
    pub is_on: bool,
}

impl EventEmitter<KeepSwitched> for SessionStore {}

struct GlobalSessionStore(Entity<SessionStore>);

impl Global for GlobalSessionStore {}

pub struct SessionStore {
    db: SessionStoreDb,
    sessions: HashMap<SessionConversation, StoredSession>,
    groups: Vec<(SessionGroupId, SharedString)>,
    is_loaded: bool,
    loading: Shared<Task<()>>,
    /// Sessions that were forgotten before the saved ones were loaded.
    forgotten: HashSet<SessionConversation>,
    _quit_subscription: Subscription,
}

pub fn init(cx: &mut App) {
    SessionStore::init_global(cx);
    cx.set_global(KeptByUser(|session_id, cx| {
        ThreadMetadataStore::try_global(cx)
            .and_then(|metadata| Some(metadata.read(cx).entry_by_session(session_id)?.thread_id))
            .is_some_and(|thread_id| is_kept_by_user(SessionConversation::Thread(thread_id), cx))
    }));
    // The built-in agent is in a crate below this one, so its threads are followed from here.
    cx.observe_new(|_: &mut agent::Thread, _, cx| {
        cx.subscribe_self(
            |thread: &mut agent::Thread, event: &agent::ProviderCostChanged, cx| {
                // What a subagent's requests cost is in the total of the thread that started it.
                if !thread.is_subagent() {
                    report_provider_cost(thread.id(), event.total_usd_picos, cx);
                }
            },
        )
        .detach();
    })
    .detach();
}

/// The total of a thread of the built-in agent. A total that finds no session yet comes again with
/// the next request.
fn report_provider_cost(session_id: &acp::SessionId, usd_picos: i64, cx: &mut App) {
    let thread_id = ThreadMetadataStore::try_global(cx).and_then(|metadata| {
        let metadata = metadata.read(cx);
        Some(metadata.entry_by_session(session_id)?.thread_id)
    });
    let (Some(thread_id), Some(store)) = (thread_id, SessionStore::try_global(cx)) else {
        return;
    };
    let total = StoredCost {
        picos: usd_picos,
        currency: "USD".into(),
        source: CostSource::Provider,
    };
    store.update(cx, |store, cx| {
        store.report_total_cost(SessionConversation::Thread(thread_id), total, cx);
    });
}

impl SessionStore {
    pub fn init_global(cx: &mut App) {
        if cx.has_global::<GlobalSessionStore>() {
            return;
        }
        #[cfg(not(any(test, feature = "test-support")))]
        let db = SessionStoreDb::global(cx);
        #[cfg(any(test, feature = "test-support"))]
        let db = {
            let thread = std::thread::current();
            let name = format!(
                "FEATHER_SESSION_STORE_{}",
                thread.name().unwrap_or("unknown_test")
            );
            SessionStoreDb(gpui::block_on(db::open_test_db::<SessionStoreDb>(&name)))
        };
        let store = cx.new(|cx| Self::new(db, cx));
        cx.set_global(GlobalSessionStore(store));
    }

    /// As at a start of Feather whose saved sessions take this long to read.
    #[cfg(any(test, feature = "test-support"))]
    pub fn load_again_after(delay: std::time::Duration, cx: &mut App) {
        let db = Self::global(cx).read(cx).db.clone();
        let store = cx.new(|cx| Self::new_after(Some(delay), db, cx));
        cx.set_global(GlobalSessionStore(store));
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<GlobalSessionStore>().0.clone()
    }

    pub fn try_global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalSessionStore>()
            .map(|store| store.0.clone())
    }

    fn new(db: SessionStoreDb, cx: &mut Context<Self>) -> Self {
        Self::new_after(None, db, cx)
    }

    fn new_after(
        delay: Option<std::time::Duration>,
        db: SessionStoreDb,
        cx: &mut Context<Self>,
    ) -> Self {
        let delay = delay.map(|delay| cx.background_executor().timer(delay));
        let reading = cx.background_spawn({
            let db = db.clone();
            async move {
                if let Some(delay) = delay {
                    delay.await;
                }
                db.load()
            }
        });
        let loading = cx
            .spawn(async move |this, cx| {
                let Some(saved) = reading
                    .await
                    .context("loading what is known about the agent sessions")
                    .log_err()
                else {
                    return;
                };
                this.update(cx, |this, cx| this.add_saved(saved, cx)).ok();
            })
            .shared();
        Self {
            _quit_subscription: cx.on_app_quit(|this, _| {
                let db = this.db.clone();
                // The writes run in order on a thread of their own, so this ends after them all.
                async move { db.write(|_| ()).await }
            }),
            db,
            sessions: HashMap::default(),
            groups: Vec::new(),
            is_loaded: false,
            loading,
            forgotten: HashSet::default(),
        }
    }

    /// What was saved is older than what happened since the start.
    fn add_saved(&mut self, saved: SavedSessions, cx: &mut Context<Self>) {
        for (session, stored) in saved.sessions {
            if !self.forgotten.contains(&session) {
                self.sessions.entry(session).or_insert(stored);
            }
        }
        let created = std::mem::replace(&mut self.groups, saved.groups);
        for group in created {
            if self.groups.iter().all(|(id, _)| *id != group.0) {
                self.groups.push(group);
            }
        }
        self.forgotten.clear();
        self.is_loaded = true;
        cx.notify();
    }

    /// Whether the saved sessions are there. Until then `extras` knows only what changed since the
    /// start.
    pub fn is_loaded(&self) -> bool {
        self.is_loaded
    }

    /// Ends when the saved sessions are there, or could not be read.
    pub fn loading(&self) -> Shared<Task<()>> {
        self.loading.clone()
    }

    pub fn extras(&self, session: SessionConversation) -> SessionExtras {
        self.sessions
            .get(&session)
            .map(|stored| stored.extras.clone())
            .unwrap_or_default()
    }

    /// The part of `extras` that is asked for at every look at the loaded sessions.
    pub fn keeps_running(&self, session: SessionConversation) -> bool {
        self.sessions
            .get(&session)
            .is_some_and(|stored| stored.extras.keeps_running)
    }

    /// Changes and saves what is known about a session. A change of `costs` does not count.
    pub fn update_extras(
        &mut self,
        session: SessionConversation,
        change: impl FnOnce(&mut SessionExtras),
        cx: &mut Context<Self>,
    ) {
        let stored = self.stored(session);
        let previous = stored.extras.clone();
        change(&mut stored.extras);
        stored.extras.costs = previous.costs.clone();
        if stored.extras == previous {
            return;
        }
        let extras = stored.extras.clone();
        if extras.keeps_running != previous.keeps_running {
            cx.emit(KeepSwitched {
                session,
                is_on: extras.keeps_running,
            });
        }
        self.save(move |connection| save_extras(connection, session, &extras));
        cx.notify();
    }

    /// Takes the total that a provider or an agent reports for the session. A total that is lower
    /// than the last one means that a new count began, and the amounts of all counts are added.
    pub fn report_total_cost(
        &mut self,
        session: SessionConversation,
        total: StoredCost,
        cx: &mut Context<Self>,
    ) {
        if total.picos < 0 {
            log::warn!("a session reported a cost below zero");
            return;
        }
        let stored = self.stored(session);
        let count = match stored
            .counts
            .iter_mut()
            .find(|count| count.source == total.source && count.currency == total.currency)
        {
            Some(count) if count.current == total.picos => return,
            Some(count) => {
                if total.picos < count.current {
                    count.settled = count.settled.saturating_add(count.current);
                }
                count.current = total.picos;
                let count = count.clone();
                stored.refresh_costs();
                count
            }
            None => {
                let count = CostCount {
                    source: total.source,
                    currency: total.currency,
                    settled: 0,
                    current: total.picos,
                };
                stored.add_count(count.clone());
                count
            }
        };
        self.save(move |connection| save_count(connection, session, &count));
        cx.notify();
    }

    /// In the order in which the list shows them.
    pub fn groups(&self) -> &[(SessionGroupId, SharedString)] {
        &self.groups
    }

    /// Adds a group at the end. Its sessions name it in their `extras`.
    pub fn create_group(
        &mut self,
        name: SharedString,
        cx: &mut Context<Self>,
    ) -> Task<Result<SessionGroupId>> {
        let (sender, receiver) = oneshot::channel();
        self.save({
            let name = name.to_string();
            move |connection| {
                // Nobody waits for the group any more when this fails.
                sender.send(insert_group(connection, &name)).ok();
                Ok(())
            }
        });
        cx.spawn(async move |this, cx| {
            let id = receiver.await.context("The group was not saved.")??;
            this.update(cx, |this, cx| {
                if this.groups.iter().all(|(known, _)| *known != id) {
                    this.groups.push((id, name));
                    cx.notify();
                }
            })?;
            Ok(id)
        })
    }

    pub fn rename_group(
        &mut self,
        group: SessionGroupId,
        name: SharedString,
        cx: &mut Context<Self>,
    ) {
        let Some((_, current_name)) = self.groups.iter_mut().find(|(id, _)| *id == group) else {
            return;
        };
        *current_name = name.clone();
        self.save(move |connection| {
            connection.exec_bound::<(&str, i64)>(
                "UPDATE feather_agent_session_groups SET name = ? WHERE id = ?",
            )?((name.as_ref(), group.0))
        });
        cx.notify();
    }

    /// Removes a group. Its sessions stay, without a group.
    pub fn remove_group(&mut self, group: SessionGroupId, cx: &mut Context<Self>) {
        if self.groups.iter().all(|(id, _)| *id != group) {
            return;
        }
        self.groups.retain(|(id, _)| *id != group);
        for stored in self.sessions.values_mut() {
            if stored.extras.group == Some(group) {
                stored.extras.group = None;
            }
        }
        self.save(move |connection| delete_group(connection, group));
        cx.notify();
    }

    /// For a session that was deleted.
    pub fn forget(&mut self, session: SessionConversation, cx: &mut Context<Self>) {
        self.sessions.remove(&session);
        if !self.is_loaded {
            self.forgotten.insert(session);
        }
        self.save(move |connection| delete_session(connection, session));
        cx.notify();
    }

    /// The saved tabs, which the tabs themselves write and read.
    pub fn db(&self) -> &SessionStoreDb {
        &self.db
    }

    /// The entry of a session, which is read at once when the others are still being loaded: a
    /// change writes the whole entry.
    fn stored(&mut self, session: SessionConversation) -> &mut StoredSession {
        let saved = if self.is_loaded
            || self.sessions.contains_key(&session)
            || self.forgotten.contains(&session)
        {
            None
        } else {
            self.db.session(session).log_err()
        };
        self.sessions
            .entry(session)
            .or_insert_with(|| saved.unwrap_or_default())
    }

    /// Hands the write over at once, so that nothing is lost when Feather exits right after it.
    fn save(&self, write: impl FnOnce(&Connection) -> Result<()> + Send + 'static) {
        // Without the future, only the result goes unseen. The write runs in any case.
        drop(self.db.write(move |connection| {
            write(connection)
                .context("saving what is known about an agent session")
                .log_err();
        }));
    }
}

#[derive(Default)]
struct SavedSessions {
    sessions: HashMap<SessionConversation, StoredSession>,
    groups: Vec<(SessionGroupId, SharedString)>,
}

pub struct SessionStoreDb(ThreadSafeConnection);

impl Domain for SessionStoreDb {
    const NAME: &str = stringify!(SessionStoreDb);

    const MIGRATIONS: &[&str] = &[
        sql!(
            CREATE TABLE feather_agent_sessions(
                session TEXT PRIMARY KEY,
                pinned_at INTEGER,
                group_id INTEGER,
                unread INTEGER NOT NULL DEFAULT 0,
                terminal_archived INTEGER NOT NULL DEFAULT 0,
                start_commits TEXT,
                lines_added INTEGER,
                lines_removed INTEGER
            ) STRICT;
            CREATE TABLE feather_agent_session_groups(
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                position INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE feather_agent_session_costs(
                session TEXT NOT NULL,
                source TEXT NOT NULL,
                currency TEXT NOT NULL,
                settled INTEGER NOT NULL,
                current INTEGER NOT NULL,
                PRIMARY KEY(session, source, currency)
            ) STRICT;
            CREATE TABLE feather_agent_session_tabs(
                workspace_id INTEGER,
                item_id INTEGER,
                session TEXT NOT NULL,
                folders TEXT NOT NULL,
                PRIMARY KEY(workspace_id, item_id)
            ) STRICT;
        ),
        sql!(
            ALTER TABLE feather_agent_sessions ADD COLUMN name TEXT;
            ALTER TABLE feather_agent_sessions ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0;
        ),
        sql!(
            ALTER TABLE feather_agent_sessions ADD COLUMN active_at INTEGER;
        ),
        sql!(
            ALTER TABLE feather_agent_sessions ADD COLUMN keeps_running INTEGER NOT NULL DEFAULT 0;
        ),
    ];
}

db::static_connection!(SessionStoreDb, []);

type ExtrasRow = (
    String,
    Option<i64>,
    Option<i64>,
    bool,
    bool,
    Option<String>,
    Option<u32>,
    Option<u32>,
    // A row has at most ten parts, and a part can be several columns.
    (Option<String>, bool, Option<i64>, bool),
);

type CountRow = (String, String, String, i64, i64);

const SELECT_EXTRAS: &str = "SELECT session, pinned_at, group_id, unread, terminal_archived, \
     start_commits, lines_added, lines_removed, name, hidden, active_at, keeps_running \
     FROM feather_agent_sessions";
const SELECT_COUNTS: &str =
    "SELECT session, source, currency, settled, current FROM feather_agent_session_costs";

impl SessionStoreDb {
    fn load(&self) -> Result<SavedSessions> {
        let mut saved = SavedSessions::default();
        for row in self.select::<ExtrasRow>(SELECT_EXTRAS)?()? {
            if let Some((session, extras)) = extras_from_row(row).log_err() {
                saved.sessions.entry(session).or_default().extras = extras;
            }
        }
        for row in self.select::<CountRow>(SELECT_COUNTS)?()? {
            if let Some((session, count)) = count_from_row(row).log_err() {
                saved.sessions.entry(session).or_default().add_count(count);
            }
        }
        saved.groups = self.select::<(i64, String)>(
            "SELECT id, name FROM feather_agent_session_groups ORDER BY position, id",
        )?()?
        .into_iter()
        .map(|(id, name)| (SessionGroupId(id), name.into()))
        .collect();
        Ok(saved)
    }

    fn session(&self, session: SessionConversation) -> Result<StoredSession> {
        let key = session_key(session)?;
        let mut stored = StoredSession::default();
        let extras = self
            .select_row_bound::<&str, ExtrasRow>(&format!("{SELECT_EXTRAS} WHERE session = ?"))?(
            &key,
        )?;
        if let Some(row) = extras {
            stored.extras = extras_from_row(row)?.1;
        }
        let counts = self
            .select_bound::<&str, CountRow>(&format!("{SELECT_COUNTS} WHERE session = ?"))?(
            &key
        )?;
        for row in counts {
            stored.add_count(count_from_row(row)?.1);
        }
        Ok(stored)
    }

    /// The session of a tab that was open when the workspace was saved, and the folders of its
    /// project.
    pub fn tab(
        &self,
        workspace_id: WorkspaceId,
        item_id: ItemId,
    ) -> Result<Option<(SessionConversation, PathList)>> {
        let row = self.select_row_bound::<(WorkspaceId, ItemId), (String, String)>(
            "SELECT session, folders FROM feather_agent_session_tabs \
             WHERE workspace_id = ? AND item_id = ?",
        )?((workspace_id, item_id))?;
        row.map(|(session, folders)| {
            let folders: SerializedPathList =
                serde_json::from_str(&folders).context("reading the folders of a session's tab")?;
            Ok((session_from_key(&session)?, PathList::deserialize(&folders)))
        })
        .transpose()
    }

    pub async fn save_tab(
        &self,
        workspace_id: WorkspaceId,
        item_id: ItemId,
        session: SessionConversation,
        folders: PathList,
    ) -> Result<()> {
        let session = session_key(session)?;
        let folders = serde_json::to_string(&folders.serialize())?;
        self.write(move |connection| {
            connection.exec_bound::<(WorkspaceId, ItemId, String, String)>(
                "INSERT INTO feather_agent_session_tabs(workspace_id, item_id, session, folders) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(workspace_id, item_id) DO UPDATE SET \
                     session = excluded.session, \
                     folders = excluded.folders",
            )?((workspace_id, item_id, session, folders))
        })
        .await
    }
}

/// The text that also stands for the conversation in the record of a session's worktree.
fn session_key(session: SessionConversation) -> Result<String> {
    serde_json::to_string(&session).context("naming an agent session")
}

fn session_from_key(key: &str) -> Result<SessionConversation> {
    serde_json::from_str(key).with_context(|| format!("{key:?} names no agent session"))
}

fn extras_from_row(row: ExtrasRow) -> Result<(SessionConversation, SessionExtras)> {
    let (
        session,
        pinned_at,
        group,
        unread,
        terminal_archived,
        start_commits,
        lines_added,
        lines_removed,
        (name, hidden, active_at, keeps_running),
    ) = row;
    let extras = SessionExtras {
        pinned_at: pinned_at.and_then(DateTime::from_timestamp_millis),
        group: group.map(SessionGroupId),
        unread,
        terminal_archived,
        name: name.map(SharedString::from),
        hidden,
        start_commits: start_commits
            .map(|commits| serde_json::from_str(&commits))
            .transpose()
            .context("reading the commits where an agent session began")?
            .unwrap_or_default(),
        lines: lines_added
            .zip(lines_removed)
            .map(|(added, removed)| LineCounts { added, removed }),
        costs: Vec::new(),
        active_at: active_at.and_then(DateTime::from_timestamp_millis),
        keeps_running,
    };
    Ok((session_from_key(&session)?, extras))
}

fn count_from_row(row: CountRow) -> Result<(SessionConversation, CostCount)> {
    let (session, source, currency, settled, current) = row;
    let count = CostCount {
        source: CostSource::from_key(&source)
            .with_context(|| format!("{source:?} is no source of a cost"))?,
        currency: currency.into(),
        settled,
        current,
    };
    Ok((session_from_key(&session)?, count))
}

fn save_extras(
    connection: &Connection,
    session: SessionConversation,
    extras: &SessionExtras,
) -> Result<()> {
    let start_commits = (!extras.start_commits.is_empty())
        .then(|| serde_json::to_string(&extras.start_commits))
        .transpose()?;
    connection.exec_bound::<ExtrasRow>(
        "INSERT INTO feather_agent_sessions(session, pinned_at, group_id, unread, \
             terminal_archived, start_commits, lines_added, lines_removed, name, hidden, \
             active_at, keeps_running) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) \
         ON CONFLICT(session) DO UPDATE SET \
             pinned_at = excluded.pinned_at, \
             group_id = excluded.group_id, \
             unread = excluded.unread, \
             terminal_archived = excluded.terminal_archived, \
             start_commits = excluded.start_commits, \
             lines_added = excluded.lines_added, \
             lines_removed = excluded.lines_removed, \
             name = excluded.name, \
             hidden = excluded.hidden, \
             active_at = excluded.active_at, \
             keeps_running = excluded.keeps_running",
    )?((
        session_key(session)?,
        extras.pinned_at.map(|time| time.timestamp_millis()),
        extras.group.map(|group| group.0),
        extras.unread,
        extras.terminal_archived,
        start_commits,
        extras.lines.map(|lines| lines.added),
        extras.lines.map(|lines| lines.removed),
        (
            extras.name.as_ref().map(ToString::to_string),
            extras.hidden,
            extras.active_at.map(|time| time.timestamp_millis()),
            extras.keeps_running,
        ),
    ))
}

fn save_count(
    connection: &Connection,
    session: SessionConversation,
    count: &CostCount,
) -> Result<()> {
    connection.exec_bound::<CountRow>(
        "INSERT INTO feather_agent_session_costs(session, source, currency, settled, current) \
         VALUES (?1, ?2, ?3, ?4, ?5) \
         ON CONFLICT(session, source, currency) DO UPDATE SET \
             settled = excluded.settled, \
             current = excluded.current",
    )?((
        session_key(session)?,
        count.source.key().to_string(),
        count.currency.to_string(),
        count.settled,
        count.current,
    ))
}

fn insert_group(connection: &Connection, name: &str) -> Result<SessionGroupId> {
    ensure!(!name.trim().is_empty(), "A group needs a name.");
    connection.select_row_bound::<&str, i64>(
        "INSERT INTO feather_agent_session_groups(name, position) \
         SELECT ?1, COALESCE(MAX(position), -1) + 1 FROM feather_agent_session_groups \
         RETURNING id",
    )?(name)?
    .map(SessionGroupId)
    .context("The group was not saved.")
}

fn delete_group(connection: &Connection, group: SessionGroupId) -> Result<()> {
    connection.with_savepoint("delete_session_group", || {
        connection.exec_bound::<i64>(
            "UPDATE feather_agent_sessions SET group_id = NULL WHERE group_id = ?",
        )?(group.0)?;
        connection.exec_bound::<i64>("DELETE FROM feather_agent_session_groups WHERE id = ?")?(
            group.0,
        )
    })
}

fn delete_session(connection: &Connection, session: SessionConversation) -> Result<()> {
    let key = session_key(session)?;
    connection.with_savepoint("forget_session", || {
        for table in [
            "feather_agent_sessions",
            "feather_agent_session_costs",
            SESSION_TABS_TABLE,
        ] {
            connection.exec_bound::<&str>(&format!("DELETE FROM {table} WHERE session = ?"))?(
                &key,
            )?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TerminalId, ThreadId};
    use gpui::TestAppContext;

    fn thread() -> SessionConversation {
        SessionConversation::Thread(ThreadId::new())
    }

    fn cost(picos: i64, currency: &'static str, source: CostSource) -> StoredCost {
        StoredCost {
            picos,
            currency: currency.into(),
            source,
        }
    }

    /// As after a start: what the store knows comes from the database.
    fn start(db: &SessionStoreDb, cx: &mut TestAppContext) -> Entity<SessionStore> {
        let store = cx.new(|cx| SessionStore::new(db.clone(), cx));
        cx.run_until_parked();
        store.read_with(cx, |store, _| assert!(store.is_loaded()));
        store
    }

    fn extras(
        store: &Entity<SessionStore>,
        session: SessionConversation,
        cx: &mut TestAppContext,
    ) -> SessionExtras {
        store.read_with(cx, |store, _| store.extras(session))
    }

    #[gpui::test]
    async fn test_everything_about_a_session_is_there_after_a_restart(cx: &mut TestAppContext) {
        let db = SessionStoreDb::open_test_db("feather_session_store_round_trip").await;
        let store = start(&db, cx);
        let terminal = SessionConversation::Terminal(TerminalId::new());
        let group = store
            .update(cx, |store, cx| store.create_group("Release".into(), cx))
            .await
            .unwrap();
        let expected = SessionExtras {
            pinned_at: DateTime::from_timestamp_millis(1_700_000_000_123),
            group: Some(group),
            unread: true,
            terminal_archived: true,
            name: Some("Release it".into()),
            hidden: true,
            start_commits: vec![(PathBuf::from("/code/shop"), "0a1b2c".to_string())],
            lines: Some(LineCounts {
                added: 12,
                removed: 3,
            }),
            costs: vec![cost(1_230_000_000_000, "USD", CostSource::Agent)],
            active_at: DateTime::from_timestamp_millis(1_700_000_100_456),
            keeps_running: true,
        };
        store.update(cx, |store, cx| {
            store.update_extras(terminal, |extras| *extras = expected.clone(), cx);
            assert!(store.extras(terminal).costs.is_empty());
            store.report_total_cost(terminal, expected.costs[0].clone(), cx);
        });

        let store = start(&db, cx);
        assert_eq!(extras(&store, terminal, cx), expected);
        assert_eq!(extras(&store, thread(), cx), SessionExtras::default());
        store.read_with(cx, |store, _| {
            assert_eq!(store.groups(), [(group, "Release".into())]);
        });
    }

    #[gpui::test]
    async fn test_the_switch_of_the_user_survives_a_restart_and_goes_with_its_session(
        cx: &mut TestAppContext,
    ) {
        let db = SessionStoreDb::open_test_db("feather_session_store_keeps_running").await;
        let store = start(&db, cx);
        let (kept, other) = (thread(), SessionConversation::Terminal(TerminalId::new()));
        store.update(cx, |store, cx| {
            for session in [kept, other] {
                store.update_extras(session, |extras| extras.keeps_running = true, cx);
            }
        });
        let store = start(&db, cx);
        store.update(cx, |store, cx| {
            assert!(store.keeps_running(kept) && store.keeps_running(other));
            assert!(!store.keeps_running(thread()));
            store.forget(other, cx);
            assert!(!store.keeps_running(other));
        });
        start(&db, cx).read_with(cx, |store, _| {
            assert!(store.keeps_running(kept) && !store.keeps_running(other));
        });
    }

    #[gpui::test]
    async fn test_a_count_that_begins_again_is_added(cx: &mut TestAppContext) {
        let db = SessionStoreDb::open_test_db("feather_session_store_cost_restart").await;
        let session = thread();
        let mut store = start(&db, cx);
        for (reported, expected) in [(5, 5), (8, 8), (8, 8), (0, 8), (3, 11), (4, 12), (1, 13)] {
            store.update(cx, |store, cx| {
                store.report_total_cost(session, cost(reported, "USD", CostSource::Agent), cx);
            });
            let expected = [cost(expected, "USD", CostSource::Agent)];
            assert_eq!(extras(&store, session, cx).costs, expected);
            // The agent goes on counting when Feather starts again.
            store = start(&db, cx);
            assert_eq!(extras(&store, session, cx).costs, expected);
        }
    }

    #[gpui::test]
    async fn test_currencies_and_sources_are_never_added_up(cx: &mut TestAppContext) {
        let db = SessionStoreDb::open_test_db("feather_session_store_currencies").await;
        let store = start(&db, cx);
        let session = thread();
        let mut costs = vec![
            cost(7, "USD", CostSource::Agent),
            cost(2, "EUR", CostSource::Agent),
            cost(1, "USD", CostSource::Provider),
        ];
        store.update(cx, |store, cx| {
            for cost in &costs {
                store.report_total_cost(session, cost.clone(), cx);
            }
            store.report_total_cost(session, cost(-1, "USD", CostSource::Agent), cx);
        });
        assert_eq!(extras(&store, session, cx).costs, costs);

        let mut saved = extras(&start(&db, cx), session, cx).costs;
        for costs in [&mut saved, &mut costs] {
            costs.sort_by_key(|cost| cost.picos);
        }
        assert_eq!(saved, costs);
    }

    #[test]
    fn test_only_an_amount_of_money_is_a_cost() {
        let picos = |amount| {
            StoredCost::from_amount(amount, "USD".into(), CostSource::Agent).map(|cost| cost.picos)
        };
        assert_eq!(picos(0.), Some(0));
        assert_eq!(picos(0.42), Some(420_000_000_000));
        for amount in [-0.1, f64::NAN, f64::INFINITY, 1e8] {
            assert_eq!(picos(amount), None, "{amount}");
        }
    }

    #[gpui::test]
    async fn test_a_change_before_the_sessions_are_loaded_keeps_what_was_saved(
        cx: &mut TestAppContext,
    ) {
        let db = SessionStoreDb::open_test_db("feather_session_store_early_change").await;
        let (changed, untouched, forgotten) = (thread(), thread(), thread());
        start(&db, cx).update(cx, |store, cx| {
            for session in [changed, untouched, forgotten] {
                store.update_extras(session, |extras| extras.unread = true, cx);
                store.report_total_cost(session, cost(9, "USD", CostSource::Agent), cx);
            }
        });

        let store = cx.new(|cx| SessionStore::new(db.clone(), cx));
        store.update(cx, |store, cx| {
            assert!(!store.is_loaded());
            store.update_extras(changed, |extras| extras.terminal_archived = true, cx);
            store.report_total_cost(changed, cost(1, "USD", CostSource::Agent), cx);
            store.forget(forgotten, cx);
        });
        cx.run_until_parked();
        for store in [store, start(&db, cx)] {
            let after_change = extras(&store, changed, cx);
            assert!(after_change.unread && after_change.terminal_archived);
            assert_eq!(
                after_change.costs,
                [cost(10, "USD", CostSource::Agent)],
                "a lower total begins a new count"
            );
            assert!(extras(&store, untouched, cx).unread);
            assert_eq!(extras(&store, forgotten, cx), SessionExtras::default());
        }
    }

    #[gpui::test]
    async fn test_groups_keep_their_order_and_give_their_sessions_back(cx: &mut TestAppContext) {
        let db = SessionStoreDb::open_test_db("feather_session_store_groups").await;
        let store = start(&db, cx);
        let mut groups = Vec::new();
        for name in ["Later", "Now"] {
            let group = store.update(cx, |store, cx| store.create_group(name.into(), cx));
            groups.push(group.await.unwrap());
        }
        let nameless = store.update(cx, |store, cx| store.create_group(" ".into(), cx));
        assert!(nameless.await.is_err());

        let session = thread();
        store.update(cx, |store, cx| {
            store.update_extras(session, |extras| extras.group = Some(groups[0]), cx);
            store.rename_group(groups[1], "Today".into(), cx);
        });
        let store = start(&db, cx);
        assert_eq!(extras(&store, session, cx).group, Some(groups[0]));
        store.update(cx, |store, cx| {
            assert_eq!(
                store.groups(),
                [(groups[0], "Later".into()), (groups[1], "Today".into())]
            );
            store.remove_group(groups[0], cx);
        });
        for store in [store, start(&db, cx)] {
            assert_eq!(extras(&store, session, cx).group, None);
            store.read_with(cx, |store, _| {
                assert_eq!(store.groups(), [(groups[1], "Today".into())]);
            });
        }
    }

    #[gpui::test]
    async fn test_a_saved_tab_ends_with_its_session(cx: &mut TestAppContext) {
        let db = SessionStoreDb::open_test_db("feather_session_store_tabs").await;
        let store = start(&db, cx);
        let session = thread();
        let workspace_id = WorkspaceId::from_i64(1);
        let folders = PathList::new(&["/code/shop", "/code/api"]);
        db.save_tab(workspace_id, 2, session, folders.clone())
            .await
            .unwrap();
        assert_eq!(db.tab(workspace_id, 2).unwrap(), Some((session, folders)));
        assert_eq!(db.tab(workspace_id, 3).unwrap(), None);

        store.update(cx, |store, cx| store.forget(session, cx));
        assert_eq!(db.tab(workspace_id, 2).unwrap(), None);
    }

    #[gpui::test]
    async fn test_a_change_is_written_before_feather_exits(cx: &mut TestAppContext) {
        let db = SessionStoreDb::open_test_db("feather_session_store_exit").await;
        let store = start(&db, cx);
        let session = thread();
        store.update(cx, |store, cx| {
            store.update_extras(session, |extras| extras.unread = true, cx);
        });
        cx.update(|cx| cx.shutdown());
        assert!(db.session(session).unwrap().extras.unread);
    }
}
