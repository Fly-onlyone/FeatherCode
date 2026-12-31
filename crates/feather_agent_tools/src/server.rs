//! The socket that the relays connect to, and the tokens that open it.
//!
//! The tools change code, so nobody gets in without the token of a terminal. The socket and the
//! files with the tokens lie in folders that only the user's account can open. A program that runs
//! under this account could read a token, but it could also change the files directly.
//!
//! The socket has a folder of its own, and so has each token. An agent in a sandbox needs the right
//! to write to the socket, which must not let it read the token of another session.

#[cfg(test)]
mod tests;

use crate::{
    AgentToolsSettings, SERVER_NAME, ToolSession,
    kept_files::SessionFiles,
    relay::{RELAY_ARGUMENT, SOCKET_VARIABLE, TOKEN_VARIABLE},
    tools,
};
use anyhow::{Context as _, Result, anyhow, ensure};
use collections::HashMap;
use context_server::{
    listener::McpServer,
    types::{
        Implementation, InitializeResponse, LATEST_PROTOCOL_VERSION, ProtocolVersion, Request,
        ServerCapabilities, ToolsCapabilities, VERSION_2024_11_05, VERSION_2025_03_26,
        VERSION_2025_06_18, requests::Initialize,
    },
};
use futures::{
    AsyncBufRead, AsyncBufReadExt as _, AsyncReadExt as _, FutureExt as _, StreamExt as _,
    future::Shared, io::BufReader, select_biased, stream::FuturesUnordered,
};
use gpui::{App, AppContext as _, AsyncApp, BackgroundExecutor, Global, SharedString, Task};
use net::async_net::{UnixListener, UnixStream};
use rand::{TryRngCore as _, rngs::OsRng};
use serde_json::json;
use settings::Settings as _;
use sha2::{Digest as _, Sha256};
use std::{
    cell::{Cell, RefCell},
    fs, io,
    io::Write as _,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::Duration,
};
use util::ResultExt as _;
use uuid::Uuid;

/// The path of a socket has at most 104 bytes on macOS and 108 elsewhere.
const SOCKET_FOLDER: &str = "s";
const SOCKET_NAME: &str = "s";
const CONFIG_NAME: &str = "mcp.json";
/// A token has 64 characters.
const LONGEST_TOKEN_LINE: u64 = 200;
const TIME_FOR_THE_TOKEN: Duration = Duration::from_secs(5);
/// A younger folder can belong to a Feather that has not opened its socket yet.
const AGE_OF_OLD_FOLDERS: Duration = Duration::from_secs(60);
const PAUSE_AFTER_AN_ERROR: Duration = Duration::from_secs(1);

const TURNED_OFF: &str = "The code tools of Feather are turned off. The user can turn them on with the setting \
     agent.terminal_code_tools.";

const INSTRUCTIONS: &str = "The code tools of Feather, the editor in whose terminal you run. They use its language \
servers, formatters and run configurations.

- Give absolute paths. After a move to a Git worktree, a relative path could mean another working \
copy.
- Before you report a task as done, use get_file_problems on every file you changed. Trust an empty \
list only when the status is `checked`. Any other status says what is missing.
- Use reformat_file to format code.
- Use rename_refactoring to rename a symbol, not find and replace.
- Feather ends an idle session one minute after its window closes. Use keep_session_running before \
you end a turn to wait for something that Feather cannot see, such as a message from another \
session or from a person. It is not needed for your own commands and scheduled jobs, which Feather \
sees. Use release_session when the wait is over.";

/// Only this is kept of a token. A lookup by the hash tells nothing about the token through the
/// time it takes.
type TokenHash = [u8; 32];
type Accesses = Rc<RefCell<HashMap<TokenHash, Weak<Access>>>>;
/// Its error is text, because every terminal that waits gets it.
type Opening = Shared<Task<Result<Rc<Listening>, SharedString>>>;
type AddTools = Rc<dyn Fn(&mut McpServer, &ToolSession)>;

