use super::*;
use crate::{Released, SessionKeeper};
use chrono::{DateTime, Local};
use context_server::{
    listener::{McpServerTool, ToolResponse},
    types::ToolResponseContent,
};
use futures::{
    AsyncWriteExt as _, TryStreamExt as _,
    channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
    future, stream,
};
use gpui::{TestAppContext, WeakEntity};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use settings::SettingsStore;
use tempfile::TempDir;

struct NoKeeper;

impl SessionKeeper for NoKeeper {
    fn keep(&self, _: String, _: DateTime<Local>, _: &mut App) -> Result<()> {
        Ok(())
    }

    fn release(&self, _: &mut App) -> Result<Released> {
        Ok(Released {
            was_kept: false,
            is_kept_by_user: false,
        })
    }
}

/// Takes no input.
#[derive(Deserialize, JsonSchema)]
struct NoInput {}

/// Never answers, and says when it starts and when it is dropped.
#[derive(Clone)]
struct Wait(UnboundedSender<&'static str>);

impl McpServerTool for Wait {
    type Input = NoInput;
    type Output = ();
    const NAME: &'static str = "wait";

    async fn run(&self, _: NoInput, _: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let events = self.0.clone();
        events.unbounded_send("started")?;
        let _guard = util::defer(move || {
            events.unbounded_send("dropped").ok();
        });
        future::pending().await
    }
}

#[derive(Clone)]
struct Answer;

impl McpServerTool for Answer {
    type Input = NoInput;
    type Output = ();
    const NAME: &'static str = "answer";

    async fn run(&self, _: NoInput, _: &mut AsyncApp) -> Result<ToolResponse<()>> {
        Ok(ToolResponse {
            content: vec![ToolResponseContent::Text {
                text: "the answer".into(),
            }],
            structured_content: (),
        })
    }
}

struct Setup {
    root: TempDir,
    events: UnboundedReceiver<&'static str>,
}

fn setup(cx: &mut TestAppContext) -> Setup {
    // The sockets are real ones, and wake the tests from another thread.
    cx.executor().allow_parking();
    let root = tempfile::tempdir().unwrap();
    let (sender, events) = unbounded();
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        init_in(
            root.path().to_path_buf(),
            Rc::new(move |server: &mut McpServer, _: &ToolSession| {
                server.add_tool(Wait(sender.clone()));
                server.add_tool(Answer);
            }),
            cx,
        );
    });
    Setup { root, events }
}

async fn register_agent(cx: &mut TestAppContext) -> Result<Registration> {
    let session = ToolSession {
        project: WeakEntity::new_invalid(),
        keeper: Rc::new(NoKeeper),
    };
    cx.update(|cx| register(session, Uuid::new_v4(), cx)).await
}

/// The socket and the token, as the relay gets them.
fn way_in(registration: &Registration) -> (PathBuf, String) {
    let config = fs::read(registration.config_path()).unwrap();
    let config: Value = serde_json::from_slice(&config).unwrap();
    let variables = &config["mcpServers"]["feather"]["env"];
    (
        variables[SOCKET_VARIABLE].as_str().unwrap().into(),
        variables[TOKEN_VARIABLE].as_str().unwrap().into(),
    )
}

struct Client(BufReader<UnixStream>);

impl Client {
    async fn connect(socket: &Path, first_bytes: &str) -> Self {
        let mut stream = UnixStream::connect(socket).await.unwrap();
        stream.write_all(first_bytes.as_bytes()).await.unwrap();
        Self(BufReader::new(stream))
    }

    async fn of(registration: &Registration) -> Self {
        let (socket, token) = way_in(registration);
        Self::connect(&socket, &format!("{token}\n")).await
    }

    async fn send(&mut self, message: Value) {
        let line = format!("{message}\n");
        self.0.write_all(line.as_bytes()).await.unwrap();
    }

    async fn read(&mut self) -> Value {
        let mut line = String::new();
        self.0.read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn ask(&mut self, id: u32, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        let answer = self.read().await;
        assert_eq!(answer["id"], id, "{answer}");
        answer
    }

    async fn start_waiting(&mut self, id: u32, setup: &mut Setup) {
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": "wait", "arguments": {}},
        }))
        .await;
        assert_eq!(setup.events.next().await, Some("started"));
    }

    /// Everything that comes until the connection closes. A closed connection can also show as an
    /// error, when it closes before everything was read.
    async fn read_until_closed(&mut self) -> Vec<u8> {
        let mut bytes = Vec::new();
        self.0.read_to_end(&mut bytes).await.ok();
        bytes
    }
}

