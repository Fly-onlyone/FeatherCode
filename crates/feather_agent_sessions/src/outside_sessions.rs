//! Reads the sessions that were not started in Feather: those that Claude Code keeps on this
//! computer, and those that an agent lists which runs already. It reads only while a list is shown,
//! away from the main thread. It never starts a program and never writes to a file of an agent.

use std::{
    ffi::OsStr,
    io::Read as _,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use acp_thread::{AgentConnection, AgentSessionInfo, AgentSessionListRequest};
use agent_servers::CLAUDE_AGENT_ID;
use agent_ui::{
    SessionConversation,
    feather_outside_sessions::{OutsideSession, is_claude, outside_thread_id},
};
use chrono::{DateTime, Utc};
use collections::{HashMap, HashSet};
use feather_terminal_agents::claude_sessions::{
    self, RunningSession, RunningState, SavedSession, is_same_folder, is_sessions_folder_of,
    process_id_of, session_id_of,
};
use fs::{Fs, MTime, PathEvent, PathEventKind};
use futures::{FutureExt as _, StreamExt as _};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, EntityId, Global, SharedString, Task,
    TaskExt as _, WeakEntity, WindowId,
};
use project::AgentId;
use remote::RemoteConnectionOptions;
use settings::{RegisterSetting, Settings};
use util::{ResultExt as _, path_list::PathList, paths::SanitizedPath};
use workspace::feather_hidden_windows;

use crate::model::{Project, ProjectKey};

/// How often a list that is shown looks whether the agents of other programs still run.
pub(crate) const RECHECK: Duration = Duration::from_secs(30);
/// An agent writes to its file many times while it works.
const LATENCY: Duration = Duration::from_secs(2);
/// The newest sessions are read first and shown before the others are read.
const BATCH: usize = 100;
const MOST_PAGES: usize = 40;
const LONGEST_RUNNING_FILE: u64 = 64 * 1024;

#[derive(Clone, Copy, Debug, RegisterSetting)]
pub(crate) struct OutsideSessionsSettings {
    pub is_on: bool,
    pub shows_print_runs: bool,
}

impl Settings for OutsideSessionsSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let agent = content.agent.as_ref();
        Self {
            is_on: agent
                .and_then(|agent| agent.show_outside_sessions)
                .unwrap_or(true),
            shows_print_runs: agent
                .and_then(|agent| agent.show_claude_print_sessions)
                .unwrap_or(false),
        }
    }
}

/// The folder of Claude Code, for tests.
pub(crate) struct ClaudeFolder(pub PathBuf);

impl Global for ClaudeFolder {}

fn claude_folder(cx: &App) -> PathBuf {
    if let Some(folder) = cx.try_global::<ClaudeFolder>() {
        return folder.0.clone();
    }
    claude_sessions::claude_folder(
        std::env::var_os("CLAUDE_CONFIG_DIR"),
        util::paths::home_dir(),
    )
}

/// A session and the project of the list under which it stands.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Found {
    pub project: ProjectKey,
    pub session: Rc<OutsideSession>,
    /// A session of `claude -p`, which the list shows only when asked to.
    pub is_print_run: bool,
}

/// An agent that runs already.
pub(crate) struct ConnectedAgent {
    pub agent_id: AgentId,
    pub remote: Option<RemoteConnectionOptions>,
    pub connection: Rc<dyn AgentConnection>,
}

/// A folder of a project in the list.
#[derive(Clone, Debug, PartialEq)]
struct ListedFolder {
    project: ProjectKey,
    remote: Option<RemoteConnectionOptions>,
    folder: PathBuf,
}

/// A folder on this computer in which an agent can have worked: that of a project, or a worktree.
#[derive(Clone, Debug)]
struct Place {
    project: ProjectKey,
    main_folder: PathBuf,
    folder: PathBuf,
    /// Without links, as Claude Code sees it.
    resolved: PathBuf,
}

impl Place {
    fn has_sessions_in(&self, name: &str) -> bool {
        is_sessions_folder_of(name, &self.folder) || is_sessions_folder_of(name, &self.resolved)
    }

    fn is(&self, folder: &Path) -> bool {
        is_same_folder(&self.folder, folder) || is_same_folder(&self.resolved, folder)
    }
}

