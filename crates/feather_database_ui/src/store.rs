//! The data sources of a project and their connections. It lives as long as the project window.

use crate::{
    cancelled, closed,
    console::Console,
    data_source_dialog::DataSourceDialog,
    password_prompt::{PasswordAnswer, PasswordPrompt},
    result_view::ResultView,
    session::Session,
    update_in,
};
use anyhow::{Context as _, Result};
use collections::{HashMap, HashSet};
use credentials_provider::CredentialsProvider;
use db::kvp::KeyValueStore;
use feather_database::{
    Connection, ConnectionSettings, DataSource, DataSourceStore, DatabaseError, Engine, ErrorKind,
    JdbcUrl, Location, Password, RunOptions, SchemaCache, Support, TransactionState,
    credentials::{self, is_same_server},
    split_statements,
};
use futures::{FutureExt as _, channel::oneshot, future::Shared};
use gpui::{
    App, AppContext as _, AsyncApp, AsyncWindowContext, Context, Entity, EntityId, EventEmitter,
    Global, SharedString, Subscription, Task, WeakEntity, Window,
};
use gpui_tokio::Tokio;
use project::{
    Project, WorktreeId,
    trusted_worktrees::{TrustedWorktrees, TrustedWorktreesEvent},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use util::ResultExt as _;
use workspace::Workspace;

const PROJECT_FOLDER: &str = ".idea";
const BINDINGS_NAMESPACE: &str = "feather_database_consoles";
const LOCAL_NAMESPACE: &str = "feather_database_local";
/// Statements of one data source that the history keeps.
const KEPT_STATEMENTS: usize = 200;
const LONGEST_KEPT_STATEMENT: usize = 20_000;
pub const NOT_TRUSTED: &str =
    "This project is not trusted, so Feather connects to no database of it. Trust it first.";

type ConnectTask = Shared<Task<Result<Connection, DatabaseError>>>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SourceId {
    pub worktree_id: WorktreeId,
    /// The `uuid` in `dataSources.xml`.
    pub id: SharedString,
}

/// A part of the schema that is read by itself.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Level {
    /// The names of the schemas, with the objects of the default one.
    Schemas,
    Objects(String),
    Table(String, String),
}

pub struct Source {
    pub id: SourceId,
    pub data: DataSource,
    pub cache: Arc<SchemaCache>,
    connection: Option<Connection>,
    connecting: Option<ConnectTask>,
    loading: HashSet<Level>,
    errors: HashMap<Level, DatabaseError>,
    /// Grows with each disconnect, so that late answers are dropped.
    generation: usize,
}

/// Which schemas of a data source the tree shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShownSchemas {
    /// The one where names without a schema are looked up.
    #[default]
    Default,
    All,
    Chosen(Vec<String>),
}

/// How the tree of the Database window lists the objects of a schema.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TreeView {
    /// Tables, views and the rest in folders of their own.
    pub groups_by_kind: bool,
    pub shows_empty_groups: bool,
    /// The names of the kinds that are not listed.
    pub hidden: BTreeSet<String>,
}

impl Default for TreeView {
    fn default() -> Self {
        Self {
            groups_by_kind: true,
            shows_empty_groups: false,
            hidden: BTreeSet::new(),
        }
    }
}

/// What this computer remembers about a data source. It is not part of the project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceOptions {
    #[serde(default)]
    pub startup_script: String,
    /// `None` for the usual interval, zero for none.
    #[serde(default)]
    pub keep_alive_seconds: Option<u64>,
    #[serde(default)]
    pub connect_timeout_seconds: Option<u64>,
    #[serde(default)]
    pub manual_commit: bool,
    #[serde(default)]
    pub schemas: ShownSchemas,
}

/// Kept in the database of the application, never in a file of the project, because statements and
/// values can quote rows.
#[derive(Default, Serialize, Deserialize)]
struct LocalState {
    /// By the id of the data source.
    #[serde(default)]
    options: BTreeMap<String, SourceOptions>,
    /// The newest last, by the id of the data source.
    #[serde(default)]
    history: BTreeMap<String, Vec<String>>,
    /// The last value of each parameter, by its name.
    #[serde(default)]
    parameters: BTreeMap<String, String>,
    #[serde(default)]
    tree_view: TreeView,
}

struct Root {
    worktree_id: WorktreeId,
    path: Arc<Path>,
    local: LocalState,
    sources: Vec<Source>,
    error: Option<SharedString>,
    is_loaded: bool,
    generation: usize,
}

/// What a console file belongs to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    /// The id of the data source in the file of the project.
    pub source: String,
    #[serde(default)]
    pub schema: Option<String>,
    /// Results go below the console instead of into the results window.
    #[serde(default)]
    pub in_editor_results: bool,
}

struct KnownPassword {
    source: SourceId,
    settings: ConnectionSettings,
    password: Password,
}

pub enum PasswordChange {
    Keep,
    Set(Password),
    /// To the server that the data source has from now on.
    Move,
    Forget,
}

pub struct SaveRequest {
    pub worktree_id: WorktreeId,
    pub source: Option<SourceId>,
    pub name: String,
    pub settings: ConnectionSettings,
    /// As the password in the credential store knows them.
    pub previous: Option<ConnectionSettings>,
    pub password: PasswordChange,
    /// The URL as the user typed it, when it says more than the settings do.
    pub url: Option<JdbcUrl>,
}

pub enum StoreEvent {
    /// The schemas of a data source are there for the first time.
    Opened(SourceId),
    ConsoleClosed(EntityId),
}