struct ToolServer {
    /// Holds one folder for each running Feather.
    root: PathBuf,
    add_tools: AddTools,
    accesses: Accesses,
    /// `None` until the first terminal asks.
    listening: Option<Opening>,
}

impl Global for ToolServer {}

struct Listening {
    folder: PathBuf,
    socket: PathBuf,
    _accept_connections: Task<()>,
}

/// What a token opens. Only the registration owns it, so that everything ends with that.
struct Access {
    session: ToolSession,
    token: TokenHash,
    accesses: Accesses,
    config_path: PathBuf,
    next_connection: Cell<u64>,
    connections: RefCell<HashMap<u64, Task<()>>>,
    _files: SessionFiles,
}

impl Drop for Access {
    fn drop(&mut self) {
        self.accesses.borrow_mut().remove(&self.token);
        if let Some(folder) = self.config_path.parent()
            && let Err(error) = fs::remove_dir_all(folder)
            && error.kind() != io::ErrorKind::NotFound
        {
            log::error!("could not delete the folder of an ended agent: {error}");
        }
    }
}

/// The access of one terminal. Dropping it ends the access and deletes the file with its folder.
pub struct Registration {
    access: Rc<Access>,
}

impl Registration {
    /// The file for `claude --mcp-config`.
    pub fn config_path(&self) -> &Path {
        &self.access.config_path
    }
}

pub(crate) fn init(cx: &mut App) {
    init_in(
        paths::temp_dir().join("agent_tools"),
        Rc::new(tools::add_tools),
        cx,
    );
}

fn init_in(root: PathBuf, add_tools: AddTools, cx: &mut App) {
    cx.set_global(ToolServer {
        root,
        add_tools,
        accesses: Accesses::default(),
        listening: None,
    });
    cx.on_app_quit(|cx| {
        let listening = cx.global_mut::<ToolServer>().listening.take();
        if let Some(Ok(listening)) = listening.as_ref().and_then(|listening| listening.peek()) {
            fs::remove_dir_all(&listening.folder)
                .context("could not delete the folder of the code tools")
                .log_err();
        }
        async {}
    })
    .detach();
}

fn ensure_enabled(cx: &App) -> Result<()> {
    ensure!(AgentToolsSettings::get_global(cx).enabled, TURNED_OFF);
    Ok(())
}

/// Lets the agent of a terminal use the tools. `file_id` names the folder of this start.
pub fn register(session: ToolSession, file_id: Uuid, cx: &mut App) -> Task<Result<Registration>> {
    if let Err(error) = ensure_enabled(cx) {
        return Task::ready(Err(error));
    }
    // The tests of other crates start agents without this server.
    if !cx.has_global::<ToolServer>() {
        return Task::ready(Err(anyhow!("the server of the code tools was not started")));
    }
    let listening = listening(cx);
    let accesses = cx.global::<ToolServer>().accesses.clone();
    cx.spawn(async move |cx| {
        let listening = listening.await.map_err(|error| anyhow!(error))?;
        let token = random_hex::<32>()?;
        let config_path = listening.folder.join(file_id.to_string()).join(CONFIG_NAME);
        let config = config(&std::env::current_exe()?, &listening.socket, &token)?;
        cx.background_spawn({
            let config_path = config_path.clone();
            async move { write_in_new_folder(&config_path, config.as_bytes()) }
        })
        .await
        .context("could not write the file for the code tools of an agent")?;

        let token = hash_of(token.as_bytes());
        let files = cx.update(|cx| SessionFiles::new(&session, cx));
        let access = Rc::new(Access {
            session,
            token,
            accesses: accesses.clone(),
            config_path,
            next_connection: Cell::new(0),
            connections: RefCell::default(),
            _files: files,
        });
        accesses.borrow_mut().insert(token, Rc::downgrade(&access));
        Ok(Registration { access })
    })
}

