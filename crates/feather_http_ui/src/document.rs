//! A request file in an editor: its requests with their marks, and what is wrong with it.

use crate::{
    completion::HttpCompletions,
    curl, generate, openapi_marks, run,
    semantics::HttpSemantics,
    store::{HttpStore, SendRequest, StoreEvent},
};
use editor::{Addon, Editor, HighlightKey, RunMark, RunMarkState};
use feather_http::{
    DescribedVariable, GrpcService, HttpFile, KnownVariable, RequestKind, RunRequest, RunTarget,
    Selection, Severity, Step, environment_names, parse,
};
use futures::{FutureExt as _, future::Shared};
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, HighlightStyle, KeyContext, SharedString,
    Subscription, Task, WeakEntity,
};
use gpui_tokio::Tokio;
use language::{
    Anchor, Bias, Buffer, BufferEvent, BufferSnapshot, Diagnostic, DiagnosticEntry, DiagnosticSet,
    DiagnosticSeverity, DiagnosticSourceKind, LanguageServerId, ToOffset as _,
};
use multi_buffer::MultiBuffer;
use std::{
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};
use ui::ActiveTheme as _;

/// Late enough that typing stays smooth.
const REFRESH_DELAY: Duration = Duration::from_millis(150);
/// The problems of a file belong to a server in the editor. This one is nobody else's.
const DIAGNOSTICS_SOURCE: LanguageServerId = LanguageServerId(usize::MAX - 12);
const SOURCE_NAME: &str = "HTTP Client";
/// More would only make the list of the editor slow.
const MOST_PROBLEMS: usize = 500;

type ServicesTask = Shared<Task<Arc<Vec<GrpcService>>>>;

struct DocumentStep {
    step: Step,
    name: SharedString,
    label: SharedString,
    position: Anchor,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Problem {
    range: Range<usize>,
    severity: Severity,
    message: String,
    /// A variable without a value, which is red in the text.
    is_unresolved: bool,
}

pub struct HttpDocument {
    store: WeakEntity<HttpStore>,
    buffer: WeakEntity<Buffer>,
    buffer_id: EntityId,
    path: PathBuf,
    editors: Vec<WeakEntity<Editor>>,
    steps: Vec<DocumentStep>,
    variables: Arc<Vec<KnownVariable>>,
    environments: Vec<String>,
    /// Why the variables are not known.
    environment_error: Option<SharedString>,
    curl: Option<Range<Anchor>>,
    has_grpc: bool,
    proto_services: Option<ServicesTask>,
    /// What a server said about itself, after the user asked it.
    server_services: Arc<Vec<GrpcService>>,
    problems: Vec<Problem>,
    refresh: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// Marks the editors of request files, for the keys, the bar above the text and the gutter.
pub struct HttpAddon {
    document: WeakEntity<HttpDocument>,
    multi_buffer: WeakEntity<MultiBuffer>,
}

impl Addon for HttpAddon {
    fn extend_key_context(&self, context: &mut KeyContext, _: &App) {
        context.add("HttpRequestFile");
    }

    fn run_marks(&self, cx: &App) -> Vec<RunMark> {
        let (Some(document), Some(multi_buffer)) =
            (self.document.upgrade(), self.multi_buffer.upgrade())
        else {
            return Vec::new();
        };
        let document = document.read(cx);
        let snapshot = multi_buffer.read(cx).snapshot(cx);
        document
            .steps
            .iter()
            .filter_map(|step| {
                let state = match step.step {
                    Step::Request(_) => document
                        .store
                        .upgrade()?
                        .read(cx)
                        .state_of(&document.path, &step.name),
                    Step::Run(_) => RunMarkState::Ready,
                };
                let document = self.document.clone();
                let position = step.position;
                Some(RunMark {
                    position: snapshot.anchor_in_excerpt(position)?,
                    state,
                    label: step.label.clone(),
                    on_click: Rc::new(move |window, cx| {
                        let document = document.clone();
                        window.defer(cx, move |window, cx| {
                            if let Some(document) = document.upgrade() {
                                run::run_at(&document, position, window, cx);
                            }
                        });
                    }),
                })
            })
            .collect()
    }

