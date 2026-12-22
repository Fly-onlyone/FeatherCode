mod inspect;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use http::{HeaderMap, StatusCode};
use parking_lot::Mutex;
use serde_json::Value;

use crate::client::{ClientEvent, ClientSettings, Response, SendContext, send};
use crate::cookies::CookieJar;
use crate::curl;
use crate::encoding::Scheme;
use crate::environment::{Environment, load_environment};
use crate::error::HttpError;
use crate::graphql;
use crate::grpc;
use crate::history::{self, COOKIES_FILE, Mask, history_folder};
use crate::oauth::{DeviceCode, TokenContext, TokenKind, TokenRequest, TokenStore};
use crate::parser::{
    BodyPart, HttpFile, HttpRequest, RequestKind, RunTarget, Script, ScriptContent, Step, parse,
};
use crate::paths;
use crate::proto::{GrpcService, ProtoFiles};
use crate::request::{BuiltRequest, OutputPlan, Protocol, SentTexts, build_request};
use crate::script::{
    ScriptEngine, ScriptOutcome, ScriptPhase, ScriptReport, ScriptRequest, ScriptRun, ScriptSource,
    ScriptText,
};
use crate::source::{Place, SourceText};
use crate::stream::{StreamHandle, StreamMessage};
use crate::tls::{TlsChoice, load_client_certificate};
use crate::variables::{FileVariables, Globals, Rendered, ResolveContext, Resolver, Scopes};
use crate::websocket;

pub use inspect::{DescribedVariable, Inspection, KnownVariable, VariableSource};

/// Files that run each other can multiply, and nobody means to send this many requests.
const MAXIMUM_REQUESTS: usize = 10_000;

/// What the session asks the user, and what it reports while it works. A method that is not
/// implemented refuses.
#[async_trait]
pub trait Interaction: Send + Sync {
    /// Whether a response may be written to a place outside the project.
    async fn allow_write(&self, _path: &Path) -> bool {
        false
    }

    async fn open_browser(&self, _url: &str) -> Result<(), String> {
        Err("no browser is available".to_string())
    }

    async fn show_device_code(&self, _code: &DeviceCode) {}

    /// The passphrase of a client certificate. It is kept until the session ends.
    async fn certificate_passphrase(&self, _certificate: &Path) -> Option<String> {
        None
    }