#[derive(Clone, Debug)]
struct FileOnDisk {
    path: PathBuf,
    id: String,
    modified: MTime,
    length: u64,
}

struct KnownFile {
    on_disk: FileOnDisk,
    /// `None` for a file that holds no session to show.
    session: Option<SavedSession>,
}

/// A session of Claude Code that a process has open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Running {
    pub state: RunningState,
    /// It runs in a terminal of Feather.
    pub is_below_feather: bool,
    /// Claude Code runs it in the background. A terminal joins that one process, so there is no
    /// second writer.
    pub is_in_background: bool,
}

#[derive(Default)]
struct Scan {
    places: Vec<Place>,
    /// The folders of Claude Code that belong to places.
    folders: HashSet<PathBuf>,
    files: Vec<FileOnDisk>,
}

#[derive(Default)]
struct Changes {
    everything: bool,
    files: HashSet<PathBuf>,
    running: bool,
}

struct ListedByAgent {
    agent_id: AgentId,
    remote: Option<RemoteConnectionOptions>,
    sessions: Vec<AgentSessionInfo>,
}

pub(crate) struct OutsideSessions {
    fs: Option<Arc<dyn Fs>>,
    is_on: bool,
    shows_print_runs: bool,
    /// The lists that are shown, and their windows.
    viewers: HashMap<EntityId, WindowId>,
    known_viewers: HashSet<EntityId>,
    listed_folders: Vec<ListedFolder>,
    places: Vec<Place>,
    session_folders: HashSet<PathBuf>,
    files: HashMap<PathBuf, KnownFile>,
    by_agents: HashMap<(AgentId, Option<SharedString>), ListedByAgent>,
    /// The connections that were asked since the list was shown.
    asked: HashSet<usize>,
    running: HashMap<String, Running>,
    found: Vec<Found>,
    following: Task<()>,
}