    fn to_any(&self) -> &dyn std::any::Any {
        self
    }
}

pub fn init(cx: &mut App) {
    cx.observe_new(|editor: &mut Editor, _, cx| {
        attach(editor, cx);
        offer_requests(editor, cx);
        openapi_marks::attach(editor, cx);
    })
    .detach();
}

/// Alt+Enter in any file of the project can make a request out of an address.
fn offer_requests(editor: &mut Editor, cx: &mut Context<Editor>) {
    if !editor.mode().is_full() {
        return;
    }
    let workspace = editor
        .project()
        .and_then(|project| HttpStore::existing(project, cx))
        .filter(|store| store.read(cx).is_supported(cx))
        .map(|store| store.read(cx).workspace().clone());
    if let Some(workspace) = workspace {
        generate::offer_in(editor, workspace);
    }
}

/// Makes an editor of a `.http` or `.rest` file one of a document.
pub fn attach(editor: &mut Editor, cx: &mut Context<Editor>) {
    if !editor.mode().is_full() || editor.addon::<HttpAddon>().is_some() {
        return;
    }
    let Some(store) = editor
        .project()
        .cloned()
        .and_then(|project| HttpStore::existing(&project, cx))
        .filter(|store| store.read(cx).is_supported(cx))
    else {
        return;
    };
    let multi_buffer = editor.buffer().clone();
    let Some(buffer) = multi_buffer.read(cx).as_singleton() else {
        return;
    };
    let Some(path) = request_file_path(buffer.read(cx), cx) else {
        return;
    };
    let document = HttpDocument::of_buffer(&store, &buffer, path, cx);
    let weak_editor = cx.weak_entity();
    document.update(cx, |document, cx| {
        document.editors.push(weak_editor);
        // Also an editor that comes later gets what was found in the text.
        document.refresh(Duration::ZERO, cx);
    });
    let document = document.downgrade();
    editor.register_addon(HttpAddon {
        document: document.clone(),
        multi_buffer: multi_buffer.downgrade(),
    });
    let other = editor.completion_provider();
    editor.set_completion_provider(Some(Rc::new(HttpCompletions {
        document: document.clone(),
        other,
    })));
    let other = editor.semantics_provider();
    editor.set_semantics_provider(Some(Rc::new(HttpSemantics {
        document: document.clone(),
        other,
    })));
    cx.on_release(move |_, cx| {
        // The document is gone already when this fails.
        document
            .update(cx, |document, cx| document.editor_closed(cx))
            .ok();
    })
    .detach();
}

/// The document of an editor, when its file is one with requests.
pub fn document_of(editor: &Editor) -> Option<Entity<HttpDocument>> {
    editor.addon::<HttpAddon>()?.document.upgrade()
}

fn request_file_path(buffer: &Buffer, cx: &App) -> Option<PathBuf> {
    let path = buffer.file()?.as_local()?.abs_path(cx);
    path.extension()
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("http") || extension.eq_ignore_ascii_case("rest")
        })
        .then_some(path)
}

/// What a look at the file gives.
struct Refreshed {
    snapshot: BufferSnapshot,
    parsed: HttpFile,
    curl: Option<Range<usize>>,
    variables: Vec<KnownVariable>,
    environments: Vec<String>,
    environment_error: Option<String>,
    problems: Vec<Problem>,
}

impl HttpDocument {
    fn of_buffer(
        store: &Entity<HttpStore>,
        buffer: &Entity<Buffer>,
        path: PathBuf,
        cx: &mut App,
    ) -> Entity<Self> {
        let buffer_id = buffer.entity_id();
        if let Some(document) = store.read(cx).document(buffer_id) {
            return document.clone();
        }
        let document = cx.new(|cx| Self {
            store: store.downgrade(),
            buffer: buffer.downgrade(),
            buffer_id,
            path,
            editors: Vec::new(),
            steps: Vec::new(),
            variables: Arc::default(),
            environments: Vec::new(),
            environment_error: None,
            curl: None,
            has_grpc: false,
            proto_services: None,
            server_services: Arc::default(),
            problems: Vec::new(),
            refresh: Task::ready(()),
            _subscriptions: vec![
                cx.subscribe(buffer, Self::on_buffer_event),
                cx.subscribe(store, |this: &mut Self, _, event, cx| match event {
                    StoreEvent::EnvironmentsChanged => {
                        this.proto_services = None;
                        this.refresh(Duration::ZERO, cx);
                    }
                    StoreEvent::StatesChanged => this.redraw_editors(cx),
                    _ => {}
                }),
            ],
        });
        store.update(cx, |store, _| {
            store.insert_document(buffer_id, document.clone())
        });
        document.update(cx, |document, cx| document.refresh(Duration::ZERO, cx));
        document
    }