/// Opens the socket for the first terminal, and again after it could not be opened.
fn listening(cx: &mut App) -> Opening {
    let server = cx.global::<ToolServer>();
    if let Some(listening) = &server.listening
        && !matches!(listening.peek(), Some(Err(_)))
    {
        return listening.clone();
    }
    let root = server.root.clone();
    let accesses = server.accesses.clone();
    let add_tools = server.add_tools.clone();
    let listening = cx
        .spawn(async move |cx| {
            let opened = cx.background_spawn({
                let root = root.clone();
                async move { open_socket(&root) }
            });
            let (folder, socket, listener) = opened.await.map_err(|error| {
                SharedString::from(format!(
                    "could not open the socket for the code tools of agents: {error:#}"
                ))
            })?;
            cx.background_spawn(async move {
                remove_old_folders(&root, AGE_OF_OLD_FOLDERS).log_err();
            })
            .detach();
            Ok::<_, SharedString>(Rc::new(Listening {
                folder,
                socket,
                _accept_connections: cx.spawn(async move |cx| {
                    accept_connections(listener, accesses, add_tools, cx).await
                }),
            }))
        })
        .shared();
    cx.global_mut::<ToolServer>().listening = Some(listening.clone());
    listening
}

fn open_socket(root: &Path) -> Result<(PathBuf, PathBuf, UnixListener)> {
    let folder = root.join(random_hex::<4>()?);
    let socket = socket_in(&folder);
    private_folders().recursive(true).create(root)?;
    // Fails when the folder is there, so that nobody can prepare one for Feather.
    private_folders().create(&folder)?;
    private_folders().create(folder.join(SOCKET_FOLDER))?;
    match UnixListener::bind(&socket) {
        Ok(listener) => Ok((folder, socket, listener)),
        Err(error) => {
            fs::remove_dir_all(&folder).log_err();
            Err(error.into())
        }
    }
}

fn socket_in(folder: &Path) -> PathBuf {
    folder.join(SOCKET_FOLDER).join(SOCKET_NAME)
}

/// On Windows a folder inherits the access list of the user's profile.
fn private_folders() -> fs::DirBuilder {
    #[cfg(unix)]
    {
        let mut folders = fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(&mut folders, 0o700);
        folders
    }
    #[cfg(not(unix))]
    fs::DirBuilder::new()
}

/// Removes what a Feather that crashed has left behind. The folder of another running one stays.
fn remove_old_folders(root: &Path, least_age: Duration) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let folder = entry?.path();
        // Another Feather can remove its folder at the same time.
        if is_old_folder(&folder, least_age).unwrap_or(false) && is_abandoned(&socket_in(&folder)) {
            fs::remove_dir_all(&folder).log_err();
        }
    }
    Ok(())
}

/// An unknown age is not old: the clock may have been set back.
fn is_old_folder(path: &Path, least_age: Duration) -> io::Result<bool> {
    let metadata = fs::symlink_metadata(path)?;
    let age = metadata.modified()?.elapsed();
    Ok(metadata.is_dir() && age.is_ok_and(|age| age >= least_age))
}

fn is_abandoned(socket: &Path) -> bool {
    // When its folder is missing as well, Windows does not say on a connection that it is not there.
    let is_missing =
        fs::symlink_metadata(socket).is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
    is_missing
        || net::UnixStream::connect(socket)
            .is_err_and(|error| error.kind() == io::ErrorKind::ConnectionRefused)
}

fn random_hex<const BYTES: usize>() -> Result<String> {
    let mut bytes = [0; BYTES];
    OsRng
        .try_fill_bytes(&mut bytes)
        .context("the system gave no random numbers")?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn hash_of(token: &[u8]) -> TokenHash {
    Sha256::digest(token).into()
}

fn config(program: &Path, socket: &Path, token: &str) -> Result<String> {
    let as_text = |path: &Path| {
        path.to_str()
            .map(str::to_string)
            .with_context(|| format!("the path {} is not valid Unicode", path.display()))
    };
    let config = json!({
        "mcpServers": {
            SERVER_NAME: {
                "command": as_text(program)?,
                "args": [RELAY_ARGUMENT],
                "env": {
                    SOCKET_VARIABLE: as_text(socket)?,
                    TOKEN_VARIABLE: token,
                },
            },
        },
    });
    Ok(serde_json::to_string(&config)?)
}

/// Never writes to a folder or a file that is already there, which could be open to others.
fn write_in_new_folder(path: &Path, content: &[u8]) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        private_folders().create(folder)?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(content)
}