#[gpui::test]
async fn closes_without_a_word_when_no_valid_token_comes(cx: &mut TestAppContext) {
    let _setup = setup(cx);
    let registration = register_agent(cx).await.unwrap();
    let (socket, token) = way_in(&registration);
    let ended = register_agent(cx).await.unwrap();
    let (_, ended_token) = way_in(&ended);
    drop(ended);

    let request = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
    for first_bytes in [
        format!("\n{request}\n"),
        format!("{request}\n"),
        format!("{}\n{request}\n", "0".repeat(64)),
        format!("{}\n{request}\n", token.to_uppercase()),
        format!("{ended_token}\n{request}\n"),
        "a".repeat(300),
        format!("{token}{}\n{request}\n", " ".repeat(300)),
    ] {
        let mut client = Client::connect(&socket, &first_bytes).await;
        let answer = client.read_until_closed().await;
        assert!(answer.is_empty(), "{first_bytes} got an answer");
    }

    let mut client = Client::of(&registration).await;
    assert_eq!(client.ask(1, "ping", json!({})).await["result"], json!({}));
}

#[gpui::test]
async fn gives_up_on_a_client_that_sends_nothing(cx: &mut TestAppContext) {
    let executor = cx.executor();
    let start = executor.now();
    let mut silent = stream::pending::<io::Result<Vec<u8>>>().into_async_read();
    assert!(read_token(&mut silent, &executor).await.is_none());
    assert!(executor.now() - start >= TIME_FOR_THE_TOKEN);
}

#[gpui::test]
async fn a_valid_token_opens_the_tools(cx: &mut TestAppContext) {
    let _setup = setup(cx);
    let registration = register_agent(cx).await.unwrap();
    let mut client = Client::of(&registration).await;

    // Claude Code asks this first, and goes on with `initialize` only after such an error.
    let answer = client.ask(0, "server/discover", json!({})).await;
    assert_eq!(answer["error"]["code"], -32601);

    for (asked, answered) in [
        ("2025-11-25", "2025-11-25"),
        ("2024-11-05", "2024-11-05"),
        ("2099-01-01", "2025-11-25"),
    ] {
        let params = json!({
            "protocolVersion": asked,
            "capabilities": {"roots": {}, "elicitation": {}},
            "clientInfo": {"name": "claude-code", "version": "2.1.358"},
        });
        let answer = client.ask(1, "initialize", params).await;
        let result = &answer["result"];
        assert_eq!(result["protocolVersion"], answered);
        assert_eq!(result["serverInfo"]["name"], "feather");
        assert_eq!(result["capabilities"], json!({"tools": {}}));
        assert_eq!(result["instructions"], INSTRUCTIONS);
    }
    client
        .send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .await;

    let answer = client.ask(2, "tools/list", json!({})).await;
    let tools = answer["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|tool| &tool["name"]).collect();
    assert_eq!(names, ["wait", "answer"]);

    let params = json!({"name": "answer", "arguments": {}});
    let answer = client.ask(3, "tools/call", params).await;
    assert_eq!(answer["result"]["content"][0]["text"], "the answer");
    assert_eq!(answer["result"]["isError"], false);
}

#[test]
fn the_instructions_are_short() {
    assert!(INSTRUCTIONS.len() < 1500, "{}", INSTRUCTIONS.len());
    assert!(!INSTRUCTIONS.contains("  "));
}

#[gpui::test]
async fn a_cancelled_call_is_dropped_and_the_others_go_on(cx: &mut TestAppContext) {
    let mut setup = setup(cx);
    let registration = register_agent(cx).await.unwrap();
    let mut client = Client::of(&registration).await;
    client.start_waiting(1, &mut setup).await;
    client.start_waiting(2, &mut setup).await;
    assert_eq!(client.ask(3, "ping", json!({})).await["result"], json!({}));

    client
        .send(json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {"requestId": 1, "reason": "the user pressed Escape"},
        }))
        .await;
    assert_eq!(setup.events.next().await, Some("dropped"));

    // The next answer is the one to this question: a cancelled call gets none.
    client.ask(4, "ping", json!({})).await;
    assert!(
        setup.events.try_recv().is_err(),
        "the other call was dropped"
    );
}

#[gpui::test]
async fn a_long_message_can_arrive_in_pieces_while_answers_go_out(cx: &mut TestAppContext) {
    let _setup = setup(cx);
    let registration = register_agent(cx).await.unwrap();
    let mut client = Client::of(&registration).await;

    let message = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "ping",
        "params": {"padding": "x".repeat(20_000)},
    });
    let line = format!("{message}\n");
    let (first, second) = line.split_at(10_000);
    let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});
    client
        .0
        .write_all(format!("{ping}\n{first}").as_bytes())
        .await
        .unwrap();
    assert_eq!(client.read().await["id"], 1);
    client.0.write_all(second.as_bytes()).await.unwrap();
    assert_eq!(client.read().await["id"], 2);
}