impl OutsideSessions {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let settings = *OutsideSessionsSettings::get_global(cx);
        Self {
            fs: None,
            is_on: settings.is_on,
            shows_print_runs: settings.shows_print_runs,
            viewers: HashMap::default(),
            known_viewers: HashSet::default(),
            listed_folders: Vec::new(),
            places: Vec::new(),
            session_folders: HashSet::default(),
            files: HashMap::default(),
            by_agents: HashMap::default(),
            asked: HashSet::default(),
            running: HashMap::default(),
            found: Vec::new(),
            following: Task::ready(()),
        }
    }

    pub fn is_on(&self) -> bool {
        self.is_on
    }

    pub fn shows_print_runs(&self) -> bool {
        self.shows_print_runs
    }

    /// Those of the folders in the list, each once, in no order.
    pub fn found(&self) -> &[Found] {
        &self.found
    }

    /// What another program does with a session of Claude Code, as far as it was seen.
    pub fn running(&self, session_id: &str) -> Option<Running> {
        self.running.get(session_id).copied()
    }

    pub fn use_file_system(&mut self, fs: Arc<dyn Fs>, cx: &mut Context<Self>) {
        self.fs = Some(fs);
        self.follow(cx);
    }

    pub fn settings_changed(&mut self, cx: &mut Context<Self>) {
        let OutsideSessionsSettings {
            is_on,
            shows_print_runs,
        } = *OutsideSessionsSettings::get_global(cx);
        // All sessions are known either way, so nothing has to be read again for this.
        if self.shows_print_runs != shows_print_runs {
            self.shows_print_runs = shows_print_runs;
            cx.notify();
        }
        if self.is_on == is_on {
            return;
        }
        self.is_on = is_on;
        if !is_on {
            self.places.clear();
            self.session_folders.clear();
            self.files.clear();
            self.by_agents.clear();
            self.running.clear();
            self.found.clear();
        }
        self.asked.clear();
        self.follow(cx);
        cx.notify();
    }

    /// Returns whether the list was not shown before.
    pub fn set_viewer<T: 'static>(
        &mut self,
        viewer: &Entity<T>,
        window: WindowId,
        is_shown: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let id = viewer.entity_id();
        if self.known_viewers.insert(id) {
            cx.observe_release(viewer, move |this, _, cx| {
                this.known_viewers.remove(&id);
                this.viewers.remove(&id);
                this.stop_unless_shown(cx);
            })
            .detach();
        }
        let was_shown = !self.viewers.is_empty();
        if is_shown {
            self.viewers.insert(id, window);
        } else {
            self.viewers.remove(&id);
        }
        if is_shown && !was_shown {
            self.asked.clear();
            self.follow(cx);
            return true;
        }
        self.stop_unless_shown(cx);
        false
    }

    fn stop_unless_shown(&mut self, cx: &mut Context<Self>) {
        if self.viewers.is_empty() {
            self.follow(cx);
        }
    }

    pub fn set_projects(&mut self, projects: &[Project], cx: &mut Context<Self>) {
        let mut folders = projects
            .iter()
            .flat_map(|project| {
                project
                    .key
                    .folders
                    .ordered_paths()
                    .map(|folder| ListedFolder {
                        project: project.key.clone(),
                        remote: project.remote.clone(),
                        folder: folder.clone(),
                    })
            })
            .collect::<Vec<_>>();
        // A folder that is a project of its own has its sessions there, and not in a project with
        // several folders.
        folders.sort_by_cached_key(|listed| {
            (
                listed.project.folders.paths().len(),
                listed.folder.clone(),
                listed.project.folders.paths().to_vec(),
                listed.project.host.as_ref().map(ToString::to_string),
            )
        });
        if self.listed_folders == folders {
            return;
        }
        self.listed_folders = folders;
        self.resolve(cx);
        self.follow(cx);
    }

    /// Begins to read and to watch, or stops it.
    fn follow(&mut self, cx: &mut Context<Self>) {
        self.following = Task::ready(());
        if !self.is_on || self.viewers.is_empty() {
            return;
        }
        let Some(fs) = self.fs.clone() else {
            return;
        };
        let folder = claude_folder(cx);
        self.following = cx.spawn(async move |this, cx| {
            // Without the list, nobody waits for this.
            Self::follow_files(&this, fs, folder, cx).await.ok();
        });
    }

    async fn follow_files(
        this: &WeakEntity<Self>,
        fs: Arc<dyn Fs>,
        folder: PathBuf,
        cx: &mut AsyncApp,
    ) -> anyhow::Result<()> {
        let sessions_folder = folder.join("projects");
        let running_folder = folder.join("sessions");
        let (events, watcher) = fs.watch(&sessions_folder, LATENCY).await;
        watcher.add(&running_folder).log_err();
        let mut events = events.fuse();
        let mut last_look = cx.background_executor().now();
        let mut changes = Changes {
            everything: true,
            files: HashSet::default(),
            running: true,
        };
        loop {
            let is_seen = this.read_with(cx, |this, cx| {
                this.viewers
                    .values()
                    .any(|window| !feather_hidden_windows::is_hidden(*window, cx))
            })?;
            if !is_seen {
                cx.background_executor().timer(RECHECK).await;
                continue;
            }

            let changes_now = std::mem::take(&mut changes);
            if changes_now.running {
                last_look = cx.background_executor().now();
                let reading = cx.background_spawn({
                    let fs = fs.clone();
                    let running_folder = running_folder.clone();
                    async move { read_running(fs.as_ref(), &running_folder).await }
                });
                let running = reading.await;
                this.update(cx, |this, cx| {
                    if this.running != running {
                        this.running = running;
                        cx.notify();
                    }
                })?;
            }
            if changes_now.everything {
                let folders = this.read_with(cx, |this, _| this.listed_folders.clone())?;
                let scan = cx
                    .background_spawn({
                        let fs = fs.clone();
                        let sessions_folder = sessions_folder.clone();
                        async move { scan(fs.as_ref(), &sessions_folder, folders).await }
                    })
                    .await;
                for folder in &scan.folders {
                    // Where the system does not watch the folders below a folder.
                    watcher.add(folder).log_err();
                }
                let unread = this.update(cx, |this, cx| this.take_scan(scan, cx))?;
                Self::read_files(this, &fs, unread, cx).await?;
            } else if !changes_now.files.is_empty() {
                let changed = changes_now.files.into_iter().collect::<Vec<_>>();
                let on_disk = cx
                    .background_spawn({
                        let fs = fs.clone();
                        async move {
                            let mut on_disk = Vec::new();
                            for path in changed {
                                let file = file_on_disk(fs.as_ref(), &path).await;
                                on_disk.push((path, file));
                            }
                            on_disk
                        }
                    })
                    .await;
                let unread = this.update(cx, |this, cx| {
                    let mut unread = Vec::new();
                    for (path, file) in on_disk {
                        match file {
                            Some(file) => unread.push(file),
                            None => {
                                this.files.remove(&path);
                            }
                        }
                    }
                    if unread.is_empty() {
                        this.resolve(cx);
                    }
                    unread
                })?;
                Self::read_files(this, &fs, unread, cx).await?;
            }

            let mut recheck = cx.background_executor().timer(RECHECK).fuse();
            futures::select_biased! {
                batch = events.next() => {
                    if let Some(batch) = batch {
                        changes = this.read_with(cx, |this, _| {
                            this.changes_of(&batch, &sessions_folder, &running_folder)
                        })?;
                        // Files that change all the time must not keep the other look away.
                        let now = cx.background_executor().now();
                        changes.running |= now.duration_since(last_look) >= RECHECK;
                    }
                }
                _ = recheck => changes.running = true,
            }
        }
    }

    fn changes_of(
        &self,
        events: &[PathEvent],
        sessions_folder: &Path,
        running_folder: &Path,
    ) -> Changes {
        let mut changes = Changes::default();
        for event in events {
            let path = event.path.as_path();
            if event.kind == Some(PathEventKind::Rescan) {
                changes.everything = true;
                changes.running = true;
            } else if path.starts_with(running_folder) {
                changes.running = true;
            } else if path == sessions_folder {
                changes.everything = true;
            } else if self.session_folders.contains(path) {
                // It goes away. What happens in it has events of its own.
                changes.everything |= event.kind == Some(PathEventKind::Removed);
            } else if let Some(parent) = path.parent() {
                if parent == sessions_folder {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    changes.everything |=
                        self.places.iter().any(|place| place.has_sessions_in(&name));
                } else if self.session_folders.contains(parent) && session_id_of(path).is_some() {
                    changes.files.insert(path.to_path_buf());
                }
            }
        }
        changes
    }

    /// Returns the files that have to be read, the newest first.
    fn take_scan(&mut self, scan: Scan, cx: &mut Context<Self>) -> Vec<FileOnDisk> {
        self.places = scan.places;
        self.session_folders = scan.folders;
        let paths = scan
            .files
            .iter()
            .map(|file| file.path.as_path())
            .collect::<HashSet<_>>();
        self.files.retain(|path, _| paths.contains(path.as_path()));
        let mut unread = scan
            .files
            .into_iter()
            .filter(|file| {
                self.files.get(&file.path).is_none_or(|known| {
                    known.on_disk.modified != file.modified || known.on_disk.length != file.length
                })
            })
            .collect::<Vec<_>>();
        unread.sort_by_cached_key(|file| std::cmp::Reverse(file.modified.timestamp_for_user()));
        if unread.is_empty() {
            self.resolve(cx);
        }
        unread
    }

    async fn read_files(
        this: &WeakEntity<Self>,
        fs: &Arc<dyn Fs>,
        unread: Vec<FileOnDisk>,
        cx: &mut AsyncApp,
    ) -> anyhow::Result<()> {
        let batches = unread.chunks(BATCH).map(<[_]>::to_vec).collect::<Vec<_>>();
        let last = batches.len().saturating_sub(1);
        for (index, batch) in batches.into_iter().enumerate() {
            let fs = fs.clone();
            let read = cx
                .background_spawn(async move {
                    let mut read = Vec::new();
                    for on_disk in batch {
                        // An error is told with the next change of the file, if it stays.
                        if let Some(session) = read_file(fs.as_ref(), &on_disk.path).await.log_err()
                        {
                            read.push(KnownFile { on_disk, session });
                        }
                    }
                    read
                })
                .await;
            this.update(cx, |this, cx| {
                for file in read {
                    this.files.insert(file.on_disk.path.clone(), file);
                }
                if index == 0 || index == last {
                    this.resolve(cx);
                }
            })?;
        }
        Ok(())
    }

    /// Whether another program has the session of Claude Code open right now.
    pub fn check_running(&self, session_id: SharedString, cx: &App) -> Task<Option<Running>> {
        match self.fs.clone() {
            Some(fs) => check_running(fs, session_id, cx),
            None => Task::ready(None),
        }
    }

    /// Asks the agents for their sessions, each once while the list is shown.
    pub fn ask_agents(&mut self, agents: Vec<ConnectedAgent>, cx: &mut Context<Self>) {
        if !self.is_on || self.viewers.is_empty() {
            return;
        }
        for agent in agents {
            // Its files say the same, and more.
            if is_claude(agent.agent_id.as_ref()) && agent.remote.is_none() {
                continue;
            }
            let connection = Rc::as_ptr(&agent.connection).cast::<()>() as usize;
            if !self.asked.insert(connection) {
                continue;
            }
            let Some(list) = agent.connection.session_list(cx) else {
                continue;
            };
            let ConnectedAgent {
                agent_id, remote, ..
            } = agent;
            cx.spawn(async move |this, cx| {
                let mut sessions = Vec::new();
                let mut cursor = None;
                for _ in 0..MOST_PAGES {
                    let request = AgentSessionListRequest {
                        cursor: cursor.clone(),
                        ..Default::default()
                    };
                    let answer = cx.update(|cx| list.list_sessions(request, cx)).await?;
                    sessions.extend(answer.sessions);
                    match answer.next_cursor {
                        Some(next) if Some(&next) != cursor.as_ref() => cursor = Some(next),
                        _ => break,
                    }
                }
                this.update(cx, |this, cx| {
                    if !this.is_on {
                        return;
                    }
                    let host = ProjectKey::new(PathList::default(), remote.as_ref()).host;
                    this.by_agents.insert(
                        (agent_id.clone(), host),
                        ListedByAgent {
                            agent_id,
                            remote,
                            sessions,
                        },
                    );
                    this.resolve(cx);
                })
            })
            .detach_and_log_err(cx);
        }
    }

    /// Says for each session under which project it stands.
    fn resolve(&mut self, cx: &mut Context<Self>) {
        let mut found = Vec::<Found>::new();
        let mut positions = HashMap::<SessionConversation, usize>::default();
        // Thousands of sessions are in a few folders, and to compare folders takes time.
        let mut places_by_name = HashMap::<&OsStr, Vec<&Place>>::default();
        let mut sessions = Vec::new();
        for file in self.files.values() {
            let Some(name) = file.on_disk.path.parent().and_then(Path::file_name) else {
                continue;
            };
            let places = places_by_name.entry(name).or_insert_with(|| {
                let name = name.to_string_lossy();
                self.places
                    .iter()
                    .filter(|place| place.has_sessions_in(&name))
                    .collect()
            });
            sessions.extend(found_in_file(file, &name.to_string_lossy(), places));
        }
        for listed in self.by_agents.values() {
            let mut places = HashMap::<&Path, Option<Place>>::default();
            for session in &listed.sessions {
                let Some(folder) = session
                    .work_dirs
                    .as_ref()
                    .and_then(|folders| folders.ordered_paths().next())
                else {
                    continue;
                };
                let place = places
                    .entry(folder.as_path())
                    .or_insert_with(|| self.place_at_agent(listed, folder));
                if let Some(place) = place {
                    sessions.push(found_at_agent(listed, session, place));
                }
            }
        }
        for session in sessions {
            match positions.get(&session.session.conversation) {
                // A session that was moved can have a file in both folders.
                Some(position) => {
                    if let Some(known) = found.get_mut(*position)
                        && known.session.time < session.session.time
                    {
                        *known = session;
                    }
                }
                None => {
                    positions.insert(session.session.conversation, found.len());
                    found.push(session);
                }
            }
        }
        found.sort_by_cached_key(|found| {
            (
                std::cmp::Reverse(found.session.time),
                found.session.session_id.to_string(),
            )
        });
        if self.found != found {
            self.found = found;
            cx.notify();
        }
    }

    /// The folder of the list in which a session of an agent stands.
    fn place_at_agent(&self, listed: &ListedByAgent, folder: &Path) -> Option<Place> {
        let host = ProjectKey::new(PathList::default(), listed.remote.as_ref()).host;
        self.listed_folders
            .iter()
            .find(|known| known.project.host == host && is_same_folder(&known.folder, folder))
            .map(|known| Place {
                project: known.project.clone(),
                main_folder: known.folder.clone(),
                folder: known.folder.clone(),
                resolved: known.folder.clone(),
            })
            .or_else(|| {
                self.places
                    .iter()
                    .find(|place| host.is_none() && place.is(folder))
                    .cloned()
            })
    }
}