async fn accept_connections(
    listener: UnixListener,
    accesses: Accesses,
    add_tools: AddTools,
    cx: &mut AsyncApp,
) {
    let mut openings = FuturesUnordered::new();
    loop {
        select_biased! {
            () = openings.select_next_some() => {}
            accepted = listener.accept().fuse() => match accepted {
                Ok((stream, _)) => openings.push(open_connection(
                    stream,
                    accesses.clone(),
                    add_tools.clone(),
                    cx.clone(),
                )),
                Err(error) => {
                    log::error!("could not accept a connection to the code tools: {error}");
                    cx.background_executor().timer(PAUSE_AFTER_AN_ERROR).await;
                }
            },
        }
    }
}

/// Closes the connection without a word unless it brings a token.
async fn open_connection(
    stream: UnixStream,
    accesses: Accesses,
    add_tools: AddTools,
    cx: AsyncApp,
) {
    let mut stream = BufReader::new(stream);
    let Some(token) = read_token(&mut stream, cx.background_executor()).await else {
        log::debug!("a connection to the code tools brought no token");
        return;
    };
    let access = accesses.borrow().get(&token).and_then(Weak::upgrade);
    let Some(access) = access else {
        log::debug!("a connection to the code tools brought a wrong or ended token");
        return;
    };

    let id = access.next_connection.get();
    access.next_connection.set(id + 1);
    let mut server = mcp_server();
    add_tools(&mut server, &access.session);
    let connection = cx.spawn({
        let access = Rc::downgrade(&access);
        async move |cx| {
            server.serve(stream, cx).await;
            if let Some(access) = access.upgrade() {
                access.connections.borrow_mut().remove(&id);
            }
        }
    });
    access.connections.borrow_mut().insert(id, connection);
}

/// `None` when there is no whole line in time, or when it is too long.
async fn read_token(
    stream: &mut (impl AsyncBufRead + Unpin),
    executor: &BackgroundExecutor,
) -> Option<TokenHash> {
    let mut line = Vec::new();
    let mut limited = stream.take(LONGEST_TOKEN_LINE);
    select_biased! {
        read = limited.read_until(b'\n', &mut line).fuse() => {
            read.ok()?;
        }
        () = executor.timer(TIME_FOR_THE_TOKEN).fuse() => return None,
    }
    Some(hash_of(line.strip_suffix(b"\n")?))
}

/// `requests::Ping` answers `null`, but the protocol wants an object.
struct Ping;

impl Request for Ping {
    type Params = serde_json::Value;
    type Response = serde_json::Value;
    const METHOD: &'static str = "ping";
}

fn mcp_server() -> McpServer {
    let mut server = McpServer::without_socket();
    server.check_calls(ensure_enabled);
    server.handle_request::<Ping>(|_, _| Task::ready(Ok(json!({}))));
    server.handle_request::<Initialize>(|params, cx| {
        let is_known = [
            VERSION_2024_11_05,
            VERSION_2025_03_26,
            VERSION_2025_06_18,
            LATEST_PROTOCOL_VERSION,
        ]
        .contains(&params.protocol_version.0.as_str());
        Task::ready(Ok(InitializeResponse {
            protocol_version: if is_known {
                params.protocol_version
            } else {
                ProtocolVersion(LATEST_PROTOCOL_VERSION.to_string())
            },
            capabilities: ServerCapabilities {
                tools: Some(ToolsCapabilities { list_changed: None }),
                ..Default::default()
            },
            server_info: Implementation {
                name: SERVER_NAME.to_string(),
                title: None,
                version: release_channel::AppVersion::global(cx).to_string(),
                description: None,
            },
            instructions: Some(INSTRUCTIONS.to_string()),
            meta: None,
        }))
    });
    server
}