    fn event(&self, _event: RunEvent<'_>) {}
}

/// Refuses every question and ignores every event.
pub struct NoInteraction;

impl Interaction for NoInteraction {}

pub enum RunEvent<'a> {
    Started {
        file: &'a Path,
        name: &'a str,
        index: usize,
        iteration: usize,
    },
    /// The head of the final response. Its body follows in chunks.
    Head {
        status: StatusCode,
        headers: HeaderMap,
    },
    /// Decoded data in the order it arrives, for the view of an endless response.
    Chunk(Bytes),
    /// An event stream, a WebSocket, a gRPC call or a GraphQL subscription began. A clone of the
    /// handle sends messages and ends the stream. A stream that can take messages stays open for
    /// them as long as there is a clone, so do not keep one that nobody will use.
    Opened(StreamHandle),
    /// One message of a stream, as soon as it is complete.
    Message(StreamMessage),
    Finished(&'a RequestResult),
}

/// What to send.
#[derive(Clone, Debug)]
pub struct RunRequest {
    pub file: PathBuf,
    /// The text in the editor when it is not saved yet.
    pub text: Option<String>,
    pub selection: Selection,
    pub environment: Option<String>,
    /// Whether the user trusts the project. Without it nothing is read or sent.
    pub is_trusted: bool,
    /// Whether the requests after a failed one are left out. A connection error, a failed test
    /// and a broken script count, a status such as 404 does not.
    pub stops_on_failure: bool,
}

impl RunRequest {
    pub fn new(file: impl Into<PathBuf>, selection: Selection, is_trusted: bool) -> Self {
        Self {
            file: file.into(),
            text: None,
            selection,
            environment: None,
            is_trusted,
            stops_on_failure: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    /// Every request and `run` line of the file, in their order.
    All,
    /// An index into [`HttpFile::requests`].
    Request(usize),
    /// An index into [`HttpFile::runs`].
    Run(usize),
    /// The request or `run` line at an offset.
    At(usize),
}

#[derive(Debug, Default)]
pub struct RunReport {
    /// One entry for each request, and for each element of a collection.
    pub results: Vec<RequestResult>,
    /// Whether requests were left out after a failure.
    pub is_stopped: bool,
}

#[derive(Debug)]
pub struct RequestResult {
    pub file: PathBuf,
    /// The index into [`HttpFile::requests`] of that file.
    pub index: usize,
    pub name: String,
    pub iteration: usize,
    pub response: Result<Arc<Response>, HttpError>,
    pub scripts: ScriptReport,
    /// Sentences for the user about things that went differently than written.
    pub notes: Vec<String>,
    /// The response in the history.
    pub history_file: Option<PathBuf>,
    /// The file of `>>`.
    pub output_file: Option<PathBuf>,
}

impl RequestResult {
    pub fn has_failed(&self) -> bool {
        self.scripts.error.is_some()
            || self.scripts.tests.iter().any(|test| test.failure.is_some())
            || match &self.response {
                Ok(response) => response.body_error.is_some(),
                Err(_) => true,
            }
    }
}

struct LoadedFile {
    path: PathBuf,
    text: String,
    parsed: HttpFile,
}

impl LoadedFile {
    fn read(path: &Path) -> Result<Self, HttpError> {
        let content = std::fs::read(path).map_err(|error| {
            HttpError::file(path, format!("The request file can't be read ({error})"))
        })?;
        let text = match encoding_rs::Encoding::for_bom(&content) {
            Some((encoding, _)) => encoding.decode(&content).0.into_owned(),
            None => String::from_utf8_lossy(&content).into_owned(),
        };
        Ok(Self {
            path: path.to_path_buf(),
            parsed: parse(&text),
            text,
        })
    }

    fn directory(&self) -> &Path {
        self.path.parent().unwrap_or(&self.path)
    }
}

/// The values behind one `run`, and the file it is written in.
#[derive(Clone)]
struct OverrideFrame {
    file: Arc<LoadedFile>,
    position: usize,
    values: Vec<(String, SourceText)>,
}

struct PlannedRequest {
    file: Arc<LoadedFile>,
    index: usize,
    frames: Vec<OverrideFrame>,
}

/// Works out the list of requests before the first one is sent, so that a missing file or a
/// circle stops the run at its start.
#[derive(Default)]
struct Planner {
    files: HashMap<PathBuf, Arc<LoadedFile>>,
    planned: Vec<PlannedRequest>,
}

impl Planner {
    fn load(&mut self, path: &Path) -> Result<Arc<LoadedFile>, HttpError> {
        let key = identity(path);
        if let Some(file) = self.files.get(&key) {
            return Ok(file.clone());
        }
        let file = Arc::new(LoadedFile::read(path)?);
        self.files.insert(key, file.clone());
        Ok(file)
    }

    fn add_step(
        &mut self,
        file: &Arc<LoadedFile>,
        step: Step,
        frames: &[OverrideFrame],
        active: &mut Vec<PathBuf>,
    ) -> Result<(), HttpError> {
        let index = match step {
            Step::Request(index) => return self.add_request(file, index, frames),
            Step::Run(index) => index,
        };
        let Some(run) = file.parsed.runs.get(index) else {
            return Ok(());
        };
        let mut frames = frames.to_vec();
        if !run.overrides.is_empty() {
            frames.push(OverrideFrame {
                file: file.clone(),
                position: run.range.start,
                values: run
                    .overrides
                    .iter()
                    .map(|variable| (variable.name.value.clone(), variable.value.clone()))
                    .collect(),
            });
        }
        match &run.target {
            RunTarget::Request(name) => {
                let mut visited = Vec::new();
                match self.find_request(file, &name.value, &mut visited)? {
                    Some((file, index)) => self.add_request(&file, index, &frames),
                    None => Err(HttpError::Request(format!(
                        "There is no request \"{}\" in this file or the files it imports, so nothing was sent.",
                        name.value
                    ))),
                }
            }
            RunTarget::File(path) => {
                let path = paths::resolve(file.directory(), path.as_str());
                let key = identity(&path);
                if active.contains(&key) {
                    return Err(HttpError::Request(format!(
                        "The files run each other in a circle at {}, so nothing was sent.",
                        path.display()
                    )));
                }
                let target = self.load(&path)?;
                active.push(key);
                for step in &target.parsed.steps {
                    self.add_step(&target, *step, &frames, active)?;
                }
                active.pop();
                Ok(())
            }
        }
    }

    fn add_request(
        &mut self,
        file: &Arc<LoadedFile>,
        index: usize,
        frames: &[OverrideFrame],
    ) -> Result<(), HttpError> {
        if self.planned.len() >= MAXIMUM_REQUESTS {
            return Err(HttpError::Request(format!(
                "These files run each other more than {MAXIMUM_REQUESTS} times, so nothing was sent."
            )));
        }
        self.planned.push(PlannedRequest {
            file: file.clone(),
            index,
            frames: frames.to_vec(),
        });
        Ok(())
    }

    /// Looks in the file, then in the files it imports. Files that import each other are fine.
    fn find_request(
        &mut self,
        file: &Arc<LoadedFile>,
        name: &str,
        visited: &mut Vec<PathBuf>,
    ) -> Result<Option<(Arc<LoadedFile>, usize)>, HttpError> {
        let key = identity(&file.path);
        if visited.contains(&key) {
            return Ok(None);
        }
        visited.push(key);
        let has_name = |request: &HttpRequest| {
            request
                .name
                .as_ref()
                .is_some_and(|known| known.value == name)
        };
        let requests = &file.parsed.requests;
        let found = requests
            .iter()
            .position(|request| request.unique_name == name)
            .or_else(|| requests.iter().position(has_name));
        if let Some(index) = found {
            return Ok(Some((file.clone(), index)));
        }
        for import in &file.parsed.imports {
            let path = paths::resolve(file.directory(), import.path.as_str());
            let imported = self.load(&path)?;
            if let Some(found) = self.find_request(&imported, name, visited)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }
}

fn identity(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// A request on its way: its variables and what was found out before it is built.
struct Flow {
    file: Arc<LoadedFile>,
    index: usize,
    scopes: Scopes,
    context: ResolveContext,
}

impl Flow {
    fn request(&self) -> Result<&HttpRequest, HttpError> {
        self.file
            .parsed
            .requests
            .get(self.index)
            .ok_or_else(|| HttpError::Request("There is no such request.".to_string()))
    }
}

/// A request with every variable replaced, or the tokens that are missing for that.
enum Resolution {
    Ready {
        built: Box<BuiltRequest>,
        handlers: Vec<ScriptSource>,
        template_values: Vec<Value>,
        /// How many requests the collections ask for.
        count: usize,
    },
    NeedsTokens(Vec<(String, TokenKind)>),
}

/// Sends the requests of one project. It keeps the global variables, the cookies and the tokens
/// until it is dropped.
pub struct HttpSession {
    project_root: PathBuf,
    settings: Mutex<ClientSettings>,
    engine: Option<Arc<dyn ScriptEngine>>,
    globals: Mutex<Globals>,
    tokens: TokenStore,
    cookies: Mutex<CookieJar>,
    /// The cookie file as this session knows it.
    cookie_text: Mutex<Option<String>>,
    passphrases: Mutex<HashMap<PathBuf, String>>,
    /// Held while the files of the history are written.
    history: tokio::sync::Mutex<()>,
}

impl HttpSession {
    pub fn new(
        project_root: impl Into<PathBuf>,
        settings: ClientSettings,
        engine: Option<Arc<dyn ScriptEngine>>,
    ) -> Self {
        Self {
            project_root: project_root.into(),
            settings: Mutex::new(settings),
            engine,
            globals: Mutex::default(),
            tokens: TokenStore::default(),
            cookies: Mutex::default(),
            cookie_text: Mutex::default(),
            passphrases: Mutex::default(),
            history: tokio::sync::Mutex::default(),
        }
    }

    pub fn set_settings(&self, settings: ClientSettings) {
        *self.settings.lock() = settings;
    }

    pub fn globals(&self) -> Globals {
        self.globals.lock().clone()
    }

    pub fn set_globals(&self, globals: Globals) {
        *self.globals.lock() = globals;
    }

    /// Sends the chosen requests one after another. The error is for a run that could not start.
    /// What happens to a single request is in its result.
    pub async fn run(
        &self,
        request: RunRequest,
        interaction: &dyn Interaction,
    ) -> Result<RunReport, HttpError> {
        if !request.is_trusted {
            return Err(HttpError::NotTrusted);
        }
        let planned = plan(&request)?;
        let mut report = RunReport::default();
        let last = planned.len().saturating_sub(1);
        for (position, planned) in planned.into_iter().enumerate() {
            let is_complete = self
                .run_request(planned, &request, interaction, &mut report.results)
                .await;
            let has_failed = report.results.last().is_some_and(RequestResult::has_failed);
            if request.stops_on_failure && has_failed {
                report.is_stopped = position < last || !is_complete;
                break;
            }
        }
        Ok(report)
    }

    /// Gets the token of a sign-in without sending a request.
    pub async fn acquire_token(
        &self,
        request: RunRequest,
        id: &str,
        kind: TokenKind,
        interaction: &dyn Interaction,
    ) -> Result<String, HttpError> {
        if !request.is_trusted {
            return Err(HttpError::NotTrusted);
        }
        let scopes = Scopes {
            environment: Arc::new(load_environment(
                &request.file,
                &self.project_root,
                request.environment.as_deref(),
            )?),
            globals: self.globals(),
            ..Scopes::default()
        };
        self.fetch_token(&scopes, id, kind, true, &request.file, interaction)
            .await
    }

    /// The first chosen request as a cURL command, with the values of its variables. Tokens that
    /// were not fetched yet stay as `{{$auth.token("id")}}`, and scripts are not run.
    pub fn to_curl(&self, request: RunRequest) -> Result<String, HttpError> {
        if !request.is_trusted {
            return Err(HttpError::NotTrusted);
        }
        let planned = plan(&request)?
            .into_iter()
            .next()
            .ok_or_else(|| HttpError::Request("There is no request here.".to_string()))?;
        let mut flow = self.start_flow(planned, &request)?;
        loop {
            match self.resolve(&flow, 0)? {
                Resolution::Ready { built, .. } if built.protocol != Protocol::Http => {
                    return Err(HttpError::Request(
                        "Only HTTP requests can be written as a cURL command.".to_string(),
                    ));
                }
                Resolution::Ready { built, .. } => return curl::to_curl(&built.prepared),
                Resolution::NeedsTokens(tokens) => {
                    for (id, kind) in tokens {
                        let name = match kind {
                            TokenKind::Access => "token",
                            TokenKind::Id => "idToken",
                        };
                        let placeholder = format!("{{{{$auth.{name}(\"{id}\")}}}}");
                        flow.context.tokens.insert((id, kind), placeholder);
                    }
                }
            }
        }
    }

    /// The gRPC services in the `.proto` files of the project, for completion. Nothing is sent.
    pub async fn proto_services(&self, request: RunRequest) -> Result<Vec<GrpcService>, HttpError> {
        if !request.is_trusted {
            return Err(HttpError::NotTrusted);
        }
        let project_root = self.project_root.clone();
        tokio::task::spawn_blocking(move || {
            ProtoFiles::find(&project_root, &request.file).services()
        })
        .await
        .map_err(|error| HttpError::Request(format!("The .proto files can't be read: {error}.")))
    }

    /// The gRPC services that the server of the first chosen request describes, for completion.
    /// The address does not need a method yet.
    pub async fn server_services(
        &self,
        request: RunRequest,
        interaction: &dyn Interaction,
    ) -> Result<Vec<GrpcService>, HttpError> {
        if !request.is_trusted {
            return Err(HttpError::NotTrusted);
        }
        let planned = plan(&request)?
            .into_iter()
            .next()
            .ok_or_else(|| HttpError::Request("There is no request here.".to_string()))?;
        let mut flow = self.start_flow(planned, &request)?;
        let kind = flow.request()?.kind;
        if kind != RequestKind::Grpc {
            return Err(HttpError::Request(
                "This is not a GRPC request.".to_string(),
            ));
        }
        let (built, _, _) = self
            .build_with_tokens(&mut flow, 0, &mut 1, interaction)
            .await?;
        let environment = &flow.scopes.environment;
        let tls = self
            .tls_choice(environment, built.prepared.target.scheme, interaction)
            .await?;
        self.read_cookies(environment);
        let settings = self.settings.lock().clone();
        grpc::reflected_services(
            &built.prepared,
            &SendContext {
                settings: &settings,
                tls,
                cookies: Some(&self.cookies),
                observer: &|_| {},
            },
        )
        .await
    }

    /// Returns whether all elements of a collection were sent.
    async fn run_request(
        &self,
        planned: PlannedRequest,
        run: &RunRequest,
        interaction: &dyn Interaction,
        results: &mut Vec<RequestResult>,
    ) -> bool {
        let file = planned.file.clone();
        let index = planned.index;
        let name = file
            .parsed
            .requests
            .get(index)
            .map(|request| request.unique_name.clone())
            .unwrap_or_default();
        let new_result =
            |iteration: usize, response: Result<Arc<Response>, HttpError>| RequestResult {
                file: file.path.clone(),
                index,
                name: name.clone(),
                iteration,
                response,
                scripts: ScriptReport::default(),
                notes: Vec::new(),
                history_file: None,
                output_file: None,
            };
        let mut iteration = 0;
        let mut count = 1;
        interaction.event(RunEvent::Started {
            file: &file.path,
            name: &name,
            index,
            iteration,
        });
        let mut report = ScriptReport::default();
        let mut flow = match self.prepare_flow(planned, run, &mut report).await {
            Ok(flow) => flow,
            Err(error) => {
                let mut result = new_result(iteration, Err(error));
                result.scripts = report;
                interaction.event(RunEvent::Finished(&result));
                results.push(result);
                return true;
            }
        };
        loop {
            // The report of the script before the request belongs to its first result.
            let mut result = new_result(iteration, Err(HttpError::Request(String::new())));
            result.scripts = std::mem::take(&mut report);
            result.response = self
                .send_iteration(&mut flow, iteration, &mut count, interaction, &mut result)
                .await;
            let has_failed = result.has_failed();
            interaction.event(RunEvent::Finished(&result));
            results.push(result);
            iteration += 1;
            if iteration >= count {
                return true;
            }
            if run.stops_on_failure && has_failed {
                return false;
            }
            interaction.event(RunEvent::Started {
                file: &file.path,
                name: &name,
                index,
                iteration,
            });
        }
    }

    fn start_flow(&self, planned: PlannedRequest, run: &RunRequest) -> Result<Flow, HttpError> {
        let environment = Arc::new(load_environment(
            &planned.file.path,
            &self.project_root,
            run.environment.as_deref(),
        )?);
        let context = ResolveContext {
            project_root: self.project_root.clone(),
            history_folder: history_folder(&self.project_root),
            tokens: HashMap::new(),
        };
        let globals = self.globals();
        let scopes =
            |file: &LoadedFile, position: usize, overrides: Vec<(String, Rendered)>| Scopes {
                environment: environment.clone(),
                globals: globals.clone(),
                file: FileVariables::new(file.path.clone(), &file.parsed.variables, position),
                overrides,
                ..Scopes::default()
            };
        // Each `run` is read with the variables of its own file and of the `run` that led there.
        let mut overrides: Vec<(String, Rendered)> = Vec::new();
        for frame in &planned.frames {
            let frame_scopes = scopes(&frame.file, frame.position, overrides.clone());
            let mut resolver = Resolver::new(&frame_scopes, &context, 0);
            for (name, value) in &frame.values {
                let rendered = resolver.render(value, &frame.file.path);
                overrides.retain(|(known, _)| known != name);
                overrides.push((name.clone(), rendered));
            }
            if !resolver.tokens.is_empty() {
                return Err(HttpError::Request(
                    "A token can't be a value behind \"run\", so nothing was sent.".to_string(),
                ));
            }
            resolver.finish()?;
        }
        let position = planned
            .file
            .parsed
            .requests
            .get(planned.index)
            .map_or(0, |request| request.request_line.start);
        let scopes = scopes(&planned.file, position, overrides);
        Ok(Flow {
            file: planned.file,
            index: planned.index,
            scopes,
            context,
        })
    }

    /// Reads the variables and runs the scripts that stand before the request.
    async fn prepare_flow(
        &self,
        planned: PlannedRequest,
        run: &RunRequest,
        report: &mut ScriptReport,
    ) -> Result<Flow, HttpError> {
        let mut flow = self.start_flow(planned, run)?;
        let request = flow.request()?;
        if request.kind == RequestKind::RSocket {
            return Err(HttpError::OtherProtocol(request.kind));
        }
        if request.pre_request_scripts.is_empty() {
            return Ok(flow);
        }
        let Some(engine) = self.engine.clone() else {
            return Err(HttpError::ScriptsNotAvailable);
        };
        let mut resolver = Resolver::new(&flow.scopes, &flow.context, 0);
        let scripts = load_scripts(&request.pre_request_scripts, &flow.file, &mut resolver);
        resolver.finish()?;
        let outcome = engine
            .run(ScriptRun {
                phase: ScriptPhase::BeforeRequest,
                scripts: scripts?,
                common: load_common_scripts(&flow.file)?,
                project_root: self.project_root.clone(),
                file: flow.file.path.clone(),
                scopes: flow.scopes.clone(),
                request: script_request(request, None, 0, Vec::new()),
                response: None,
                context: flow.context.clone(),
            })
            .await?;
        self.take_globals(&outcome);
        report.add(&outcome);
        if let Some(error) = outcome.error {
            return Err(HttpError::Script(error));
        }
        flow.scopes.globals = outcome.globals;
        flow.scopes.request = outcome.request_variables;
        Ok(flow)
    }

    fn take_globals(&self, outcome: &ScriptOutcome) {
        *self.globals.lock() = outcome.globals.clone();
    }

    fn resolve(&self, flow: &Flow, iteration: usize) -> Result<Resolution, HttpError> {
        let request = flow.request()?;
        let settings = self.settings.lock().clone();
        let mut resolver = Resolver::new(&flow.scopes, &flow.context, iteration);
        let built = build_request(
            request,
            &flow.file.path,
            &mut resolver,
            &flow.scopes.globals,
            &settings,
        );
        let template_values = std::mem::take(&mut resolver.template_values);
        let handlers = if self.engine.is_some() {
            load_scripts(&request.response_handlers, &flow.file, &mut resolver)
        } else {
            Ok(Vec::new())
        };
        let tokens = std::mem::take(&mut resolver.tokens);
        // A missing variable can also be the reason why the request could not be built.
        let count = resolver.finish()?;
        if !tokens.is_empty() {
            return Ok(Resolution::NeedsTokens(tokens.into_iter().collect()));
        }
        Ok(Resolution::Ready {
            built: Box::new(built?),
            handlers: handlers?,
            template_values,
            count: count.unwrap_or(1),
        })
    }

    /// Builds a request and signs in for the tokens it needs.
    async fn build_with_tokens(
        &self,
        flow: &mut Flow,
        iteration: usize,
        count: &mut usize,
        interaction: &dyn Interaction,
    ) -> Result<(Box<BuiltRequest>, Vec<ScriptSource>, Vec<Value>), HttpError> {
        loop {
            match self.resolve(flow, iteration)? {
                Resolution::Ready {
                    built,
                    handlers,
                    template_values,
                    count: found,
                } => {
                    *count = found;
                    return Ok((built, handlers, template_values));
                }
                Resolution::NeedsTokens(tokens) => {
                    for (id, kind) in tokens {
                        let token = self
                            .fetch_token(
                                &flow.scopes,
                                &id,
                                kind,
                                false,
                                &flow.file.path,
                                interaction,
                            )
                            .await?;
                        flow.context.tokens.insert((id, kind), token);
                    }
                }
            }
        }
    }

    async fn send_iteration(
        &self,
        flow: &mut Flow,
        iteration: usize,
        count: &mut usize,
        interaction: &dyn Interaction,
        result: &mut RequestResult,
    ) -> Result<Arc<Response>, HttpError> {
        let (built, handlers, template_values) = self
            .build_with_tokens(flow, iteration, count, interaction)
            .await?;
        let request = flow.request()?;
        result.notes.extend(built.notes.iter().cloned());
        if let Some(output) = &built.output {
            self.check_output(output, interaction).await?;
        }

        let environment = &flow.scopes.environment;
        let tls = self
            .tls_choice(environment, built.prepared.target.scheme, interaction)
            .await?;
        self.read_cookies(environment);
        let settings = self.settings.lock().clone();
        let observer = |event: ClientEvent| {
            interaction.event(match event {
                ClientEvent::Head { status, headers } => RunEvent::Head { status, headers },
                ClientEvent::Chunk(chunk) => RunEvent::Chunk(chunk),
                ClientEvent::Opened(handle) => RunEvent::Opened(handle),
                ClientEvent::Message(message) => RunEvent::Message(message),
            });
        };
        let prepared = &built.prepared;
        let context = SendContext {
            settings: &settings,
            tls,
            cookies: Some(&self.cookies),
            observer: &observer,
        };
        let sent = match &built.protocol {
            Protocol::Http => send(prepared, &context).await,
            Protocol::WebSocket(steps) => websocket::run(prepared, &context, steps).await,
            Protocol::GraphQl(operation) => graphql::subscribe(prepared, &context, operation).await,
            Protocol::Grpc(steps) => {
                let file = &flow.file.path;
                grpc::call(prepared, &context, steps, &self.project_root, file).await
            }
        };
        if let Some(conversation) = sent.as_ref().ok().and_then(Response::conversation) {
            result.notes.extend(conversation.notes.iter().cloned());
        }

        if built.prepared.store_cookies
            && let Err(error) = self.write_cookies(environment).await
        {
            result
                .notes
                .push(format!("The cookies could not be saved: {error}"));
        }
        if !request.tags.no_log {
            let secrets = self.secrets(environment);
            let _guard = self.history.lock().await;
            let recorded = history::record(
                &flow.context.history_folder,
                &built.logged,
                sent.as_ref().ok(),
                secrets,
            )
            .await;
            match recorded {
                Ok(file) => result.history_file = file,
                Err(error) => result
                    .notes
                    .push(format!("The history could not be written: {error}")),
            }
        }
        let response = Arc::new(sent?);

        if let Some(output) = &built.output {
            match write_output(output, &response).await {
                Ok(path) => result.output_file = Some(path),
                Err(error) => result.notes.push(format!(
                    "The response could not be written to {}: {error}",
                    output.path.display()
                )),
            }
        }

        if !request.response_handlers.is_empty() {
            let Some(engine) = &self.engine else {
                result.scripts.is_unavailable = true;
                result.notes.push(
                    "Scripts are not available, so the script after the request did not run."
                        .to_string(),
                );
                return Ok(response);
            };
            // Another run may have changed the global variables in the meantime.
            let mut scopes = flow.scopes.clone();
            scopes.globals = self.globals();
            let outcome = engine
                .run(ScriptRun {
                    phase: ScriptPhase::AfterResponse,
                    scripts: handlers,
                    common: load_common_scripts(&flow.file)?,
                    project_root: self.project_root.clone(),
                    file: flow.file.path.clone(),
                    request: script_request(request, Some(&built.sent), iteration, template_values),
                    scopes,
                    response: Some(response.clone()),
                    context: flow.context.clone(),
                })
                .await;
            match outcome {
                Ok(outcome) => {
                    self.take_globals(&outcome);
                    result.scripts.add(&outcome);
                    flow.scopes.globals = outcome.globals;
                }
                Err(error) => result.scripts.error = Some(error.to_string()),
            }
        }
        Ok(response)
    }

    async fn check_output(
        &self,
        output: &OutputPlan,
        interaction: &dyn Interaction,
    ) -> Result<(), HttpError> {
        let folder = history_folder(&self.project_root);
        let is_ours = paths::is_inside(&output.path, &self.project_root)
            || paths::is_inside(&output.path, &folder);
        if (is_ours && !paths::is_in_git_folder(&output.path))
            || interaction.allow_write(&output.path).await
        {
            Ok(())
        } else {
            Err(HttpError::WriteNotAllowed(output.path.clone()))
        }
    }

    async fn tls_choice(
        &self,
        environment: &Environment,
        scheme: Scheme,
        interaction: &dyn Interaction,
    ) -> Result<TlsChoice, HttpError> {
        let Some(ssl) = &environment.ssl else {
            return Ok(TlsChoice::default());
        };
        let mut choice = TlsChoice {
            skip_verification: !ssl.verify_host,
            client_certificate: None,
        };
        let Some(certificate) = &ssl.client_certificate else {
            return Ok(choice);
        };
        // A plain request can still be redirected to HTTPS, but then the certificate is for the
        // new address, and a passphrase should not be asked for in advance.
        if scheme == Scheme::Http {
            return Ok(choice);
        }
        let mut passphrase = None;
        if ssl.has_passphrase {
            let known = self.passphrases.lock().get(&certificate.path).cloned();
            passphrase = match known {
                Some(known) => Some(known),
                None => Some(
                    interaction
                        .certificate_passphrase(&certificate.path)
                        .await
                        .ok_or_else(|| {
                            HttpError::file(
                                &certificate.path,
                                "The passphrase of the client certificate is missing, so nothing was sent",
                            )
                        })?,
                ),
            };
        }
        let loaded = load_client_certificate(ssl, passphrase.as_deref());
        let mut passphrases = self.passphrases.lock();
        match (&loaded, passphrase) {
            (Ok(_), Some(passphrase)) => {
                passphrases.insert(certificate.path.clone(), passphrase);
            }
            // Asked again the next time, it may have been mistyped.
            (Err(_), _) => {
                passphrases.remove(&certificate.path);
            }
            (Ok(_), None) => {}
        }
        choice.client_certificate = loaded?;
        Ok(choice)
    }

    async fn fetch_token(
        &self,
        scopes: &Scopes,
        id: &str,
        kind: TokenKind,
        is_forced: bool,
        file: &Path,
        interaction: &dyn Interaction,
    ) -> Result<String, HttpError> {
        let environment = &scopes.environment;
        let Some(configuration) = environment.sign_in(id) else {
            return Err(HttpError::SignIn {
                id: id.to_string(),
                message: "there is no configuration with this name in the environment".to_string(),
            });
        };
        let context = ResolveContext {
            project_root: self.project_root.clone(),
            history_folder: history_folder(&self.project_root),
            tokens: HashMap::new(),
        };
        let configuration = {
            let mut resolver = Resolver::new(scopes, &context, 0);
            let place = Place {
                path: file.to_path_buf(),
                range: 0..0,
            };
            let configuration = resolver.render_configuration(configuration, &place);
            resolver.finish()?;
            configuration
        };
        let settings = self.settings.lock().clone();
        self.tokens
            .token(
                TokenRequest {
                    id,
                    kind,
                    environment: environment.name.as_deref(),
                    configuration: &configuration,
                    is_forced,
                },
                &TokenContext {
                    settings: &settings,
                    // The server for the sign-in stands in the same environment as the exception.
                    // The client certificate is for the server of the request only.
                    tls: TlsChoice {
                        skip_verification: environment
                            .ssl
                            .as_ref()
                            .is_some_and(|ssl| !ssl.verify_host),
                        client_certificate: None,
                    },
                    interaction,
                },
            )
            .await
    }

    fn secrets(&self, environment: &Environment) -> Vec<String> {
        let mut secrets = environment.secrets.clone();
        secrets.extend(self.tokens.secrets());
        secrets.extend(self.passphrases.lock().values().cloned());
        secrets
    }

    fn mask(&self, environment: &Environment) -> Mask {
        Mask::new(self.secrets(environment).iter().map(String::as_str))
    }

    fn cookie_path(&self) -> PathBuf {
        history_folder(&self.project_root).join(COOKIES_FILE)
    }

    /// Takes over the cookie file when somebody changed it.
    fn read_cookies(&self, environment: &Environment) {
        let text = match std::fs::read(self.cookie_path()) {
            Ok(content) => String::from_utf8_lossy(&content).into_owned(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                log::warn!("the cookie file can't be read: {error}");
                return;
            }
        };
        let mut known = self.cookie_text.lock();
        if known.as_ref() == Some(&text) {
            return;
        }
        let mask = self.mask(environment);
        self.cookies
            .lock()
            .read(&text, |value| mask.contains(value));
        *known = Some(text);
    }

    /// A cookie that repeats a secret stays in memory only.
    async fn write_cookies(&self, environment: &Environment) -> std::io::Result<()> {
        let mask = self.mask(environment);
        let _guard = self.history.lock().await;
        let text = self.cookies.lock().write(|value| mask.contains(value));
        let is_unchanged = match self.cookie_text.lock().as_ref() {
            // No file for a project without cookies.
            Some(known) if known.is_empty() => text.lines().count() <= 1,
            Some(known) => *known == text,
            // The file is there and could not be read, so it must not be replaced.
            None => true,
        };
        if is_unchanged {
            return Ok(());
        }
        let path = self.cookie_path();
        if let Some(folder) = path.parent() {
            tokio::fs::create_dir_all(folder).await?;
        }
        tokio::fs::write(&path, &text).await?;
        *self.cookie_text.lock() = Some(text);
        Ok(())
    }
}

fn plan(request: &RunRequest) -> Result<Vec<PlannedRequest>, HttpError> {
    let file = match &request.text {
        Some(text) => LoadedFile {
            path: request.file.clone(),
            parsed: parse(text),
            text: text.clone(),
        },
        None => LoadedFile::read(&request.file)?,
    };
    let file = Arc::new(file);
    let key = identity(&request.file);
    let mut planner = Planner::default();
    planner.files.insert(key.clone(), file.clone());
    let mut active = vec![key];
    let steps: Vec<Step> = match request.selection {
        Selection::All => file.parsed.steps.clone(),
        Selection::Request(index) => vec![Step::Request(index)],
        Selection::Run(index) => vec![Step::Run(index)],
        Selection::At(offset) => step_at(&file.parsed, offset).into_iter().collect(),
    };
    for step in steps {
        let exists = match step {
            Step::Request(index) => index < file.parsed.requests.len(),
            Step::Run(index) => index < file.parsed.runs.len(),
        };
        if !exists {
            return Err(HttpError::Request("There is no such request.".to_string()));
        }
        planner.add_step(&file, step, &[], &mut active)?;
    }
    if planner.planned.is_empty() {
        return Err(HttpError::Request("There is no request here.".to_string()));
    }
    Ok(planner.planned)
}

fn step_at(file: &HttpFile, offset: usize) -> Option<Step> {
    let run = file
        .runs
        .iter()
        .position(|run| run.range.start <= offset && offset <= run.range.end)
        .map(Step::Run);
    run.or_else(|| {
        file.requests
            .iter()
            .rposition(|request| request.range.start <= offset && offset <= request.range.end)
            .map(Step::Request)
    })
}

fn load_scripts(
    scripts: &[Script],
    file: &LoadedFile,
    resolver: &mut Resolver<'_>,
) -> Result<Vec<ScriptSource>, HttpError> {
    let mut sources = Vec::new();
    for script in scripts {
        sources.push(match &script.content {
            ScriptContent::Inline(code) => {
                let offset = code.position(0);
                let before = file.text.get(..offset).unwrap_or_default();
                let line_start = before.rfind('\n').map_or(0, |index| index + 1);
                ScriptSource {
                    code: code.as_str().to_string(),
                    path: file.path.clone(),
                    offset,
                    line: before.matches('\n').count() + 1,
                    column: before[line_start..].chars().count() + 1,
                }
            }
            ScriptContent::File(path) => {
                let rendered = resolver.render(path, &file.path);
                let path = paths::resolve(file.directory(), &rendered.text);
                let code = std::fs::read_to_string(&path).map_err(|error| {
                    HttpError::file(&path, format!("The script can't be read ({error})"))
                })?;
                ScriptSource {
                    code,
                    path,
                    offset: 0,
                    line: 1,
                    column: 1,
                }
            }
        });
    }
    Ok(sources)
}

fn load_common_scripts(file: &LoadedFile) -> Result<Vec<ScriptSource>, HttpError> {
    let scopes = Scopes::default();
    let context = ResolveContext::default();
    load_scripts(
        &file.parsed.common_scripts,
        file,
        &mut Resolver::new(&scopes, &context, 0),
    )
}

/// The request as a script sees it. `sent` is there once the request was built.
fn script_request(
    request: &HttpRequest,
    sent: Option<&SentTexts>,
    iteration: usize,
    template_values: Vec<Value>,
) -> ScriptRequest {
    let body: Vec<String> = request
        .body
        .iter()
        .flat_map(|body| &body.parts)
        .map(|part| match part {
            BodyPart::Text(text) => text.as_str().to_string(),
            BodyPart::File(file) => format!("< {}", file.path.as_str()),
        })
        .collect();
    ScriptRequest {
        method: request.method_name().to_string(),
        url: ScriptText {
            raw: request.target.as_str().to_string(),
            substituted: sent.map(|sent| sent.url.clone()),
        },
        headers: request
            .headers
            .iter()
            .enumerate()
            .map(|(index, header)| {
                let text = ScriptText {
                    raw: header.value.as_str().to_string(),
                    substituted: sent.and_then(|sent| sent.headers.get(index).cloned()),
                };
                (header.name.value.clone(), text)
            })
            .collect(),
        body: ScriptText {
            raw: body.join("\n"),
            substituted: sent.map(|sent| sent.body.clone()),
        },
        iteration,
        template_values,
    }
}

async fn write_output(output: &OutputPlan, response: &Response) -> std::io::Result<PathBuf> {
    let (path, mut file) = paths::create_file(&output.path, output.overwrite).await?;
    response.body.write_to(&mut file).await?;
    Ok(path)
}