/// `places` are those whose sessions are in folders with this name.
fn found_in_file(file: &KnownFile, name: &str, places: &[&Place]) -> Option<Found> {
    let session = file.session.as_ref()?;
    let first = places.first().copied();
    let place = match &session.folder {
        Some(folder) => places
            .iter()
            .copied()
            .find(|place| place.is(folder))
            // Two folders can have the same name there, and then the session is of the other one.
            // A folder with another name is one of another computer, or one that was renamed.
            .or_else(|| first.filter(|_| !is_sessions_folder_of(name, folder)))?,
        None => first?,
    };
    let modified = DateTime::<Utc>::from(file.on_disk.modified.timestamp_for_user());
    Some(Found {
        project: place.project.clone(),
        is_print_run: session.is_print_run,
        session: Rc::new(OutsideSession {
            conversation: SessionConversation::Thread(outside_thread_id(
                CLAUDE_AGENT_ID,
                &file.on_disk.id,
            )),
            agent_id: AgentId::new(CLAUDE_AGENT_ID),
            session_id: file.on_disk.id.clone().into(),
            title: session.title.clone().map(SharedString::from),
            folder: place.folder.clone(),
            main_folder: place.main_folder.clone(),
            remote: None,
            branch: session.branch.clone().map(SharedString::from),
            created_at: session.created_at,
            time: session.last_message_at.unwrap_or(modified),
        }),
    })
}