    fn on_buffer_event(
        &mut self,
        buffer: Entity<Buffer>,
        event: &BufferEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            BufferEvent::Edited { .. } | BufferEvent::Reloaded => self.refresh(REFRESH_DELAY, cx),
            BufferEvent::FileHandleChanged => {
                if let Some(path) = request_file_path(buffer.read(cx), cx)
                    && path != self.path
                {
                    self.path = path;
                    self.refresh(Duration::ZERO, cx);
                }
            }
            _ => {}
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn store(&self) -> Option<Entity<HttpStore>> {
        self.store.upgrade()
    }

    pub fn buffer(&self) -> Option<Entity<Buffer>> {
        self.buffer.upgrade()
    }

    pub fn current_text(&self, cx: &App) -> Option<String> {
        Some(self.buffer.upgrade()?.read(cx).text())
    }

    pub fn environments(&self) -> &[String] {
        &self.environments
    }

    pub fn environment_error(&self) -> Option<&SharedString> {
        self.environment_error.as_ref()
    }

    pub fn variables(&self) -> Arc<Vec<KnownVariable>> {
        self.variables.clone()
    }

    pub fn has_requests(&self) -> bool {
        !self.steps.is_empty()
    }

    pub fn has_grpc(&self) -> bool {
        self.has_grpc
    }

    /// A cURL command that can become a request.
    pub fn curl(&self) -> Option<Range<Anchor>> {
        self.curl.clone()
    }

    fn redraw_editors(&self, cx: &mut Context<Self>) {
        for editor in &self.editors {
            // An editor that is gone needs nothing.
            editor.update(cx, |_, cx| cx.notify()).ok();
        }
        cx.notify();
    }

    fn editor_closed(&mut self, cx: &mut Context<Self>) {
        self.editors.retain(|editor| editor.upgrade().is_some());
        if self.editors.is_empty() {
            let buffer_id = self.buffer_id;
            // The project window is gone when this fails.
            self.store
                .update(cx, |store, _| store.close_document(buffer_id))
                .ok();
        }
    }

    /// What to send for a part of the current text.
    pub fn send_request(&self, selection: Selection, cx: &App) -> Option<SendRequest> {
        Some(SendRequest {
            path: self.path.clone(),
            text: Some(self.current_text(cx)?),
            selection,
        })
    }

    /// What the engine needs to look at the current text.
    pub fn run_request(&self, selection: Selection, cx: &mut App) -> Option<RunRequest> {
        let request = self.send_request(selection, cx)?;
        let store = self.store.upgrade()?;
        Some(store.update(cx, |store, cx| store.run_request(&request, cx)))
    }

    pub fn refresh(&mut self, delay: Duration, cx: &mut Context<Self>) {
        self.refresh = cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let look = this.update(cx, |this, cx| this.look(cx));
            // The file was closed when one of these fails.
            let Some(look) = look.ok().flatten() else {
                return;
            };
            let refreshed = look.await;
            this.update(cx, |this, cx| this.take(refreshed, cx)).ok();
        });
    }

    /// Reads the text, the environment files and the scripts away from the window.
    fn look(&self, cx: &mut Context<Self>) -> Option<Task<Refreshed>> {
        let buffer = self.buffer.upgrade()?;
        let store = self.store.upgrade()?;
        let snapshot = buffer.read(cx).snapshot();
        let run = self.run_request(Selection::All, cx)?;
        let (session, root) = store.update(cx, |store, cx| {
            (store.session(&run.file, cx), store.root_of(&run.file, cx))
        });
        Some(cx.background_spawn(async move {
            let text = run.text.clone().unwrap_or_default();
            let parsed = parse(&text);
            let curl = curl::find_command(&text, &parsed);
            let mut problems = problems_of(&parsed, curl.as_ref());
            let mut variables = Vec::new();
            let mut environments = Vec::new();
            let mut environment_error = None;
            // Without trust no other file is read.
            if run.is_trusted {
                match environment_names(&run.file, &root) {
                    Ok(names) => environments = names,
                    Err(error) => environment_error = Some(error.to_string()),
                }
                match session.inspect(&run) {
                    Ok(inspection) => {
                        variables = inspection.variables;
                        problems.extend(inspection.problems.into_iter().map(|problem| Problem {
                            range: problem.place.range,
                            severity: Severity::Warning,
                            message: problem.message,
                            is_unresolved: true,
                        }));
                    }
                    Err(error) => environment_error = Some(error.to_string()),
                }
            }
            problems.truncate(MOST_PROBLEMS);
            Refreshed {
                snapshot,
                parsed,
                curl,
                variables,
                environments,
                environment_error,
                problems,
            }
        }))
    }

    fn take(&mut self, refreshed: Refreshed, cx: &mut Context<Self>) {
        let Refreshed {
            snapshot,
            parsed,
            curl,
            variables,
            environments,
            environment_error,
            problems,
        } = refreshed;
        self.steps = parsed
            .steps
            .iter()
            .filter_map(|step| {
                let (name, label, start) = match step {
                    Step::Request(index) => {
                        let request = parsed.requests.get(*index)?;
                        let label = format!("Send “{}”", request.unique_name);
                        (
                            request.unique_name.clone(),
                            label,
                            request.request_line.start,
                        )
                    }
                    Step::Run(index) => {
                        let run = parsed.runs.get(*index)?;
                        let target = match &run.target {
                            RunTarget::Request(name) => name.value.as_str(),
                            RunTarget::File(path) => path.as_str(),
                        };
                        let label = format!("Run “{target}”");
                        (target.to_string(), label, run.range.start)
                    }
                };
                Some(DocumentStep {
                    step: *step,
                    name: name.into(),
                    label: label.into(),
                    position: snapshot.anchor_after(snapshot.clip_offset(start, Bias::Left)),
                })
            })
            .collect();
        self.has_grpc = parsed
            .requests
            .iter()
            .any(|request| request.kind == RequestKind::Grpc);
        self.curl = curl.map(|range| {
            snapshot.anchor_after(snapshot.clip_offset(range.start, Bias::Left))
                ..snapshot.anchor_before(snapshot.clip_offset(range.end, Bias::Right))
        });
        self.variables = Arc::new(variables);
        self.environments = environments;
        self.environment_error = environment_error.map(SharedString::from);
        if problems != self.problems || !problems.is_empty() {
            self.show_problems(&problems, &snapshot, cx);
        }
        self.mark_unresolved(&problems, &snapshot, cx);
        self.problems = problems;
        self.redraw_editors(cx);
    }

    fn mark_unresolved(
        &self,
        problems: &[Problem],
        snapshot: &BufferSnapshot,
        cx: &mut Context<Self>,
    ) {
        let style = HighlightStyle {
            color: Some(cx.theme().status().error),
            ..HighlightStyle::default()
        };
        let unresolved: Vec<_> = problems
            .iter()
            .filter(|problem| problem.is_unresolved)
            .map(|problem| {
                snapshot.anchor_after(snapshot.clip_offset(problem.range.start, Bias::Left))
                    ..snapshot.anchor_before(snapshot.clip_offset(problem.range.end, Bias::Right))
            })
            .collect();
        for editor in &self.editors {
            // An editor that is gone needs nothing.
            editor
                .update(cx, |editor, cx| {
                    let buffer = editor.buffer().read(cx).snapshot(cx);
                    let ranges = unresolved
                        .iter()
                        .filter_map(|range| {
                            buffer.buffer_anchor_range_to_anchor_range(range.clone())
                        })
                        .collect();
                    editor.highlight_text(
                        HighlightKey::FeatherUnresolvedVariable,
                        ranges,
                        style,
                        cx,
                    );
                })
                .ok();
        }
    }

    fn show_problems(
        &self,
        problems: &[Problem],
        snapshot: &BufferSnapshot,
        cx: &mut Context<Self>,
    ) {
        let entries = problems.iter().enumerate().map(|(index, problem)| {
            let position = |offset: usize, bias| {
                snapshot.offset_to_point_utf16(snapshot.clip_offset(offset, bias))
            };
            DiagnosticEntry::new(
                position(problem.range.start, Bias::Left)..position(problem.range.end, Bias::Right),
                Diagnostic {
                    source: Some(SOURCE_NAME.to_string()),
                    source_kind: DiagnosticSourceKind::Other,
                    severity: match problem.severity {
                        Severity::Error => DiagnosticSeverity::ERROR,
                        Severity::Warning => DiagnosticSeverity::WARNING,
                    },
                    message: problem.message.clone().into(),
                    group_id: index,
                    is_primary: true,
                    ..Diagnostic::default()
                },
            )
        });
        let set = DiagnosticSet::new(entries, snapshot);
        self.buffer
            .update(cx, |buffer, cx| {
                buffer.update_diagnostics(DIAGNOSTICS_SOURCE, set, cx)
            })
            // The file was closed when this fails.
            .ok();
    }

    /// The request or the `run` line at a place, or the last one above it.
    pub fn selection_at(text: &str, offset: usize) -> Option<Selection> {
        let parsed = parse(text);
        let start_of = |step: &Step| match step {
            Step::Request(index) => parsed
                .requests
                .get(*index)
                .map_or(0, |request| request.range.start),
            Step::Run(index) => {
                let start = parsed.runs.get(*index).map_or(0, |run| run.range.start);
                let before = text.get(..start).unwrap_or_default();
                before.rfind('\n').map_or(0, |index| index + 1)
            }
        };
        let step = parsed
            .steps
            .iter()
            .rfind(|step| start_of(step) <= offset)
            .or(parsed.steps.first())?;
        Some(match step {
            Step::Request(index) => Selection::Request(*index),
            Step::Run(index) => Selection::Run(*index),
        })
    }

    /// The value of a variable at a place, for the hover.
    pub fn describe(
        &self,
        position: Anchor,
        expression: String,
        cx: &mut App,
    ) -> Option<Task<Result<DescribedVariable, String>>> {
        let buffer = self.buffer.upgrade()?;
        let offset = position.to_offset(buffer.read(cx));
        let run = self.run_request(Selection::All, cx)?;
        let store = self.store.upgrade()?;
        let session = store.update(cx, |store, cx| store.session(&run.file, cx));
        Some(cx.background_spawn(async move {
            session
                .describe_variable(&run, offset, &expression)
                .map_err(|error| error.to_string())
        }))
    }

    /// The services of the `.proto` files. They are read once, and again after such a file
    /// changed.
    pub fn proto_services(&mut self, cx: &mut Context<Self>) -> Option<ServicesTask> {
        if let Some(services) = &self.proto_services {
            return Some(services.clone());
        }
        let run = self.run_request(Selection::All, cx)?;
        let store = self.store.upgrade()?;
        let session = store.update(cx, |store, cx| store.session(&run.file, cx));
        let loading = Tokio::spawn(cx, async move { session.proto_services(run).await });
        let services = cx
            .background_spawn(async move {
                match loading.await {
                    Ok(Ok(services)) => Arc::new(services),
                    Ok(Err(error)) => {
                        log::debug!("no gRPC services for the completion: {error}");
                        Arc::default()
                    }
                    Err(error) => {
                        log::warn!("looking for gRPC services stopped: {error}");
                        Arc::default()
                    }
                }
            })
            .shared();
        self.proto_services = Some(services.clone());
        Some(services)
    }

    pub fn server_services(&self) -> Arc<Vec<GrpcService>> {
        self.server_services.clone()
    }

    pub fn set_server_services(&mut self, services: Vec<GrpcService>, cx: &mut Context<Self>) {
        self.server_services = Arc::new(services);
        cx.notify();
    }
}

fn problems_of(parsed: &HttpFile, curl: Option<&Range<usize>>) -> Vec<Problem> {
    let mut problems: Vec<Problem> = parsed
        .diagnostics
        .iter()
        // A cURL command makes no sense as a request, which is one problem and not many.
        .filter(|diagnostic| {
            curl.is_none_or(|curl| {
                diagnostic.range.end <= curl.start || curl.end <= diagnostic.range.start
            })
        })
        .map(|diagnostic| Problem {
            range: diagnostic.range.clone(),
            severity: diagnostic.severity,
            is_unresolved: false,
            message: diagnostic.message.clone(),
        })
        .collect();
    if let Some(curl) = curl {
        problems.push(Problem {
            range: curl.clone(),
            severity: Severity::Error,
            is_unresolved: false,
            message: "This is a cURL command. “Convert cURL” above the text makes a request of it."
                .to_string(),
        });
    }
    problems
}
