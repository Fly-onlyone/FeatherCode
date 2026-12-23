//! The sessions of a project with their environments, and the requests that were sent from its
//! window. It lives as long as the project window.

use crate::{
    document::HttpDocument,
    http_settings::client_settings,
    interaction::{
        EngineMessage, FinishedRequest, Question, RequestEvent, RequestFailure, StartedRequest,
        WindowInteraction,
    },
    prompts::{self, PassphrasePrompt},
    update_in,
};
use collections::HashMap;
use db::kvp::KeyValueStore;
use editor::RunMarkState;
use feather_http::{
    DeviceCode, HttpError, HttpSession, PRIVATE_FILE, PUBLIC_FILE, RunReport, RunRequest,
    Selection, StreamHandle, StreamMessage, parse,
};
use feather_http_script::QuickJsEngine;
use futures::StreamExt as _;
use gpui::{
    App, AppContext as _, AsyncWindowContext, Context, Entity, EntityId, EventEmitter, Global,
    SharedString, Subscription, Task, WeakEntity, Window,
};
use gpui_tokio::{JoinError, Tokio};
use http::StatusCode;
use project::{
    Project, WorktreeId,
    trusted_worktrees::{TrustedWorktrees, TrustedWorktreesEvent},
};
use settings::SettingsStore;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use util::ResultExt as _;
use workspace::Workspace;

const ENVIRONMENTS_NAMESPACE: &str = "feather_http_environments";
const KEPT_ENTRIES: usize = 50;
/// The oldest messages of an endless stream make room.
const KEPT_MESSAGES: usize = 10_000;
const MOST_MESSAGES_AT_ONCE: usize = 512;

pub type EntryId = usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryState {
    Running,
    Finished,
    Cancelled,
}

/// One request of a run.
pub struct RequestEntry {
    pub id: EntryId,
    pub run: usize,
    pub file: PathBuf,
    pub name: SharedString,
    pub index: usize,
    pub iteration: usize,
    pub method: SharedString,
    /// As written, and then as it was sent.
    pub address: SharedString,
    pub state: EntryState,
    started: Instant,
    elapsed: Option<Duration>,
    pub status: Option<StatusCode>,
    pub mime_type: Option<String>,
    received: Arc<AtomicU64>,
    /// The start of a body that is still arriving.
    pub preview: Vec<u8>,
    pub messages: VecDeque<StreamMessage>,
    pub messages_left_out: usize,
    /// Of a stream that is open.
    pub handle: Option<StreamHandle>,
    pub device_code: Option<DeviceCode>,
    pub result: Option<FinishedRequest>,
}

impl RequestEntry {
    pub fn elapsed(&self) -> Duration {
        self.elapsed.unwrap_or_else(|| self.started.elapsed())
    }

    pub fn received(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }

    pub fn has_failed(&self) -> bool {
        self.result.as_ref().is_some_and(|result| result.has_failed)
    }

    pub fn is_stream(&self) -> bool {
        self.handle.is_some() || !self.messages.is_empty()
    }
}

/// What to send, as the user chose it.
#[derive(Clone)]
pub struct SendRequest {
    pub path: PathBuf,
    /// The text of the editor. `None` for the file on the disk.
    pub text: Option<String>,
    pub selection: Selection,
}

struct Run {
    id: usize,
    request: SendRequest,
    is_running: bool,
    /// Dropping it ends the connection.
    _task: Task<()>,
}

struct Root {
    session: Arc<HttpSession>,
    environment: Option<String>,
}

pub enum StoreEvent {
    EntryAdded(EntryId),
    EntryChanged(EntryId),
    EntriesRemoved,
    /// A request started or ended.
    StatesChanged,
    /// Something that the variables of the open files depend on changed.
    EnvironmentsChanged,
}

pub struct HttpStore {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    roots: HashMap<PathBuf, Root>,
    /// By the buffer of the file.
    documents: HashMap<EntityId, Entity<HttpDocument>>,
    runs: Vec<Run>,
    entries: Vec<RequestEntry>,
    /// Whether the long lines of responses are wrapped, until the window closes.
    pub wraps_responses: bool,
    next_id: usize,
    _subscriptions: Vec<Subscription>,
}

#[derive(Default)]
struct HttpStores(HashMap<EntityId, WeakEntity<HttpStore>>);

impl Global for HttpStores {}

impl EventEmitter<StoreEvent> for HttpStore {}