fn found_at_agent(listed: &ListedByAgent, session: &AgentSessionInfo, place: &Place) -> Found {
    Found {
        project: place.project.clone(),
        is_print_run: false,
        session: Rc::new(OutsideSession {
            conversation: SessionConversation::Thread(outside_thread_id(
                listed.agent_id.as_ref(),
                &session.session_id.0,
            )),
            agent_id: listed.agent_id.clone(),
            session_id: session.session_id.0.to_string().into(),
            title: session.title.clone(),
            folder: place.folder.clone(),
            main_folder: place.main_folder.clone(),
            remote: listed.remote.clone(),
            branch: None,
            created_at: session.created_at,
            // Without a time, it stands below those that have one.
            time: session
                .updated_at
                .or(session.created_at)
                .unwrap_or(DateTime::UNIX_EPOCH),
        }),
    }
}

fn check_running(fs: Arc<dyn Fs>, session_id: SharedString, cx: &App) -> Task<Option<Running>> {
    if !OutsideSessionsSettings::get_global(cx).is_on {
        return Task::ready(None);
    }
    let folder = claude_folder(cx).join("sessions");
    cx.background_spawn(async move {
        read_running(fs.as_ref(), &folder)
            .await
            .remove(session_id.as_ref())
    })
}

/// For the tabs of sessions, which can be there before any list.
pub(crate) fn runs_elsewhere(
    conversation: SessionConversation,
    session_id: SharedString,
    cx: &App,
) -> Task<bool> {
    let check = check_running(<dyn Fs>::global(cx), session_id, cx);
    let joins = matches!(conversation, SessionConversation::Terminal(_));
    cx.background_spawn(async move {
        check
            .await
            .is_some_and(|running| !(joins && running.is_in_background))
    })
}