pub struct DatabaseStore {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    roots: Vec<Root>,
    passwords: Vec<KnownPassword>,
    /// One question for a password at a time.
    question: Arc<futures::lock::Mutex<()>>,
    credentials: Arc<dyn CredentialsProvider>,
    sessions: Vec<WeakEntity<Session>>,
    views: Vec<WeakEntity<ResultView>>,
    /// The tabs of the editor area that hold a result, by the id of the tab.
    editors: Vec<(EntityId, WeakEntity<ResultView>)>,
    /// By the buffer of the file.
    consoles: HashMap<EntityId, Entity<Console>>,
    bindings: BTreeMap<String, Binding>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Default)]
struct DatabaseStores(HashMap<EntityId, WeakEntity<DatabaseStore>>);

impl Global for DatabaseStores {}

impl EventEmitter<StoreEvent> for DatabaseStore {}

impl Source {
    pub fn settings(&self) -> Option<&ConnectionSettings> {
        match &self.data.support {
            Support::Supported(settings) => Some(settings),
            Support::Unsupported(_) => None,
        }
    }

    pub fn engine(&self) -> Option<Engine> {
        self.settings().map(|settings| settings.engine)
    }

    pub fn name(&self) -> SharedString {
        if self.data.name.is_empty() {
            "Unnamed".into()
        } else {
            self.data.name.clone().into()
        }
    }

    pub fn is_connected(&self) -> bool {
        self.connection.is_some()
    }

    pub fn is_loading(&self, level: &Level) -> bool {
        self.loading.contains(level)
    }

    pub fn error(&self, level: &Level) -> Option<&DatabaseError> {
        self.errors.get(level)
    }

    /// Whether nothing is known of it and nothing is on its way, so that the tree has nothing to
    /// show below it.
    pub fn is_unread(&self) -> bool {
        self.connecting.is_none()
            && self.loading.is_empty()
            && self.errors.is_empty()
            && self.cache.snapshot().schemas.is_none()
    }

    fn close(&mut self) {
        self.connection = None;
        self.connecting = None;
        self.loading.clear();
        self.errors.clear();
        self.generation += 1;
        self.cache = Arc::new(SchemaCache::new(self.engine().unwrap_or(Engine::Sqlite)));
    }
}

/// One spelling for each file: a path that was joined from parts can hold both separators, and
/// the path of an open file holds only the one of the system.
fn binding_key(path: &Path) -> String {
    path.components()
        .collect::<PathBuf>()
        .to_string_lossy()
        .into_owned()
}

impl DatabaseStore {
    /// The store of a project, which lives as long as somebody holds it.
    pub fn of_project(project: &Entity<Project>, cx: &mut App) -> Entity<Self> {
        if let Some(store) = Self::existing(project, cx) {
            return store;
        }
        let store = cx.new(|cx| Self::new(project.clone(), cx));
        let stores = cx.default_global::<DatabaseStores>();
        stores.0.retain(|_, store| store.upgrade().is_some());
        stores.0.insert(project.entity_id(), store.downgrade());
        store
    }

    pub fn existing(project: &Entity<Project>, cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<DatabaseStores>()?
            .0
            .get(&project.entity_id())?
            .upgrade()
    }

    pub fn all(cx: &App) -> Vec<Entity<Self>> {
        cx.try_global::<DatabaseStores>()
            .into_iter()
            .flat_map(|stores| stores.0.values())
            .filter_map(WeakEntity::upgrade)
            .collect()
    }

    fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let mut subscriptions =
            vec![
                cx.subscribe(
                    &project,
                    |this, _, event: &project::Event, cx| match event {
                        project::Event::WorktreeAdded(_) | project::Event::WorktreeRemoved(_) => {
                            this.update_roots(cx)
                        }
                        project::Event::WorktreeUpdatedEntries(worktree_id, changes)
                            if changes
                                .iter()
                                .any(|(path, _, _)| is_watched(path.as_unix_str())) =>
                        {
                            this.reload_root(*worktree_id, cx)
                        }
                        _ => {}
                    },
                ),
            ];
        if let Some(trusted) = TrustedWorktrees::try_get_global(cx) {
            subscriptions
                .push(cx.subscribe(&trusted, |_, _, _: &TrustedWorktreesEvent, cx| cx.notify()));
        }
        let mut this = Self {
            project,
            workspace: WeakEntity::new_invalid(),
            roots: Vec::new(),
            passwords: Vec::new(),
            question: Arc::default(),
            credentials: zed_credentials_provider::global(cx),
            sessions: Vec::new(),
            views: Vec::new(),
            editors: Vec::new(),
            consoles: HashMap::default(),
            bindings: BTreeMap::new(),
            _subscriptions: subscriptions,
        };
        this.update_roots(cx);
        this
    }

    pub fn set_workspace(&mut self, workspace: WeakEntity<Workspace>) {
        self.workspace = workspace;
    }

    pub fn workspace(&self) -> &WeakEntity<Workspace> {
        &self.workspace
    }

    pub fn project(&self) -> &Entity<Project> {
        &self.project
    }

    /// The files of the data sources are read on this computer.
    pub fn is_supported(&self, cx: &App) -> bool {
        self.project.read(cx).is_local()
    }

    pub fn has_restricted_folders(&self, cx: &App) -> bool {
        TrustedWorktrees::has_restricted_worktrees(&self.project.read(cx).worktree_store(), cx)
    }

    fn is_trusted(&self, worktree_id: WorktreeId, cx: &mut App) -> bool {
        let worktree_store = self.project.read(cx).worktree_store();
        match TrustedWorktrees::try_get_global(cx) {
            Some(trusted) => trusted.update(cx, |trusted, cx| {
                trusted.can_trust(&worktree_store, worktree_id, cx)
            }),
            None => true,
        }
    }

    // The files

    fn update_roots(&mut self, cx: &mut Context<Self>) {
        if !self.is_supported(cx) {
            return;
        }
        let worktrees: Vec<_> = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .filter(|worktree| !worktree.read(cx).is_single_file())
            .map(|worktree| {
                let worktree = worktree.read(cx);
                (worktree.id(), worktree.abs_path())
            })
            .collect();
        self.roots
            .retain(|root| worktrees.iter().any(|(id, _)| *id == root.worktree_id));
        for (worktree_id, path) in worktrees {
            if self
                .roots
                .iter()
                .any(|root| root.worktree_id == worktree_id)
            {
                continue;
            }
            let bindings = KeyValueStore::global(cx)
                .scoped(BINDINGS_NAMESPACE)
                .read(&path.to_string_lossy())
                .log_err()
                .flatten()
                .and_then(|text| {
                    serde_json::from_str::<BTreeMap<String, Binding>>(&text).log_err()
                });
            self.bindings.extend(bindings.unwrap_or_default());
            let local = KeyValueStore::global(cx)
                .scoped(LOCAL_NAMESPACE)
                .read(&path.to_string_lossy())
                .log_err()
                .flatten()
                .and_then(|text| serde_json::from_str(&text).log_err())
                .unwrap_or_default();
            self.roots.push(Root {
                worktree_id,
                path,
                local,
                sources: Vec::new(),
                error: None,
                is_loaded: false,
                generation: 0,
            });
            self.reload_root(worktree_id, cx);
        }
        cx.notify();
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<_> = self.roots.iter().map(|root| root.worktree_id).collect();
        for worktree_id in ids {
            self.reload_root(worktree_id, cx);
        }
    }

    fn reload_root(&mut self, worktree_id: WorktreeId, cx: &mut Context<Self>) {
        self.load_root(worktree_id, cx).detach();
    }

    fn load_root(&mut self, worktree_id: WorktreeId, cx: &mut Context<Self>) -> Task<()> {
        let Some(root) = self
            .roots
            .iter_mut()
            .find(|root| root.worktree_id == worktree_id)
        else {
            return Task::ready(());
        };
        root.generation += 1;
        let generation = root.generation;
        let files = files_of(&root.path);
        let load = cx.background_spawn(async move { files.load() });
        cx.spawn(async move |this, cx| {
            let result = load.await;
            // The project was closed when this fails.
            this.update(cx, |this, cx| {
                if let Some(root) = this
                    .roots
                    .iter_mut()
                    .find(|root| root.worktree_id == worktree_id)
                    && root.generation == generation
                {
                    root.take(result);
                    cx.notify();
                }
            })
            .ok();
        })
    }

    pub fn sources(&self) -> impl Iterator<Item = &Source> {
        self.roots.iter().flat_map(|root| &root.sources)
    }

    pub fn source(&self, id: &SourceId) -> Option<&Source> {
        self.sources().find(|source| source.id == *id)
    }

    fn source_mut(&mut self, id: &SourceId) -> Option<&mut Source> {
        self.roots
            .iter_mut()
            .flat_map(|root| &mut root.sources)
            .find(|source| source.id == *id)
    }

    pub fn is_loaded(&self) -> bool {
        self.roots.iter().all(|root| root.is_loaded)
    }

    pub fn file_errors(&self) -> impl Iterator<Item = &SharedString> {
        self.roots.iter().filter_map(|root| root.error.as_ref())
    }

    /// Where a new data source goes.
    pub fn first_folder(&self) -> Option<WorktreeId> {
        self.roots.first().map(|root| root.worktree_id)
    }

    pub fn folder_path(&self, worktree_id: WorktreeId) -> Option<Arc<Path>> {
        self.roots
            .iter()
            .find(|root| root.worktree_id == worktree_id)
            .map(|root| root.path.clone())
    }

    pub fn save(&mut self, request: SaveRequest, cx: &mut Context<Self>) -> Task<Result<SourceId>> {
        let Some(path) = self.folder_path(request.worktree_id) else {
            return Task::ready(Err(anyhow::anyhow!("Open a folder first.")));
        };
        let provider = self.credentials.clone();
        cx.spawn(async move |this, cx| {
            let SaveRequest {
                worktree_id,
                source,
                name,
                settings,
                previous,
                password,
                url,
            } = request;
            let files = files_of(&path);
            let id = cx
                .background_spawn({
                    let settings = settings.clone();
                    let id = source.as_ref().map(|source| source.id.to_string());
                    async move {
                        let id = files.save(id.as_deref(), &name, &settings)?;
                        if let Some(url) = url {
                            files.set_url(&id, &url)?;
                        }
                        anyhow::Ok(id)
                    }
                })
                .await?;
            let user = settings.user.clone().unwrap_or_default();
            let stored = match &password {
                PasswordChange::Keep => Ok(()),
                PasswordChange::Set(password) => {
                    credentials::write_password(&*provider, &id, &settings, &user, password, cx)
                        .await
                }
                PasswordChange::Move => match &previous {
                    Some(previous) => {
                        move_password(&*provider, &id, previous, &settings, &user, cx).await
                    }
                    None => Ok(()),
                },
                PasswordChange::Forget => Ok(()),
            };
            let source = SourceId {
                worktree_id,
                id: id.clone().into(),
            };
            // Nothing asks for the old server any more, so its password must not stay behind.
            if let Some(previous) = &previous
                && (matches!(password, PasswordChange::Forget)
                    || !is_same_server(previous, &settings))
            {
                credentials::delete_password(&*provider, &id, previous, cx)
                    .await
                    .log_err();
            }
            let load = this.update(cx, |this, cx| {
                this.passwords.retain(|known| known.source != source);
                this.load_root(worktree_id, cx)
            })?;
            load.await;
            stored.context("The data source is saved, but its password could not be stored")?;
            Ok(source)
        })
    }

    pub fn remove(&mut self, id: &SourceId, cx: &mut Context<Self>) -> Task<Result<()>> {
        let Some(path) = self.folder_path(id.worktree_id) else {
            return Task::ready(Ok(()));
        };
        let settings = self.source(id).and_then(Source::settings).cloned();
        self.disconnect(id, cx);
        self.passwords.retain(|known| known.source != *id);
        self.change_local(id.worktree_id, cx, |local| {
            local.options.remove(id.id.as_ref());
            local.history.remove(id.id.as_ref());
        });
        let provider = self.credentials.clone();
        let id = id.clone();
        cx.spawn(async move |this, cx| {
            let files = files_of(&path);
            cx.background_spawn({
                let id = id.id.to_string();
                async move { files.remove(&id) }
            })
            .await?;
            if let Some(settings) = settings {
                credentials::delete_password(&*provider, &id.id, &settings, cx)
                    .await
                    .log_err();
            }
            let load = this.update(cx, |this, cx| this.load_root(id.worktree_id, cx))?;
            load.await;
            Ok(())
        })
    }

    pub fn has_stored_password(&self, id: &SourceId, cx: &mut Context<Self>) -> Task<bool> {
        let Some(settings) = self.source(id).and_then(Source::settings).cloned() else {
            return Task::ready(false);
        };
        let provider = self.credentials.clone();
        let id = id.id.clone();
        cx.spawn(async move |_, cx| {
            credentials::read_password(&*provider, &id, &settings, cx)
                .await
                .log_err()
                .flatten()
                .is_some()
        })
    }

    /// The password for a test of `settings`. It never goes to another server than its own.
    pub fn password_for_test(
        &self,
        id: &SourceId,
        settings: &ConnectionSettings,
        cx: &mut Context<Self>,
    ) -> Task<Option<Password>> {
        let Some(source) = self.source(id) else {
            return Task::ready(None);
        };
        let Some(own) = source.settings().cloned() else {
            return Task::ready(None);
        };
        if !is_same_server(&own, settings) {
            return Task::ready(None);
        }
        let known = self
            .known_password(id, &own)
            .or_else(|| source.data.url_password.clone());
        let provider = self.credentials.clone();
        let id = id.id.clone();
        cx.spawn(async move |_, cx| {
            let stored = credentials::read_password(&*provider, &id, &own, cx)
                .await
                .log_err()
                .flatten();
            stored.or(known)
        })
    }

    /// Whether a connection may be made for this folder, asked by the user.
    pub fn check_trust(&self, worktree_id: WorktreeId, cx: &mut App) -> Result<(), DatabaseError> {
        if self.is_trusted(worktree_id, cx) {
            Ok(())
        } else {
            Err(DatabaseError::new(ErrorKind::AccessDenied, NOT_TRUSTED))
        }
    }

    // Connections

    fn known_password(&self, id: &SourceId, settings: &ConnectionSettings) -> Option<Password> {
        self.passwords
            .iter()
            .find(|known| {
                known.source == *id
                    && is_same_server(&known.settings, settings)
                    && known.settings.user == settings.user
            })
            .map(|known| known.password.clone())
    }

    fn set_known_password(
        &mut self,
        id: &SourceId,
        settings: &ConnectionSettings,
        password: Option<Password>,
    ) {
        self.passwords.retain(|known| known.source != *id);
        self.passwords
            .extend(password.map(|password| KnownPassword {
                source: id.clone(),
                settings: settings.clone(),
                password,
            }));
    }

    /// Opens a new connection, and asks for what is missing. Only for something the user started.
    pub fn connect(
        &mut self,
        id: &SourceId,
        schema: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<Connection, DatabaseError>> {
        let failed = |kind, message: &str| Task::ready(Err(DatabaseError::new(kind, message)));
        let Some(source) = self.source(id) else {
            return failed(
                ErrorKind::Settings,
                "This data source is no longer in the project.",
            );
        };
        let settings = match &source.data.support {
            Support::Supported(settings) => settings.clone(),
            Support::Unsupported(reason) => return failed(ErrorKind::Unsupported, reason),
        };
        let name = source.name();
        let url_password = source.data.url_password.clone();
        if let Err(error) = self.check_trust(id.worktree_id, cx) {
            return Task::ready(Err(error));
        }
        if settings.ssh.as_ref().is_some_and(|ssh| ssh.host.is_empty()) {
            let message = "The SSH configuration of this data source is stored outside the project. Enter its host.";
            self.open_dialog(id.clone(), message, window, cx);
            return failed(ErrorKind::Settings, message);
        }
        let mut settings = with_schema(settings, schema);
        let options = self.options(id);
        if let Some(seconds) = options.keep_alive_seconds {
            settings.keep_alive = (seconds > 0).then(|| Duration::from_secs(seconds));
        }
        if let Some(seconds) = options
            .connect_timeout_seconds
            .filter(|seconds| *seconds > 0)
        {
            settings.connect_timeout = Duration::from_secs(seconds);
        }
        let startup_script = options.startup_script;
        let runtime = Tokio::handle(cx);
        let provider = self.credentials.clone();
        let question = self.question.clone();
        let id = id.clone();
        cx.spawn_in(window, async move |this, cx| {
            let is_server = matches!(settings.location, Location::Server { .. });
            let mut password = this
                .read_with(cx, |this, _| this.known_password(&id, &settings))
                .map_err(|_| closed())?;
            if password.is_none() && is_server {
                password = credentials::read_password(&*provider, &id.id, &settings, cx)
                    .await
                    .log_err()
                    .flatten()
                    .or(url_password);
            }
            let mut remembers = false;
            loop {
                let error =
                    match Connection::open(settings.clone(), password.clone(), runtime.clone())
                        .await
                    {
                        Ok(connection) => {
                            if remembers && let Some(password) = &password {
                                credentials::write_password(
                                    &*provider,
                                    &id.id,
                                    &settings,
                                    settings.user.as_deref().unwrap_or(""),
                                    password,
                                    cx,
                                )
                                .await
                                .log_err();
                            }
                            run_startup_script(&connection, &startup_script).await?;
                            return Ok(connection);
                        }
                        Err(error) => error,
                    };
                if error.kind != ErrorKind::WrongPassword || !is_server {
                    return Err(error);
                }
                let _question = question.lock().await;
                // Another connection may have asked in the meantime.
                let known = this
                    .read_with(cx, |this, _| this.known_password(&id, &settings))
                    .map_err(|_| closed())?;
                if known.is_some() && known != password {
                    password = known;
                    continue;
                }
                let answer = ask_password(&this, &name, &settings, password.is_some(), &error, cx);
                let answer = match answer {
                    Some(answer) => answer.await.ok(),
                    None => None,
                };
                let typed = answer.as_ref().map(|answer| answer.password.clone());
                this.update(cx, |this, _| {
                    this.set_known_password(&id, &settings, typed.clone())
                })
                .map_err(|_| closed())?;
                let Some(answer) = answer else {
                    return Err(error);
                };
                remembers = answer.remembers;
                password = typed;
            }
        })
    }

    fn open_dialog(
        &self,
        id: SourceId,
        message: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let store = cx.entity();
        // The dialog reads this store, which is being updated right now.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    DataSourceDialog::open(
                        workspace,
                        &store,
                        Some(id),
                        Some(message.into()),
                        window,
                        cx,
                    );
                })
                .log_err();
        });
    }

    /// The connection for the tree, the completion and nothing else, so that an open transaction of
    /// a console never holds it up.
    fn schema_connection(
        &mut self,
        id: &SourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ConnectTask {
        let Some(source) = self.source(id) else {
            return Task::ready(Err(closed())).shared();
        };
        if let Some(connection) = &source.connection {
            return Task::ready(Ok(connection.clone())).shared();
        }
        if let Some(connecting) = &source.connecting {
            return connecting.clone();
        }
        let connect = self.connect(id, None, window, cx);
        let Some(source) = self.source_mut(id) else {
            return Task::ready(Err(closed())).shared();
        };
        let generation = source.generation;
        let task = cx
            .spawn({
                let id = id.clone();
                async move |this, cx| {
                    let result = connect.await;
                    this.update(cx, |this, cx| {
                        let source = this
                            .source_mut(&id)
                            .filter(|source| source.generation == generation)
                            .ok_or_else(cancelled)?;
                        source.connecting = None;
                        source.connection = result.as_ref().ok().cloned();
                        cx.notify();
                        result
                    })
                    .map_err(|_| closed())?
                }
            })
            .shared();
        if let Some(source) = self.source_mut(id) {
            source.connecting = Some(task.clone());
        }
        cx.notify();
        task
    }

    // The schema

    /// Reads a part of the schema that somebody wants to see.
    pub fn load(
        &mut self,
        id: &SourceId,
        level: Level,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.read_schema(
            id,
            level.clone(),
            window,
            cx,
            async move |cache, connection| match level {
                Level::Schemas => {
                    cache.load_schemas(&connection).await?;
                    let default = cache.snapshot().default_schema.clone();
                    if let Some(default) = default {
                        cache.load_objects(&connection, &default).await?;
                    }
                    Ok(())
                }
                Level::Objects(schema) => cache.load_objects(&connection, &schema).await,
                Level::Table(schema, table) => cache.load_table(&connection, &schema, &table).await,
            },
        );
    }

    /// Reads again what was read before.
    pub fn refresh(&mut self, id: &SourceId, window: &mut Window, cx: &mut Context<Self>) {
        let has_schemas = self
            .source(id)
            .is_some_and(|source| source.cache.snapshot().schemas.is_some());
        if !has_schemas {
            self.load(id, Level::Schemas, window, cx);
            return;
        }
        self.read_schema(id, Level::Schemas, window, cx, async |cache, connection| {
            cache.refresh(&connection).await
        });
    }

    /// What the completion of a console needs. Reads nothing twice.
    pub fn load_for_completion(
        &mut self,
        id: &SourceId,
        schema: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.source(id) else {
            return;
        };
        let snapshot = source.cache.snapshot();
        let name = schema.clone().or_else(|| snapshot.default_schema.clone());
        let is_known = name
            .and_then(|name| snapshot.schema(&name).cloned())
            .and_then(|schema| schema.objects.clone())
            .is_some_and(|objects| objects.tables.iter().all(|table| table.columns.is_some()));
        if is_known {
            return;
        }
        self.read_schema(
            id,
            Level::Schemas,
            window,
            cx,
            async move |cache, connection| {
                if cache.snapshot().schemas.is_none() {
                    cache.load_schemas(&connection).await?;
                }
                let name = schema.or_else(|| cache.snapshot().default_schema.clone());
                if let Some(name) = name {
                    cache.load_objects(&connection, &name).await?;
                    cache.load_columns(&connection, &name).await?;
                }
                Ok(())
            },
        );
    }

    fn read_schema<Read>(
        &mut self,
        id: &SourceId,
        level: Level,
        window: &mut Window,
        cx: &mut Context<Self>,
        read: Read,
    ) where
        Read: AsyncFnOnce(Arc<SchemaCache>, Connection) -> Result<(), DatabaseError> + 'static,
    {
        let Some(source) = self.source_mut(id) else {
            return;
        };
        if !source.loading.insert(level.clone()) {
            return;
        }
        source.errors.remove(&level);
        let was_open = source.cache.snapshot().schemas.is_some();
        let connection = self.schema_connection(id, window, cx);
        let Some(source) = self.source(id) else {
            return;
        };
        let cache = source.cache.clone();
        let generation = source.generation;
        let id = id.clone();
        cx.spawn(async move |this, cx| {
            let result = match connection.await {
                Ok(connection) => read(cache, connection).await,
                Err(error) => Err(error),
            };
            // The project was closed when this fails.
            this.update(cx, |this, cx| {
                let Some(source) = this
                    .source_mut(&id)
                    .filter(|source| source.generation == generation)
                else {
                    return;
                };
                source.loading.remove(&level);
                let is_open = source.cache.snapshot().schemas.is_some();
                if let Err(error) = result {
                    if error.kind == ErrorKind::ConnectionLost {
                        source.connection = None;
                    }
                    source.errors.insert(level, error);
                }
                if is_open && !was_open {
                    cx.emit(StoreEvent::Opened(id));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// The SQL that makes an object of a data source whose schema is on the screen.
    pub fn definition(
        &mut self,
        id: &SourceId,
        schema: String,
        object: feather_database::schema::SchemaObject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<String, DatabaseError>> {
        self.with_schema_connection(id, window, cx, async move |connection, _| {
            feather_database::schema::definition(&connection, &schema, &object).await
        })
    }

    /// Does something with the connection of the tree, and draws the tree again afterwards.
    pub fn with_schema_connection<R: 'static>(
        &mut self,
        id: &SourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl AsyncFnOnce(Connection, Arc<SchemaCache>) -> Result<R, DatabaseError> + 'static,
    ) -> Task<Result<R, DatabaseError>> {
        let connection = self.schema_connection(id, window, cx);
        let Some(cache) = self.source(id).map(|source| source.cache.clone()) else {
            return Task::ready(Err(closed()));
        };
        cx.spawn(async move |this, cx| {
            let result = match connection.await {
                Ok(connection) => work(connection, cache).await,
                Err(error) => Err(error),
            };
            // The project was closed when this fails.
            this.update(cx, |_, cx| cx.notify()).ok();
            result
        })
    }

    /// The columns, keys and indexes of one table, read again.
    pub fn table(
        &mut self,
        id: &SourceId,
        schema: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<Arc<feather_database::schema::Table>, DatabaseError>> {
        self.with_schema_connection(id, window, cx, async move |connection, cache| {
            if cache.snapshot().schemas.is_none() {
                cache.load_schemas(&connection).await?;
            }
            cache.load_objects(&connection, &schema).await?;
            cache.load_table(&connection, &schema, &name).await?;
            cache
                .snapshot()
                .table(Some(&schema), &name)
                .map(|(_, table)| table.clone())
                .ok_or_else(|| {
                    DatabaseError::new(ErrorKind::Statement, "There is no such table any more.")
                })
        })
    }

    // What this computer remembers

    fn local(&self, worktree_id: WorktreeId) -> Option<&LocalState> {
        self.roots
            .iter()
            .find(|root| root.worktree_id == worktree_id)
            .map(|root| &root.local)
    }

    fn change_local(
        &mut self,
        worktree_id: WorktreeId,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut LocalState),
    ) {
        let Some(root) = self
            .roots
            .iter_mut()
            .find(|root| root.worktree_id == worktree_id)
        else {
            return;
        };
        change(&mut root.local);
        if let Some(text) = serde_json::to_string(&root.local).log_err() {
            let database = KeyValueStore::global(cx);
            let key = root.path.to_string_lossy().into_owned();
            db::write_and_log(cx, move || async move {
                database.scoped(LOCAL_NAMESPACE).write(key, text).await
            });
        }
        cx.notify();
    }

    pub fn options(&self, id: &SourceId) -> SourceOptions {
        self.local(id.worktree_id)
            .and_then(|local| local.options.get(id.id.as_ref()))
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_options(&mut self, id: &SourceId, options: SourceOptions, cx: &mut Context<Self>) {
        if self.options(id) == options {
            return;
        }
        let key = id.id.to_string();
        self.change_local(id.worktree_id, cx, |local| {
            local.options.insert(key, options);
        });
    }

    pub fn tree_view(&self, worktree_id: WorktreeId) -> TreeView {
        self.local(worktree_id)
            .map(|local| local.tree_view.clone())
            .unwrap_or_default()
    }

    /// Lists the tree of every folder like this from now on.
    pub fn set_tree_view(&mut self, view: &TreeView, cx: &mut Context<Self>) {
        let folders: Vec<WorktreeId> = self.roots.iter().map(|root| root.worktree_id).collect();
        for worktree_id in folders {
            self.change_local(worktree_id, cx, |local| local.tree_view = view.clone());
        }
        cx.notify();
    }

    /// The statements that ran, the newest first.
    pub fn history(&self, id: &SourceId) -> Vec<String> {
        self.local(id.worktree_id)
            .and_then(|local| local.history.get(id.id.as_ref()))
            .map(|statements| statements.iter().rev().cloned().collect())
            .unwrap_or_default()
    }

    /// Remembers a statement, unless it can hold a password.
    pub fn add_history(&mut self, id: &SourceId, statement: &str, cx: &mut Context<Self>) {
        let lowercase = statement.to_lowercase();
        let holds_a_secret = ["password", "identified by", "identified with"]
            .iter()
            .any(|word| lowercase.contains(word));
        if holds_a_secret || statement.len() > LONGEST_KEPT_STATEMENT {
            return;
        }
        let key = id.id.to_string();
        let statement = statement.to_string();
        self.change_local(id.worktree_id, cx, |local| {
            let statements = local.history.entry(key).or_default();
            statements.retain(|known| *known != statement);
            statements.push(statement);
            let surplus = statements.len().saturating_sub(KEPT_STATEMENTS);
            statements.drain(..surplus);
        });
    }

    pub fn parameter_value(&self, worktree_id: WorktreeId, name: &str) -> Option<String> {
        self.local(worktree_id)?.parameters.get(name).cloned()
    }

    pub fn set_parameter_values(
        &mut self,
        worktree_id: WorktreeId,
        values: &[(String, String)],
        cx: &mut Context<Self>,
    ) {
        let kept: Vec<_> = values
            .iter()
            .filter(|(name, _)| {
                let name = name.to_lowercase();
                !["password", "secret", "token"]
                    .iter()
                    .any(|word| name.contains(word))
            })
            .cloned()
            .collect();
        self.change_local(worktree_id, cx, |local| local.parameters.extend(kept));
    }

    /// Closes the connections of a data source. Open transactions are rolled back, so ask first.
    pub fn disconnect(&mut self, id: &SourceId, cx: &mut Context<Self>) {
        for session in self.sessions() {
            if session.read(cx).source == *id {
                session.update(cx, |session, cx| session.disconnect(cx));
            }
        }
        if let Some(source) = self.source_mut(id) {
            source.close();
        }
        cx.notify();
    }

    pub fn engine(&self, id: &SourceId) -> Option<Engine> {
        self.source(id)?.engine()
    }

    // Sessions, results and consoles

    pub fn add_session(&mut self, session: WeakEntity<Session>) {
        self.sessions.retain(|session| session.upgrade().is_some());
        self.sessions.push(session);
    }

    pub fn sessions(&self) -> Vec<Entity<Session>> {
        self.sessions
            .iter()
            .filter_map(WeakEntity::upgrade)
            .collect()
    }

    /// The sessions with a transaction that is still open, of one data source or of all.
    pub fn open_transactions(&self, id: Option<&SourceId>, cx: &App) -> Vec<Entity<Session>> {
        self.sessions()
            .into_iter()
            .filter(|session| {
                let session = session.read(cx);
                session.transaction() != TransactionState::None
                    && id.is_none_or(|id| session.source == *id)
            })
            .collect()
    }

    pub fn add_editor(&mut self, tab: EntityId, view: WeakEntity<ResultView>) {
        self.editors.retain(|(_, view)| view.upgrade().is_some());
        self.editors.push((tab, view));
    }

    /// The results of these tabs.
    pub fn views_of_tabs(&self, tabs: &[EntityId]) -> Vec<Entity<ResultView>> {
        self.editors
            .iter()
            .filter(|(tab, _)| tabs.contains(tab))
            .filter_map(|(_, view)| view.upgrade())
            .collect()
    }

    pub fn add_view(&mut self, view: WeakEntity<ResultView>) {
        self.views.retain(|view| view.upgrade().is_some());
        self.views.push(view);
    }

    pub fn has_unsubmitted_changes(&self, cx: &App) -> bool {
        self.views
            .iter()
            .filter_map(WeakEntity::upgrade)
            .any(|view| view.read(cx).has_changes())
    }

    pub fn console(&self, buffer_id: EntityId) -> Option<&Entity<Console>> {
        self.consoles.get(&buffer_id)
    }

    pub fn consoles(&self) -> impl Iterator<Item = &Entity<Console>> {
        self.consoles.values()
    }

    pub fn insert_console(&mut self, buffer_id: EntityId, console: Entity<Console>) {
        self.consoles.insert(buffer_id, console);
    }

    /// Ends the session of a console whose last editor is gone.
    pub fn close_console(&mut self, buffer_id: EntityId, cx: &mut Context<Self>) {
        if self.consoles.remove(&buffer_id).is_some() {
            cx.emit(StoreEvent::ConsoleClosed(buffer_id));
            cx.notify();
        }
    }

    pub fn binding(&self, path: &Path) -> Option<(SourceId, Option<String>)> {
        let binding = self.bindings.get(&binding_key(path))?;
        let source = self
            .sources()
            .find(|source| source.data.id == binding.source)?;
        Some((source.id.clone(), binding.schema.clone()))
    }

    /// The files that were consoles of this data source.
    pub fn console_files(&self, source: &SourceId) -> Vec<PathBuf> {
        self.bindings
            .iter()
            .filter(|(_, binding)| *binding.source == *source.id)
            .map(|(path, _)| PathBuf::from(path))
            .collect()
    }

    pub fn unbind(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.bindings.remove(&binding_key(path));
        for worktree_id in self
            .roots
            .iter()
            .map(|root| root.worktree_id)
            .collect::<Vec<_>>()
        {
            self.save_bindings(worktree_id, cx);
        }
        cx.notify();
    }

    pub fn bind(
        &mut self,
        path: &Path,
        source: &SourceId,
        schema: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let in_editor_results = self.shows_results_in_editor(path);
        self.bindings.insert(
            binding_key(path),
            Binding {
                source: source.id.to_string(),
                schema,
                in_editor_results,
            },
        );
        self.save_bindings(source.worktree_id, cx);
        cx.notify();
    }

    pub fn shows_results_in_editor(&self, path: &Path) -> bool {
        self.bindings
            .get(&binding_key(path))
            .is_some_and(|binding| binding.in_editor_results)
    }

    pub fn set_results_in_editor(&mut self, path: &Path, shows: bool, cx: &mut Context<Self>) {
        let Some((source, _)) = self.binding(path) else {
            return;
        };
        if let Some(binding) = self.bindings.get_mut(&binding_key(path)) {
            binding.in_editor_results = shows;
        }
        self.save_bindings(source.worktree_id, cx);
        cx.notify();
    }

    fn save_bindings(&self, worktree_id: WorktreeId, cx: &App) {
        let Some(root) = self
            .roots
            .iter()
            .find(|root| root.worktree_id == worktree_id)
        else {
            return;
        };
        let own: BTreeMap<_, _> = self
            .bindings
            .iter()
            .filter(|(_, binding)| {
                root.sources
                    .iter()
                    .any(|source| source.data.id == binding.source)
            })
            .collect();
        if let Some(text) = serde_json::to_string(&own).log_err() {
            let database = KeyValueStore::global(cx);
            let key = root.path.to_string_lossy().into_owned();
            db::write_and_log(cx, move || async move {
                database.scoped(BINDINGS_NAMESPACE).write(key, text).await
            });
        }
    }

    #[cfg(test)]
    pub fn set_credentials(&mut self, credentials: Arc<dyn CredentialsProvider>) {
        self.credentials = credentials;
    }
}

impl Root {
    fn take(&mut self, result: Result<Vec<DataSource>>) {
        self.is_loaded = true;
        let loaded = match result {
            Ok(loaded) => {
                self.error = None;
                loaded
            }
            Err(error) => {
                self.error = Some(format!("{error:#}").into());
                return;
            }
        };
        let mut before = std::mem::take(&mut self.sources);
        self.sources = loaded
            .into_iter()
            .map(|data| {
                let known = before
                    .iter()
                    .position(|source| source.data.id == data.id)
                    .map(|index| before.swap_remove(index));
                match known {
                    Some(mut source) => {
                        let is_same = source.data.support == data.support;
                        source.data = data;
                        // The tree must not go on with a server that is no longer in the file.
                        if !is_same {
                            source.close();
                        }
                        source
                    }
                    None => {
                        let engine = match &data.support {
                            Support::Supported(settings) => settings.engine,
                            Support::Unsupported(_) => Engine::Sqlite,
                        };
                        Source {
                            id: SourceId {
                                worktree_id: self.worktree_id,
                                id: data.id.clone().into(),
                            },
                            data,
                            cache: Arc::new(SchemaCache::new(engine)),
                            connection: None,
                            connecting: None,
                            loading: HashSet::default(),
                            errors: HashMap::default(),
                            generation: 0,
                        }
                    }
                }
            })
            .collect();
    }
}

fn is_watched(path: &str) -> bool {
    matches!(
        path,
        ".idea" | ".idea/dataSources.xml" | ".idea/dataSources.local.xml" | ".idea/sshConfigs.xml"
    )
}

fn files_of(root: &Path) -> DataSourceStore {
    DataSourceStore::new(
        root.join(PROJECT_FOLDER),
        Some(util::paths::home_dir().as_path()),
    )
}

/// The settings with `schema` as the place where names without a schema are looked up.
fn with_schema(mut settings: ConnectionSettings, schema: Option<&str>) -> ConnectionSettings {
    let Some(schema) = schema else {
        return settings;
    };
    match settings.engine {
        Engine::PostgreSql => settings.search_path = vec![schema.to_string()],
        Engine::MySql | Engine::MariaDb => {
            if let Location::Server { database, .. } = &mut settings.location {
                *database = Some(schema.to_string());
            }
        }
        Engine::Sqlite => {}
    }
    settings
}

/// Runs what the user wants to run on every new connection. A statement that needs a question is
/// not run, because nobody is asked here.
async fn run_startup_script(connection: &Connection, script: &str) -> Result<(), DatabaseError> {
    let statements: Vec<String> = split_statements(script, connection.engine())
        .iter()
        .map(|statement| statement.text(script).to_string())
        .collect();
    if statements.is_empty() {
        return Ok(());
    }
    let failed = |message: &str| {
        DatabaseError::new(
            ErrorKind::Settings,
            format!("The startup script of the data source failed. {message}"),
        )
    };
    let execution = connection
        .execute(statements, RunOptions::default())
        .map_err(|_| {
            failed("It has a statement that can delete data, which Feather does not run by itself.")
        })?;
    execution
        .collect()
        .await
        .map_err(|error| failed(&error.message))?;
    Ok(())
}

async fn move_password(
    provider: &dyn CredentialsProvider,
    id: &str,
    from: &ConnectionSettings,
    to: &ConnectionSettings,
    user: &str,
    cx: &AsyncApp,
) -> Result<()> {
    if let Some(password) = credentials::read_password(provider, id, from, cx).await? {
        credentials::write_password(provider, id, to, user, &password, cx).await?;
    }
    Ok(())
}

fn ask_password(
    store: &WeakEntity<DatabaseStore>,
    name: &SharedString,
    settings: &ConnectionSettings,
    is_wrong: bool,
    error: &DatabaseError,
    cx: &mut AsyncWindowContext,
) -> Option<oneshot::Receiver<PasswordAnswer>> {
    let workspace = store
        .read_with(cx, |store, _| store.workspace.clone())
        .ok()?;
    let user = settings.user.clone().unwrap_or_default();
    let message = is_wrong.then(|| error.message.clone().into());
    update_in(&workspace, cx, |workspace, window, cx| {
        PasswordPrompt::open(workspace, name.clone(), user, message, window, cx)
    })
}