impl HttpStore {
    /// The store of a project, which lives as long as somebody holds it.
    pub fn of_project(project: &Entity<Project>, cx: &mut App) -> Entity<Self> {
        if let Some(store) = Self::existing(project, cx) {
            return store;
        }
        let store = cx.new(|cx| Self::new(project.clone(), cx));
        let stores = cx.default_global::<HttpStores>();
        stores.0.retain(|_, store| store.upgrade().is_some());
        stores.0.insert(project.entity_id(), store.downgrade());
        store
    }

    pub fn existing(project: &Entity<Project>, cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<HttpStores>()?
            .0
            .get(&project.entity_id())?
            .upgrade()
    }

    pub(crate) fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = vec![
            cx.subscribe(&project, |_, _, event: &project::Event, cx| {
                if let project::Event::WorktreeUpdatedEntries(_, changes) = event
                    && changes.iter().any(|(path, _, _)| {
                        let path = path.as_unix_str();
                        path.ends_with(PUBLIC_FILE)
                            || path.ends_with(PRIVATE_FILE)
                            || path.ends_with(".proto")
                    })
                {
                    cx.emit(StoreEvent::EnvironmentsChanged);
                }
            }),
            cx.observe_global::<SettingsStore>(|this, cx| {
                let settings = client_settings(cx);
                for root in this.roots.values() {
                    root.session.set_settings(settings.clone());
                }
            }),
        ];
        if let Some(trusted) = TrustedWorktrees::try_get_global(cx) {
            subscriptions.push(cx.subscribe(
                &trusted,
                |_, _, event: &TrustedWorktreesEvent, cx| {
                    if let TrustedWorktreesEvent::Trusted(..) = event {
                        cx.emit(StoreEvent::EnvironmentsChanged);
                    }
                },
            ));
        }
        Self {
            project,
            workspace: WeakEntity::new_invalid(),
            roots: HashMap::default(),
            documents: HashMap::default(),
            runs: Vec::new(),
            entries: Vec::new(),
            wraps_responses: true,
            next_id: 0,
            _subscriptions: subscriptions,
        }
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

    /// The files are read, and the requests are sent, on this computer.
    pub fn is_supported(&self, cx: &App) -> bool {
        self.project.read(cx).is_local()
    }

    // The folders