async fn scan(fs: &dyn Fs, sessions_folder: &Path, listed: Vec<ListedFolder>) -> Scan {
    let mut places = Vec::<Place>::new();
    let listed = listed
        .into_iter()
        .filter(|listed| listed.project.host.is_none())
        .collect::<Vec<_>>();
    for listed in &listed {
        places.push(place(fs, listed, listed.folder.clone()).await);
    }
    for listed in &listed {
        for worktree in worktrees_of(fs, &listed.folder).await {
            if !places.iter().any(|place| place.is(&worktree)) {
                places.push(place(fs, listed, worktree).await);
            }
        }
    }

    let mut scan = Scan {
        places,
        ..Scan::default()
    };
    for folder in entries(fs, sessions_folder).await {
        let name = folder.file_name().unwrap_or_default().to_string_lossy();
        if !scan.places.iter().any(|place| place.has_sessions_in(&name)) {
            continue;
        }
        for path in entries(fs, &folder).await {
            scan.files.extend(file_on_disk(fs, &path).await);
        }
        scan.folders.insert(folder);
    }
    scan
}

async fn place(fs: &dyn Fs, listed: &ListedFolder, folder: PathBuf) -> Place {
    let resolved = match fs.canonicalize(&folder).await {
        Ok(resolved) => SanitizedPath::new(&resolved).as_path().to_path_buf(),
        // The folder can be gone. Its sessions are still there.
        Err(_) => folder.clone(),
    };
    Place {
        project: listed.project.clone(),
        main_folder: listed.folder.clone(),
        folder,
        resolved,
    }
}