#[gpui::test]
async fn ending_a_registration_closes_its_connections(cx: &mut TestAppContext) {
    let mut setup = setup(cx);
    let registration = register_agent(cx).await.unwrap();
    let other = register_agent(cx).await.unwrap();
    let config_path = registration.config_path().to_path_buf();
    let mut client = Client::of(&registration).await;
    let mut other_client = Client::of(&other).await;
    client.start_waiting(1, &mut setup).await;

    drop(registration);
    assert!(!config_path.exists());
    assert!(!config_path.parent().unwrap().exists());
    assert_eq!(setup.events.next().await, Some("dropped"));
    assert!(client.read_until_closed().await.is_empty());

    assert!(other.config_path().exists());
    other_client.ask(1, "ping", json!({})).await;
}

#[gpui::test]
async fn the_setting_refuses_calls_and_new_terminals(cx: &mut TestAppContext) {
    let _setup = setup(cx);
    let registration = register_agent(cx).await.unwrap();
    let mut client = Client::of(&registration).await;
    client.ask(1, "ping", json!({})).await;

    cx.update(|cx| AgentToolsSettings::override_global(AgentToolsSettings { enabled: false }, cx));
    let params = json!({"name": "answer", "arguments": {}});
    let answer = client.ask(2, "tools/call", params.clone()).await;
    assert_eq!(answer["result"]["isError"], true);
    let text = answer["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("agent.terminal_code_tools"), "{text}");
    let error = register_agent(cx).await.err().unwrap().to_string();
    assert!(error.contains("agent.terminal_code_tools"), "{error}");

    cx.update(|cx| AgentToolsSettings::override_global(AgentToolsSettings { enabled: true }, cx));
    let answer = client.ask(3, "tools/call", params).await;
    assert_eq!(answer["result"]["isError"], false);
}

#[gpui::test]
async fn the_file_starts_the_relay_with_a_token_of_its_own(cx: &mut TestAppContext) {
    let setup = setup(cx);
    let first = register_agent(cx).await.unwrap();
    let second = register_agent(cx).await.unwrap();
    let (socket, first_token) = way_in(&first);
    let (second_socket, second_token) = way_in(&second);
    assert_eq!(socket, second_socket);
    assert_ne!(first_token, second_token);
    assert_eq!(first_token.len(), 64);

    // Who may write to the socket gets no way to a token, and a token leads to no other one.
    let folder = first.config_path().parent().unwrap();
    let other_folder = second.config_path().parent().unwrap();
    let socket_folder = socket.parent().unwrap();
    assert_ne!(folder, other_folder);
    assert_ne!(socket_folder, folder);
    let run_folder = folder.parent().unwrap();
    assert_eq!(run_folder.parent().unwrap(), setup.root.path());
    assert_eq!(other_folder.parent().unwrap(), run_folder);
    assert_eq!(socket_folder.parent().unwrap(), run_folder);
    let names = |folder: &Path| {
        fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(socket_folder), std::slice::from_ref(&socket));
    assert_eq!(names(folder), [first.config_path()]);
    let config: Value = serde_json::from_slice(&fs::read(first.config_path()).unwrap()).unwrap();
    assert_eq!(
        config,
        json!({"mcpServers": {"feather": {
            "command": std::env::current_exe().unwrap(),
            "args": ["--agent-tools"],
            "env": {
                "FEATHER_AGENT_TOOLS_SOCKET": socket,
                "FEATHER_AGENT_TOOLS_TOKEN": first_token,
            },
        }}})
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        for folder in [run_folder, folder, socket_folder] {
            assert_eq!(mode(folder), 0o700);
        }
        assert_eq!(mode(first.config_path()), 0o600);
    }
}

#[gpui::test]
async fn the_folder_is_gone_after_feather_quits(cx: &mut TestAppContext) {
    let setup = setup(cx);
    let registration = register_agent(cx).await.unwrap();
    assert_eq!(fs::read_dir(setup.root.path()).unwrap().count(), 1);
    cx.quit();
    assert_eq!(fs::read_dir(setup.root.path()).unwrap().count(), 0);
    drop(registration);
}

#[test]
fn removes_only_folders_that_nobody_listens_in() {
    let root = tempfile::tempdir().unwrap();
    let folder = |name: &str| {
        let folder = root.path().join(name);
        fs::create_dir(&folder).unwrap();
        folder
    };
    let without_socket = folder("without");
    fs::write(without_socket.join("agent.json"), "{}").unwrap();
    let running = folder("running");
    let listen_in = |folder: &Path| {
        fs::create_dir(folder.join(SOCKET_FOLDER)).unwrap();
        net::UnixListener::bind(socket_in(folder)).unwrap()
    };
    let _listener = listen_in(&running);
    let crashed = folder("crashed");
    drop(listen_in(&crashed));

    remove_old_folders(root.path(), AGE_OF_OLD_FOLDERS).unwrap();
    assert!(without_socket.exists() && running.exists() && crashed.exists());

    remove_old_folders(root.path(), Duration::ZERO).unwrap();
    assert!(!without_socket.exists());
    assert!(running.exists());
    assert!(!crashed.exists());
}