    fn folders(&self, cx: &App) -> Vec<(WorktreeId, Arc<Path>)> {
        self.project
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx))
            .filter(|worktree| !worktree.is_single_file())
            .map(|worktree| (worktree.id(), worktree.abs_path()))
            .collect()
    }

    /// The project folder of a request file. A scratch file belongs to the first folder of the
    /// window, and a file in a window without one to its own folder.
    pub fn root_of(&self, path: &Path, cx: &App) -> PathBuf {
        let folders = self.folders(cx);
        folders
            .iter()
            .filter(|(_, folder)| path.starts_with(folder))
            .max_by_key(|(_, folder)| folder.components().count())
            .or(folders.first())
            .map(|(_, folder)| folder.to_path_buf())
            .or_else(|| path.parent().map(Path::to_path_buf))
            .unwrap_or_default()
    }

    /// Whether the user trusts the project of the file, and the file. Asking shows the question.
    pub fn is_trusted(&self, path: &Path, cx: &mut App) -> bool {
        let Some(trusted) = TrustedWorktrees::try_get_global(cx) else {
            return true;
        };
        let root = self.root_of(path, cx);
        let mut worktrees: Vec<WorktreeId> = self
            .folders(cx)
            .into_iter()
            .filter(|(_, folder)| **folder == *root)
            .map(|(id, _)| id)
            .collect();
        // Feather keeps the scratch files itself.
        if !path.starts_with(paths::scratches_dir())
            && let Some((worktree, _)) = self.project.read(cx).find_worktree(path, cx)
        {
            worktrees.push(worktree.read(cx).id());
        }
        let worktree_store = self.project.read(cx).worktree_store();
        trusted.update(cx, |trusted, cx| {
            worktrees
                .into_iter()
                .all(|worktree| trusted.can_trust(&worktree_store, worktree, cx))
        })
    }

    pub fn has_restricted_folders(&self, cx: &App) -> bool {
        TrustedWorktrees::has_restricted_worktrees(&self.project.read(cx).worktree_store(), cx)
    }

    fn root(&mut self, path: &Path, cx: &mut App) -> &mut Root {
        let root = self.root_of(path, cx);
        self.roots.entry(root).or_insert_with_key(|root| Root {
            session: Arc::new(HttpSession::new(
                root,
                client_settings(cx),
                Some(Arc::new(QuickJsEngine::default())),
            )),
            environment: KeyValueStore::global(cx)
                .scoped(ENVIRONMENTS_NAMESPACE)
                .read(&root.to_string_lossy())
                .log_err()
                .flatten()
                .filter(|name| !name.is_empty()),
        })
    }

    pub fn session(&mut self, path: &Path, cx: &mut App) -> Arc<HttpSession> {
        self.root(path, cx).session.clone()
    }

    pub fn environment(&mut self, path: &Path, cx: &mut App) -> Option<String> {
        self.root(path, cx).environment.clone()
    }

    /// Chooses the environment for all request files of the project folder, also after a restart.
    pub fn set_environment(&mut self, path: &Path, name: Option<String>, cx: &mut Context<Self>) {
        let key = self.root_of(path, cx).to_string_lossy().into_owned();
        self.root(path, cx).environment = name.clone();
        let database = KeyValueStore::global(cx);
        db::write_and_log(cx, move || async move {
            database
                .scoped(ENVIRONMENTS_NAMESPACE)
                .write(key, name.unwrap_or_default())
                .await
        });
        cx.emit(StoreEvent::EnvironmentsChanged);
        cx.notify();
    }

    /// What the engine needs to look at a file or to send from it.
    pub fn run_request(&mut self, request: &SendRequest, cx: &mut App) -> RunRequest {
        let is_trusted = self.is_trusted(&request.path, cx);
        let mut run = RunRequest::new(&request.path, request.selection, is_trusted);
        run.text = request.text.clone();
        run.environment = self.environment(&request.path, cx);
        run
    }

    // The documents

    pub fn document(&self, buffer: EntityId) -> Option<&Entity<HttpDocument>> {
        self.documents.get(&buffer)
    }

    pub fn document_at(&self, path: &Path, cx: &App) -> Option<&Entity<HttpDocument>> {
        self.documents
            .values()
            .find(|document| document.read(cx).path() == path)
    }

    pub fn insert_document(&mut self, buffer: EntityId, document: Entity<HttpDocument>) {
        self.documents.insert(buffer, document);
    }

    pub fn close_document(&mut self, buffer: EntityId) {
        self.documents.remove(&buffer);
    }

    // The requests

    /// The oldest first.
    pub fn entries(&self) -> &[RequestEntry] {
        &self.entries
    }

    pub fn entry(&self, id: EntryId) -> Option<&RequestEntry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    pub fn is_running(&self) -> bool {
        self.runs.iter().any(|run| run.is_running)
    }

    /// How the last request with this name ended.
    pub fn state_of(&self, file: &Path, name: &str) -> RunMarkState {
        let last = self
            .entries
            .iter()
            .rfind(|entry| entry.name == name && entry.file == file);
        match last {
            Some(entry) if entry.state == EntryState::Running => RunMarkState::Running,
            Some(entry) if entry.state == EntryState::Cancelled => RunMarkState::Ready,
            Some(entry) if entry.has_failed() => RunMarkState::Failed,
            Some(_) => RunMarkState::Passed,
            None => RunMarkState::Ready,
        }
    }

    /// Sends the chosen requests. Returns `false`, and sends nothing, when the project is not
    /// trusted.
    pub fn send(
        &mut self,
        request: SendRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let run_request = self.run_request(&request, cx);
        if !run_request.is_trusted {
            return false;
        }
        let session = self.session(&request.path, cx);
        let parsed = parse(request.text.as_deref().unwrap_or_default());
        let (interaction, messages) =
            WindowInteraction::new(request.path.clone(), Arc::new(parsed));
        let sending = Tokio::spawn(
            cx,
            async move { session.run(run_request, &interaction).await },
        );
        let id = self.next_id();
        let task = cx.spawn_in(window, async move |this, cx| {
            let mut batches = messages.ready_chunks(MOST_MESSAGES_AT_ONCE);
            while let Some(batch) = batches.next().await {
                let questions = update_in(&this, cx, |this, _, cx| this.take(id, batch, cx));
                for question in questions.unwrap_or_default() {
                    answer(&this, question, cx).await;
                }
            }
            let end = sending.await;
            update_in(&this, cx, |this, _, cx| this.end_run(id, end, cx));
        });
        self.runs.push(Run {
            id,
            request,
            is_running: true,
            _task: task,
        });
        cx.notify();
        true
    }

    fn next_id(&mut self) -> usize {
        self.next_id += 1;
        self.next_id
    }

    fn take(
        &mut self,
        run: usize,
        messages: Vec<EngineMessage>,
        cx: &mut Context<Self>,
    ) -> Vec<Question> {
        let mut questions = Vec::new();
        let mut changed = None;
        for message in messages {
            match message {
                EngineMessage::Question(question) => questions.push(question),
                EngineMessage::Event(RequestEvent::Started(started)) => {
                    self.add_entry(run, started, cx);
                }
                EngineMessage::Event(event) => {
                    let running = self
                        .entries
                        .iter_mut()
                        .rfind(|entry| entry.run == run && entry.state == EntryState::Running);
                    let Some(entry) = running else {
                        continue;
                    };
                    changed = Some(entry.id);
                    if entry.take(event) {
                        // The next request of the run can start in the same batch.
                        cx.emit(StoreEvent::EntryChanged(entry.id));
                        cx.emit(StoreEvent::StatesChanged);
                    }
                }
            }
        }
        if let Some(id) = changed {
            cx.emit(StoreEvent::EntryChanged(id));
        }
        cx.notify();
        questions
    }

    fn add_entry(&mut self, run: usize, started: StartedRequest, cx: &mut Context<Self>) {
        let id = self.next_id();
        self.entries.push(RequestEntry {
            id,
            run,
            file: started.file,
            name: started.name.into(),
            index: started.index,
            iteration: started.iteration,
            method: started.method.into(),
            address: started.address.into(),
            state: EntryState::Running,
            started: Instant::now(),
            elapsed: None,
            status: None,
            mime_type: None,
            received: started.received,
            preview: Vec::new(),
            messages: VecDeque::new(),
            messages_left_out: 0,
            handle: None,
            device_code: None,
            result: None,
        });
        self.drop_old_entries(cx);
        cx.emit(StoreEvent::EntryAdded(id));
        cx.emit(StoreEvent::StatesChanged);
    }

    fn drop_old_entries(&mut self, cx: &mut Context<Self>) {
        let mut surplus = self.entries.len().saturating_sub(KEPT_ENTRIES);
        if surplus == 0 {
            return;
        }
        self.entries.retain(|entry| {
            let is_dropped = surplus > 0 && entry.state != EntryState::Running;
            surplus -= usize::from(is_dropped);
            !is_dropped
        });
        self.forget_old_runs();
        cx.emit(StoreEvent::EntriesRemoved);
    }

    fn forget_old_runs(&mut self) {
        let entries = &self.entries;
        self.runs
            .retain(|run| run.is_running || entries.iter().any(|entry| entry.run == run.id));
    }

    fn end_run(
        &mut self,
        id: usize,
        end: Result<Result<RunReport, HttpError>, JoinError>,
        cx: &mut Context<Self>,
    ) {
        let error = match end {
            Ok(Ok(_)) => None,
            Ok(Err(error)) => Some(RequestFailure::new(&error)),
            Err(error) => {
                log::error!("a request stopped unexpectedly: {error}");
                Some(RequestFailure {
                    message: "The request stopped unexpectedly.".to_string(),
                    place: None,
                })
            }
        };
        let Some(run) = self.runs.iter_mut().find(|run| run.id == id) else {
            return;
        };
        run.is_running = false;
        let file = run.request.path.clone();
        if let Some(error) = error {
            let has_open_entry = self
                .entries
                .iter()
                .any(|entry| entry.run == id && entry.state == EntryState::Running);
            if !has_open_entry {
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                self.add_entry(
                    id,
                    StartedRequest {
                        name: name.into_owned(),
                        file,
                        index: 0,
                        iteration: 0,
                        method: String::new(),
                        address: String::new(),
                        received: Arc::default(),
                    },
                    cx,
                );
            }
            let running = self
                .entries
                .iter_mut()
                .rfind(|entry| entry.run == id && entry.state == EntryState::Running);
            if let Some(entry) = running {
                entry.take(RequestEvent::Finished(Box::new(FinishedRequest {
                    response: Err(error),
                    scripts: Default::default(),
                    notes: Vec::new(),
                    history_file: None,
                    output_file: None,
                    has_failed: true,
                })));
                let id = entry.id;
                cx.emit(StoreEvent::EntryChanged(id));
            }
        }
        cx.emit(StoreEvent::StatesChanged);
        cx.notify();
    }

    /// Ends the connection of a request, and with it the rest of its run.
    pub fn cancel(&mut self, run: usize, cx: &mut Context<Self>) {
        let Some(index) = self
            .runs
            .iter()
            .position(|other| other.id == run && other.is_running)
        else {
            return;
        };
        if let Some(run) = self.runs.get_mut(index) {
            run.is_running = false;
            run._task = Task::ready(());
        }
        for entry in &mut self.entries {
            if entry.run == run && entry.state == EntryState::Running {
                entry.state = EntryState::Cancelled;
                entry.elapsed = Some(entry.started.elapsed());
                entry.handle = None;
                entry.device_code = None;
                cx.emit(StoreEvent::EntryChanged(entry.id));
            }
        }
        cx.emit(StoreEvent::StatesChanged);
        cx.notify();
    }

    pub fn cancel_all(&mut self, cx: &mut Context<Self>) {
        let running: Vec<usize> = self
            .runs
            .iter()
            .filter(|run| run.is_running)
            .map(|run| run.id)
            .collect();
        for run in running {
            self.cancel(run, cx);
        }
    }

    /// Forgets the requests that ended.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.entries
            .retain(|entry| entry.state == EntryState::Running);
        self.forget_old_runs();
        cx.emit(StoreEvent::EntriesRemoved);
        cx.emit(StoreEvent::StatesChanged);
        cx.notify();
    }

    /// What sends an entry again. The text of an open editor counts, as it does for the button in
    /// the gutter.
    pub fn again(&self, id: EntryId, cx: &App) -> Option<SendRequest> {
        let entry = self.entry(id)?;
        let mut request = self
            .runs
            .iter()
            .find(|run| run.id == entry.run)?
            .request
            .clone();
        let mut index = entry.index;
        if let Some(document) = self.document_at(&request.path, cx) {
            let document = document.read(cx);
            if let Some(text) = document.current_text(cx) {
                let parsed = parse(&text);
                let known = parsed
                    .requests
                    .iter()
                    .position(|request| request.unique_name == entry.name);
                index = known.unwrap_or(index);
                request.text = Some(text);
            }
        }
        // A request of another file came from a `run` line with its values.
        if entry.file == request.path && !matches!(request.selection, Selection::Run(_)) {
            request.selection = Selection::Request(index);
        }
        Some(request)
    }
}