/// The other checkouts of a repository, as Git keeps them.
async fn worktrees_of(fs: &dyn Fs, folder: &Path) -> Vec<PathBuf> {
    let mut worktrees = Vec::new();
    for record in entries(fs, &folder.join(".git").join("worktrees")).await {
        // The file names the `.git` of the worktree.
        if let Ok(link) = fs.load(&record.join("gitdir")).await
            && let Some(worktree) = Path::new(link.trim()).parent()
            && worktree.is_absolute()
        {
            let worktree = worktree.to_string_lossy().into_owned();
            // Git writes forward slashes.
            worktrees.push(PathBuf::from(if cfg!(windows) {
                worktree.replace('/', "\\")
            } else {
                worktree
            }));
        }
    }
    worktrees
}

/// Nothing for a folder that is not there.
async fn entries(fs: &dyn Fs, folder: &Path) -> Vec<PathBuf> {
    match fs.read_dir(folder).await {
        Ok(entries) => {
            entries
                .filter_map(|entry| async { entry.ok() })
                .collect()
                .await
        }
        Err(_) => Vec::new(),
    }
}

async fn file_on_disk(fs: &dyn Fs, path: &Path) -> Option<FileOnDisk> {
    let id = session_id_of(path)?;
    let metadata = fs.metadata(path).await.ok().flatten()?;
    (!metadata.is_dir).then(|| FileOnDisk {
        path: path.to_path_buf(),
        id,
        modified: metadata.mtime,
        length: metadata.len,
    })
}

async fn read_file(fs: &dyn Fs, path: &Path) -> anyhow::Result<Option<SavedSession>> {
    let mut file = fs.open_sync(path).await?;
    Ok(claude_sessions::read_session(file.as_mut())?)
}

/// The sessions that a Claude Code outside Feather has open. The files say it only as a hint: one
/// whose process is gone does not count, and neither does one whose process id went to another
/// program.
async fn read_running(fs: &dyn Fs, folder: &Path) -> HashMap<String, Running> {
    let mut sessions = Vec::<RunningSession>::new();
    for path in entries(fs, folder).await {
        let Some(process_id) = process_id_of(&path) else {
            continue;
        };
        let Ok(file) = fs.open_sync(&path).await else {
            continue;
        };
        let mut content = String::new();
        if file
            .take(LONGEST_RUNNING_FILE)
            .read_to_string(&mut content)
            .is_ok()
        {
            sessions.extend(claude_sessions::running_session(process_id, &content));
        }
    }
    let process_ids = sessions
        .iter()
        .map(|session| session.process_id)
        .collect::<Vec<_>>();
    let processes = feather_efficiency::running_processes(&process_ids);

    let mut running = HashMap::<String, Running>::default();
    for session in sessions {
        let Some(process) = processes.get(&session.process_id) else {
            continue;
        };
        // An agent of Feather can keep its process for a while after its chat was closed.
        let is_own_agent = process.is_below_feather && session.is_driven;
        if !session.is_of_process(process.started_at) || is_own_agent {
            continue;
        }
        let says_more = running
            .get(&session.session_id)
            .is_none_or(|known| known.state == RunningState::Unknown);
        if says_more {
            running.insert(
                session.session_id,
                Running {
                    state: session.state,
                    is_below_feather: process.is_below_feather,
                    is_in_background: session.job_id.is_some(),
                },
            );
        }
    }
    running
}
