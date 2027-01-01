//! The sessions of all projects, those included that are not open. One for all windows. It is
//! brought up to date when its sources say so, and never while a list is drawn.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use agent_ui::{
    AgentPanel, KeptRunning, SessionConversation, SessionGroupId, SessionStore, ThreadId,
    ThreadWork, draft_prompt_store, terminal_thread_metadata_store::TerminalThreadMetadataStore,
    thread_metadata_store::ThreadMetadataStore,
};
use collections::{HashMap, HashSet};
use db::kvp::KeyValueStore;
use feather_schedules::{ScheduledJob, waiting_jobs};
use fs::Fs;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, EntityId, Global, SharedString,
    Subscription, Task, TaskExt as _, WeakEntity,
};
use serde::{Serialize, de::DeserializeOwned};
use settings::SettingsStore;
use util::{ResultExt as _, path_list::PathList};
use workspace::{
    RecentWorkspace, SerializedWorkspaceLocation, WorkspaceDb, history_manager::HistoryManager,
};

use crate::{
    model::{Elsewhere, Project, ProjectKey, Session, ViewOptions},
    outside_sessions::OutsideSessions,
};

/// Agents report many times a second while they write.
pub(crate) const REFRESH_DELAY: Duration = Duration::from_millis(100);
const STORE_NAMESPACE: &str = "feather_agent_sessions";
const OPTIONS_KEY: &str = "view_options";
const ADDED_FOLDERS_KEY: &str = "added_folders";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FolderFacts {
    pub branch: Option<SharedString>,
    pub is_missing: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Changed {
    /// Only what the loaded agents do.
    Work,
    Everything,
}

pub(crate) struct ObservedPanel {
    pub panel: WeakEntity<AgentPanel>,
    window: Option<AnyWindowHandle>,
    _subscriptions: [Subscription; 2],
}

struct GlobalSessionList(Entity<SessionList>);

impl Global for GlobalSessionList {}

pub(crate) struct SessionList {
    pub sessions: Vec<Session>,
    /// Where each session is in `sessions`.
    positions: HashMap<SessionConversation, usize>,
    pub projects: Vec<Project>,
    pub groups: Vec<(SessionGroupId, SharedString)>,
    /// The sessions that were not started in Feather.
    pub outside: Entity<OutsideSessions>,
    /// That of the first window with the list. Nothing is read from the disk before.
    fs: Option<Arc<dyn Fs>>,
    options: ViewOptions,
    recent: Vec<RecentWorkspace>,
    added_folders: Vec<PathBuf>,
    /// The projects of the windows with the list, which can be new and without a session.
    open_projects: Vec<Project>,
    /// Whether each draft without a title has text, which is read from the database once while
    /// the draft is not loaded.
    drafts_with_text: HashMap<ThreadId, bool>,
    facts: HashMap<ProjectKey, FolderFacts>,
    projects_with_facts: HashSet<ProjectKey>,
    pub(crate) panels: HashMap<EntityId, ObservedPanel>,
    /// What the agent of each loaded session does.
    pub(crate) work: HashMap<SessionConversation, ThreadWork>,
    /// What the agent of a loaded session has planned to do by itself.
    jobs: HashMap<SessionConversation, Vec<ScheduledJob>>,
    /// The loaded sessions that go on without their window, with the names of their agents.
    kept: HashMap<SessionConversation, (SharedString, KeptRunning)>,
    changed: Option<Changed>,
    refresh_task: Task<()>,
    recent_task: Task<()>,
    facts_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl SessionList {
    pub fn global(cx: &mut App) -> Entity<Self> {
        if let Some(list) = cx.try_global::<GlobalSessionList>() {
            return list.0.clone();
        }
        let list = cx.new(Self::new);
        cx.set_global(GlobalSessionList(list.clone()));
        list
    }

    fn new(cx: &mut Context<Self>) -> Self {
        let mut subscriptions = Vec::new();
        if let Some(store) = ThreadMetadataStore::try_global(cx) {
            subscriptions.push(cx.observe(&store, |this, _, cx| {
                this.schedule_refresh(Changed::Everything, cx)
            }));
        }
        if let Some(store) = TerminalThreadMetadataStore::try_global(cx) {
            subscriptions.push(cx.observe(&store, |this, _, cx| {
                this.schedule_refresh(Changed::Everything, cx)
            }));
        }
        if let Some(store) = SessionStore::try_global(cx) {
            subscriptions.push(cx.observe(&store, |this, _, cx| {
                this.schedule_refresh(Changed::Everything, cx)
            }));
        }
        let outside = cx.new(OutsideSessions::new);
        subscriptions.push(cx.observe(&outside, |this, _, cx| {
            this.schedule_refresh(Changed::Everything, cx)
        }));
        subscriptions.push(cx.observe_global::<SettingsStore>(|this, cx| {
            this.outside
                .update(cx, |outside, cx| outside.settings_changed(cx));
            this.ask_agents(cx);
        }));
        let mut this = Self {
            sessions: Vec::new(),
            positions: HashMap::default(),
            projects: Vec::new(),
            groups: Vec::new(),
            outside,
            fs: None,
            options: load(OPTIONS_KEY, cx),
            recent: Vec::new(),
            added_folders: load(ADDED_FOLDERS_KEY, cx),
            open_projects: Vec::new(),
            drafts_with_text: HashMap::default(),
            facts: HashMap::default(),
            projects_with_facts: HashSet::default(),
            panels: HashMap::default(),
            work: HashMap::default(),
            jobs: HashMap::default(),
            kept: HashMap::default(),
            changed: None,
            refresh_task: Task::ready(()),
            recent_task: Task::ready(()),
            facts_task: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.rebuild(cx);
        this
    }

    pub fn use_file_system(&mut self, fs: Arc<dyn Fs>, cx: &mut Context<Self>) {
        if self.fs.is_none() {
            self.outside
                .update(cx, |outside, cx| outside.use_file_system(fs.clone(), cx));
            self.fs = Some(fs);
            self.load_recent(cx);
            self.load_facts(cx);
        }
    }

    pub fn observe_panel(
        &mut self,
        panel: Entity<AgentPanel>,
        window: Option<AnyWindowHandle>,
        cx: &mut Context<Self>,
    ) {
        let panel_id = panel.entity_id();
        let connections = panel.read(cx).connection_store().clone();
        let subscriptions = [
            cx.observe(&panel, |this, _, cx| {
                this.schedule_refresh(Changed::Work, cx)
            }),
            cx.observe(&connections, |this, _, cx| this.ask_agents(cx)),
        ];
        cx.observe_release(&panel, move |this, _, cx| {
            this.panels.remove(&panel_id);
            this.schedule_refresh(Changed::Work, cx);
        })
        .detach();
        self.panels.insert(
            panel_id,
            ObservedPanel {
                panel: panel.downgrade(),
                window,
                _subscriptions: subscriptions,
            },
        );
        self.ask_agents(cx);
        self.schedule_refresh(Changed::Work, cx);
    }

    pub fn note_open_project(&mut self, project: Project, cx: &mut Context<Self>) {
        if self
            .open_projects
            .iter()
            .all(|known| known.key != project.key)
        {
            self.open_projects.push(project);
            self.rebuild(cx);
        }
    }

    /// The panel that has the session loaded, and its window.
    pub fn loaded_panel(
        &self,
        conversation: SessionConversation,
        cx: &App,
    ) -> Option<(Entity<AgentPanel>, Option<AnyWindowHandle>)> {
        self.panels.values().find_map(|observed| {
            let panel = observed.panel.upgrade()?;
            let is_loaded = match conversation {
                SessionConversation::Thread(thread_id) => panel
                    .read(cx)
                    .conversation_view_for_id(&thread_id, cx)
                    .is_some(),
                SessionConversation::Terminal(terminal_id) => {
                    panel.read(cx).has_terminal(terminal_id)
                }
            };
            is_loaded.then_some((panel, observed.window))
        })
    }

    pub fn session(&self, conversation: SessionConversation) -> Option<&Session> {
        self.sessions.get(*self.positions.get(&conversation)?)
    }

    pub fn options(&self) -> ViewOptions {
        self.options
    }

    pub fn set_options(&mut self, options: ViewOptions, cx: &mut Context<Self>) {
        if self.options != options {
            self.options = options;
            save(OPTIONS_KEY, &options, cx);
            cx.notify();
        }
    }

    pub fn facts(&self, project: &ProjectKey) -> Option<&FolderFacts> {
        self.facts.get(project)
    }

    pub fn add_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        if !self.added_folders.contains(&folder) {
            self.added_folders.push(folder);
            save(ADDED_FOLDERS_KEY, &self.added_folders, cx);
            self.rebuild(cx);
        }
    }

    /// Takes a project without sessions off the list.
    pub fn remove_project(&mut self, project: &ProjectKey, cx: &mut Context<Self>) {
        let count = self.added_folders.len();
        self.added_folders.retain(|folder| {
            ProjectKey::new(PathList::new(std::slice::from_ref(folder)), None) != *project
        });
        if self.added_folders.len() != count {
            save(ADDED_FOLDERS_KEY, &self.added_folders, cx);
        }
        let (removed, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.recent)
            .into_iter()
            .partition(|recent| recent_key(recent) == *project);
        self.recent = kept;
        self.rebuild(cx);

        let database = WorkspaceDb::global(cx);
        let Some(fs) = self.fs.clone() else {
            return;
        };
        cx.spawn(async move |_, cx| {
            for recent in removed {
                let deleted = database
                    .delete_recent_workspace_group(&recent, fs.as_ref())
                    .await?;
                cx.update(|cx| {
                    if let Some(history) = HistoryManager::global(cx) {
                        history.update(cx, |history, cx| {
                            for workspace_id in deleted {
                                history.delete_history(workspace_id, cx);
                            }
                        });
                    }
                });
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub fn load_recent(&mut self, cx: &mut Context<Self>) {
        let database = WorkspaceDb::global(cx);
        let Some(fs) = self.fs.clone() else {
            return;
        };
        self.recent_task = cx.spawn(async move |this, cx| {
            let Some(recent) = database
                .recent_project_workspaces(fs.as_ref())
                .await
                .log_err()
            else {
                return;
            };
            this.update(cx, |this, cx| {
                if this.recent != recent {
                    this.recent = recent;
                    this.rebuild(cx);
                }
            })
            .log_err();
        });
    }

    /// Reads the branch of each project, and whether its folders are still there.
    pub fn load_facts(&mut self, cx: &mut Context<Self>) {
        let Some(fs) = self.fs.clone() else {
            return;
        };
        let projects = self
            .projects
            .iter()
            .filter(|project| project.remote.is_none())
            .map(|project| {
                let folders = project.key.folders.ordered_paths().cloned();
                (project.key.clone(), folders.collect::<Vec<_>>())
            })
            .collect::<Vec<_>>();
        self.projects_with_facts = self
            .projects
            .iter()
            .map(|project| project.key.clone())
            .collect();
        self.facts_task = cx.spawn(async move |this, cx| {
            let facts = cx
                .background_spawn(async move {
                    let mut facts = HashMap::default();
                    for (project, folders) in projects {
                        facts.insert(project, folder_facts(fs.as_ref(), &folders).await);
                    }
                    facts
                })
                .await;
            this.update(cx, |this, cx| {
                if this.facts != facts {
                    this.facts = facts;
                    cx.notify();
                }
            })
            .log_err();
        });
    }

    fn schedule_refresh(&mut self, changed: Changed, cx: &mut Context<Self>) {
        let is_scheduled = self.changed.is_some();
        self.changed = self.changed.max(Some(changed));
        if is_scheduled {
            return;
        }
        self.refresh_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REFRESH_DELAY).await;
            this.update(cx, |this, cx| this.refresh(cx)).log_err();
        });
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(changed) = self.changed.take() else {
            return;
        };
        let work = self.loaded_work(cx);
        let jobs = self.loaded_jobs(cx);
        if jobs != self.jobs {
            self.jobs = jobs;
            cx.notify();
        }
        let kept = self.loaded_kept(cx);
        if kept != self.kept {
            self.kept = kept;
            cx.notify();
        }
        let has_same_sessions = work.len() == self.work.len()
            && work
                .keys()
                .all(|conversation| self.work.contains_key(conversation));
        if changed == Changed::Work && has_same_sessions {
            if work != self.work {
                for session in &mut self.sessions {
                    if let Some(work) = work.get(&session.conversation) {
                        session.work = *work;
                    }
                }
                self.work = work;
                cx.notify();
            }
            return;
        }
        self.work = work;
        self.rebuild(cx);
    }

    fn loaded_work(&mut self, cx: &App) -> HashMap<SessionConversation, ThreadWork> {
        self.panels
            .retain(|_, observed| observed.panel.upgrade().is_some());
        let mut work = HashMap::default();
        for panel in self
            .panels
            .values()
            .filter_map(|observed| observed.panel.upgrade())
        {
            for session in panel.read(cx).loaded_sessions(cx) {
                let entry = work.entry(session.conversation).or_insert(session.work);
                if session.work != ThreadWork::Idle {
                    *entry = session.work;
                }
            }
        }
        work
    }

    fn loaded_jobs(&self, cx: &App) -> HashMap<SessionConversation, Vec<ScheduledJob>> {
        self.panels
            .values()
            .filter_map(|observed| observed.panel.upgrade())
            .flat_map(|panel| panel.read(cx).loaded_sessions(cx))
            .filter(|session| !session.jobs.is_empty())
            .map(|session| (session.conversation, session.jobs))
            .collect()
    }

    fn loaded_kept(&self, cx: &App) -> HashMap<SessionConversation, (SharedString, KeptRunning)> {
        self.panels
            .values()
            .filter_map(|observed| observed.panel.upgrade())
            .flat_map(|panel| panel.read(cx).loaded_sessions(cx))
            .filter(|session| session.kept.is_kept())
            .map(|session| (session.conversation, (session.agent, session.kept)))
            .collect()
    }

    /// Who keeps a loaded session running, and why. Empty for one that ends with its window.
    pub fn keep_texts(&self, conversation: SessionConversation) -> Vec<String> {
        self.kept
            .get(&conversation)
            .map_or_else(Vec::new, |(agent, kept)| kept.texts(agent))
    }

    /// The jobs that a session still waits for. Time passes without a change of the list.
    pub fn waiting_jobs(&self, conversation: SessionConversation) -> Vec<ScheduledJob> {
        self.jobs.get(&conversation).map_or_else(Vec::new, |jobs| {
            waiting_jobs(jobs, feather_schedules::now())
        })
    }

    /// Called when the user changed something, which has to show at once.
    pub fn rebuild(&mut self, cx: &mut Context<Self>) {
        let store = SessionStore::try_global(cx);
        let extras = |conversation: SessionConversation| {
            store
                .as_ref()
                .map(|store| store.read(cx).extras(conversation))
                .unwrap_or_default()
        };
        let work = |conversation: &SessionConversation| {
            self.work
                .get(conversation)
                .copied()
                .unwrap_or(ThreadWork::Idle)
        };
        let mut sessions = Vec::new();
        let mut drafts_with_text = std::mem::take(&mut self.drafts_with_text);
        drafts_with_text.retain(|thread_id, _| {
            !self
                .work
                .contains_key(&SessionConversation::Thread(*thread_id))
        });

        if let Some(threads) = ThreadMetadataStore::try_global(cx) {
            for metadata in threads.read(cx).entries() {
                let conversation = SessionConversation::Thread(metadata.thread_id);
                let folders = metadata.folder_paths();
                if folders.is_empty() {
                    continue;
                }
                let title = metadata.title();
                // A session that was opened and never used is no session yet.
                if metadata.is_draft()
                    && title.is_none()
                    && !self.work.contains_key(&conversation)
                    && !*drafts_with_text
                        .entry(metadata.thread_id)
                        .or_insert_with(|| {
                            draft_prompt_store::draft_has_user_content(
                                metadata.thread_id,
                                std::iter::empty(),
                                cx,
                            )
                        })
                {
                    continue;
                }
                let main_folders = Some(metadata.main_worktree_paths())
                    .filter(|paths| !paths.is_empty())
                    .unwrap_or(folders);
                let remote = metadata.remote_connection.clone();
                sessions.push(Session {
                    conversation,
                    project: ProjectKey::new(main_folders.clone(), remote.as_ref()),
                    folders: folders.clone(),
                    remote,
                    title: title.unwrap_or_else(|| "New Session".into()),
                    agent: metadata.agent_id.0.clone(),
                    external_id: metadata
                        .session_id
                        .as_ref()
                        .map(|session_id| session_id.0.clone().into()),
                    time: metadata.interacted_at.unwrap_or(metadata.updated_at),
                    archived: metadata.archived,
                    work: work(&conversation),
                    extras: extras(conversation),
                    elsewhere: Elsewhere::default(),
                });
            }
        }

        if let Some(terminals) = TerminalThreadMetadataStore::try_global(cx) {
            for metadata in terminals.read(cx).entries() {
                let conversation = SessionConversation::Terminal(metadata.terminal_id);
                let folders = metadata.folder_paths();
                if folders.is_empty() {
                    continue;
                }
                let main_folders = Some(metadata.main_worktree_paths())
                    .filter(|paths| !paths.is_empty())
                    .unwrap_or(folders);
                let remote = metadata.remote_connection.clone();
                let extras = extras(conversation);
                let title = metadata.editable_title();
                sessions.push(Session {
                    conversation,
                    project: ProjectKey::new(main_folders.clone(), remote.as_ref()),
                    folders: folders.clone(),
                    remote,
                    title: if title.trim().is_empty() {
                        "Terminal".into()
                    } else {
                        title
                    },
                    agent: metadata
                        .agent
                        .as_ref()
                        .map(|agent| agent.id.clone())
                        .unwrap_or_default(),
                    external_id: metadata
                        .agent
                        .as_ref()
                        .and_then(|agent| agent.conversation.clone()),
                    time: extras.active_at.map_or(metadata.created_at, |active| {
                        active.max(metadata.created_at)
                    }),
                    archived: extras.terminal_archived,
                    work: work(&conversation),
                    extras,
                    elsewhere: Elsewhere::default(),
                });
            }
        }

        self.drafts_with_text = drafts_with_text;
        self.add_outside_sessions(&mut sessions, cx);

        let mut projects = Vec::new();
        let mut known = HashSet::default();
        let recent = self.recent.iter().map(|recent| Project {
            key: recent_key(recent),
            remote: match &recent.location {
                SerializedWorkspaceLocation::Local => None,
                SerializedWorkspaceLocation::Remote(remote) => Some(remote.clone()),
            },
            last_opened: Some(recent.timestamp),
            listed: true,
        });
        let added = self.added_folders.iter().map(|folder| Project {
            key: ProjectKey::new(PathList::new(std::slice::from_ref(folder)), None),
            remote: None,
            last_opened: None,
            listed: true,
        });
        let of_sessions = sessions.iter().map(|session| Project {
            key: session.project.clone(),
            remote: session.remote.clone(),
            last_opened: None,
            listed: false,
        });
        let open = self.open_projects.iter().cloned();
        for project in recent.chain(added).chain(of_sessions).chain(open) {
            if !project.key.folders.is_empty() && known.insert(project.key.clone()) {
                projects.push(project);
            }
        }

        self.groups = store
            .as_ref()
            .map(|store| store.read(cx).groups().to_vec())
            .unwrap_or_default();
        self.positions = sessions
            .iter()
            .enumerate()
            .map(|(position, session)| (session.conversation, position))
            .collect();
        self.sessions = sessions;
        self.projects = projects;
        let projects = &self.projects;
        self.outside
            .update(cx, |outside, cx| outside.set_projects(projects, cx));
        if known != self.projects_with_facts {
            self.load_facts(cx);
        }
        cx.notify();
    }
}

fn recent_key(recent: &RecentWorkspace) -> ProjectKey {
    let remote = match &recent.location {
        SerializedWorkspaceLocation::Local => None,
        SerializedWorkspaceLocation::Remote(remote) => Some(remote),
    };
    ProjectKey::new(recent.identity_paths.clone(), remote)
}

async fn folder_facts(fs: &dyn Fs, folders: &[PathBuf]) -> FolderFacts {
    let mut is_missing = false;
    for folder in folders {
        is_missing |= !fs.is_dir(folder).await;
    }
    let branch = match folders.first() {
        Some(folder) => branch_of(fs, folder).await,
        None => None,
    };
    FolderFacts { branch, is_missing }
}

/// `None` for a folder without Git and for a commit without a branch.
async fn branch_of(fs: &dyn Fs, folder: &Path) -> Option<SharedString> {
    let dot_git = folder.join(".git");
    let git_folder = if fs.is_dir(&dot_git).await {
        dot_git
    } else {
        // A checkout whose repository is elsewhere has a file that names it.
        let link = fs.load(&dot_git).await.ok()?;
        folder.join(link.strip_prefix("gitdir:")?.trim())
    };
    let head = fs.load(&git_folder.join("HEAD")).await.ok()?;
    head.trim()
        .strip_prefix("ref: refs/heads/")
        .map(|branch| branch.to_string().into())
}

fn load<T: DeserializeOwned + Default>(key: &str, cx: &App) -> T {
    KeyValueStore::global(cx)
        .scoped(STORE_NAMESPACE)
        .read(key)
        .log_err()
        .flatten()
        .and_then(|value| serde_json::from_str(&value).log_err())
        .unwrap_or_default()
}

fn save<T: Serialize>(key: &'static str, value: &T, cx: &App) {
    let store = KeyValueStore::global(cx);
    let value = serde_json::to_string(value);
    cx.background_spawn(async move {
        store
            .scoped(STORE_NAMESPACE)
            .write(key.to_string(), value?)
            .await?;
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
}