impl RequestEntry {
    /// Returns whether the request has ended.
    fn take(&mut self, event: RequestEvent) -> bool {
        match event {
            RequestEvent::Started(_) => {}
            RequestEvent::Head { status, headers } => {
                self.status = Some(status);
                self.device_code = None;
                self.mime_type = headers
                    .get(http::header::CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.split(';').next())
                    .map(|value| value.trim().to_ascii_lowercase());
            }
            RequestEvent::Preview(bytes) => self.preview.extend_from_slice(&bytes),
            RequestEvent::Opened(handle) => {
                self.device_code = None;
                self.handle = Some(handle);
            }
            RequestEvent::Message(message) => {
                if self.messages.len() >= KEPT_MESSAGES {
                    self.messages.pop_front();
                    self.messages_left_out += 1;
                }
                self.messages.push_back(message);
            }
            RequestEvent::DeviceCode(code) => self.device_code = Some(code),
            RequestEvent::Finished(result) => {
                self.state = EntryState::Finished;
                self.elapsed = Some(self.started.elapsed());
                self.handle = None;
                self.device_code = None;
                self.preview = Vec::new();
                if let Ok(response) = &result.response {
                    self.status = Some(response.status);
                    self.mime_type = response.mime_type();
                    self.received = Arc::new(AtomicU64::new(response.body.len()));
                    if let Some(exchange) = response.exchanges.last() {
                        self.elapsed = Some(
                            response
                                .exchanges
                                .iter()
                                .map(|exchange| exchange.timing.total)
                                .sum(),
                        );
                        self.address = exchange.url.clone().into();
                    }
                }
                self.result = Some(*result);
                return true;
            }
        }
        false
    }
}

async fn answer(store: &WeakEntity<HttpStore>, question: Question, cx: &mut AsyncWindowContext) {
    // The request was cancelled in the meantime when an answer can't be sent.
    match question {
        Question::AllowWrite(path, answer) => {
            let is_allowed = prompts::allow_write(&path, cx).await;
            answer.send(is_allowed).ok();
        }
        Question::OpenBrowser(url, answer) => {
            answer.send(prompts::open_browser(&url, cx)).ok();
        }
        Question::Passphrase(certificate, answer) => {
            let workspace = store.read_with(cx, |store, _| store.workspace.clone());
            let prompt = workspace.ok().and_then(|workspace| {
                update_in(&workspace, cx, |workspace, window, cx| {
                    PassphrasePrompt::open(workspace, &certificate, window, cx)
                })
            });
            let passphrase = match prompt {
                Some(prompt) => prompt.await.ok(),
                None => None,
            };
            answer.send(passphrase).ok();
        }
    }
}
