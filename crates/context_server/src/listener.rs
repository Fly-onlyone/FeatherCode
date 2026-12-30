use ::serde::{Deserialize, Serialize};
use anyhow::{Context as _, Result, ensure};
use collections::{HashMap, IndexMap};
use futures::AsyncReadExt;
use futures::stream::StreamExt;
use futures::{
    AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt,
    channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
    future::select,
    io::BufReader,
    pin_mut,
};
use gpui::{App, AppContext, AsyncApp, Task};
use net::async_net::UnixListener;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::{json, value::RawValue};
use std::{
    any::TypeId,
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
};
use util::ResultExt;

use crate::{
    client::{CspResult, RequestId, Response},
    types::{
        CallToolParams, CallToolResponse, CancelledParams, ListToolsResponse, Notification,
        Request, Tool, ToolAnnotations, ToolResponseContent,
        notifications::Cancelled,
        requests::{CallTool, ListTools},
    },
};

/// Feather: a client could otherwise fill the memory with a line that never ends.
const LONGEST_MESSAGE: u64 = 16 * 1024 * 1024;

pub struct McpServer {
    socket_path: PathBuf,
    tools: Tools,
    handlers: Rc<RefCell<HashMap<&'static str, RequestHandler>>>,
    /// Feather: refuses calls with the error that it returns.
    call_check: Option<CallCheck>,
    _server_task: Task<()>,
}

/// Feather: in the order in which they were added, which clients see.
type Tools = Rc<RefCell<IndexMap<&'static str, RegisteredTool>>>;
type CallCheck = Rc<dyn Fn(&App) -> Result<()>>;

struct RegisteredTool {
    tool: Tool,
    handler: ToolHandler,
}

type ToolHandler = Box<
    dyn Fn(
        Option<serde_json::Value>,
        &mut AsyncApp,
    ) -> Task<Result<ToolResponse<serde_json::Value>>>,
>;
type RequestHandler = Box<dyn Fn(RequestId, Option<Box<RawValue>>, &App) -> Task<String>>;

impl McpServer {
    pub fn new(cx: &AsyncApp) -> Task<Result<Self>> {
        let task = cx.background_spawn(async move {
            let temp_dir = tempfile::Builder::new().prefix("zed-mcp").tempdir()?;
            let socket_path = temp_dir.path().join("mcp.sock");
            let listener = UnixListener::bind(&socket_path).context("creating mcp socket")?;

            anyhow::Ok((temp_dir, socket_path, listener))
        });

        cx.spawn(async move |cx| {
            let (temp_dir, socket_path, listener) = task.await?;
            let tools = Tools::default();
            let handlers = Rc::new(RefCell::new(HashMap::default()));
            let server_task = cx.spawn({
                let tools = tools.clone();
                let handlers = handlers.clone();
                async move |cx| {
                    while let Ok((stream, _)) = listener.accept().await {
                        let tools = tools.clone();
                        let handlers = handlers.clone();
                        cx.spawn(async move |cx| {
                            Self::serve_connection(stream, tools, handlers, None, cx).await
                        })
                        .detach();
                    }
                    drop(temp_dir)
                }
            });
            Ok(Self {
                socket_path,
                _server_task: server_task,
                tools,
                handlers,
                call_check: None,
            })
        })
    }

    /// Feather: a server for `serve`, which listens nowhere. Its socket path is empty.
    pub fn without_socket() -> Self {
        Self {
            socket_path: PathBuf::new(),
            tools: Tools::default(),
            handlers: Rc::default(),
            call_check: None,
            _server_task: Task::ready(()),
        }
    }

    /// Feather: answers one client until it goes away. Dropping the future ends the connection and
    /// drops the calls that still run.
    pub async fn serve(
        &self,
        stream: impl AsyncRead + AsyncWrite + Send + 'static,
        cx: &mut AsyncApp,
    ) {
        Self::serve_connection(
            stream,
            self.tools.clone(),
            self.handlers.clone(),
            self.call_check.clone(),
            cx,
        )
        .await
    }

    /// Feather: asked before each call of a tool. The agent reads the error instead of an answer.
    pub fn check_calls(&mut self, check: impl Fn(&App) -> Result<()> + 'static) {
        self.call_check = Some(Rc::new(check));
    }

    pub fn add_tool<T: McpServerTool + Clone + 'static>(&mut self, tool: T) {
        let mut settings = schemars::generate::SchemaSettings::draft07();
        settings.inline_subschemas = true;
        let mut generator = settings.into_generator();

        let input_schema = generator.root_schema_for::<T::Input>();

        let description = input_schema
            .get("description")
            .and_then(|desc| desc.as_str())
            .map(|desc| desc.to_string());
        debug_assert!(
            description.is_some(),
            "Input schema struct must include a doc comment for the tool description"
        );

        let registered_tool = RegisteredTool {
            tool: Tool {
                name: T::NAME.into(),
                title: None,
                description,
                input_schema: input_schema.into(),
                output_schema: if TypeId::of::<T::Output>() == TypeId::of::<()>() {
                    None
                } else {
                    Some(generator.root_schema_for::<T::Output>().into())
                },
                annotations: Some(tool.annotations()),
            },
            handler: Box::new({
                move |input_value, cx| {
                    let input = match input_value {
                        Some(input) => serde_json::from_value(input),
                        None => serde_json::from_value(serde_json::Value::Null),
                    };

                    let tool = tool.clone();
                    match input {
                        Ok(input) => cx.spawn(async move |cx| {
                            let output = tool.run(input, cx).await?;

                            Ok(ToolResponse {
                                content: output.content,
                                structured_content: serde_json::to_value(output.structured_content)
                                    .unwrap_or_default(),
                            })
                        }),
                        Err(err) => Task::ready(Err(err.into())),
                    }
                }
            }),
        };

        self.tools.borrow_mut().insert(T::NAME, registered_tool);
    }

    pub fn handle_request<R: Request>(
        &mut self,
        f: impl Fn(R::Params, &App) -> Task<Result<R::Response>> + 'static,
    ) {
        let f = Box::new(f);
        self.handlers.borrow_mut().insert(
            R::METHOD,
            Box::new(move |req_id, opt_params, cx| {
                let result = match opt_params {
                    Some(params) => serde_json::from_str(params.get()),
                    None => serde_json::from_value(serde_json::Value::Null),
                };

                let params: R::Params = match result {
                    Ok(params) => params,
                    Err(e) => {
                        return Task::ready(
                            serde_json::to_string(&Response::<R::Response> {
                                jsonrpc: "2.0",
                                id: req_id,
                                value: CspResult::Error(Some(crate::client::Error {
                                    message: format!("{e}"),
                                    code: -32700,
                                })),
                            })
                            .unwrap(),
                        );
                    }
                };
                let task = f(params, cx);
                cx.background_spawn(async move {
                    match task.await {
                        Ok(result) => serde_json::to_string(&Response {
                            jsonrpc: "2.0",
                            id: req_id,
                            value: CspResult::Ok(Some(result)),
                        })
                        .unwrap(),
                        Err(e) => serde_json::to_string(&Response {
                            jsonrpc: "2.0",
                            id: req_id,
                            value: CspResult::Error::<R::Response>(Some(crate::client::Error {
                                message: format!("{e}"),
                                code: -32603,
                            })),
                        })
                        .unwrap(),
                    }
                })
            }),
        );
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    // Feather: owns everything of the connection, so that dropping it ends the calls as well.
    async fn serve_connection(
        stream: impl AsyncRead + AsyncWrite + Send + 'static,
        tools: Tools,
        handlers: Rc<RefCell<HashMap<&'static str, RequestHandler>>>,
        call_check: Option<CallCheck>,
        cx: &mut AsyncApp,
    ) {
        let (read, write) = stream.split();
        let (incoming_tx, mut incoming_rx) = unbounded();
        let (outgoing_tx, outgoing_rx) = unbounded();
        let error_tx = outgoing_tx.clone();

        let _io_task = cx.background_spawn(async move {
            if let Err(error) =
                Self::handle_io(outgoing_rx, incoming_tx, error_tx, write, read).await
            {
                // Mostly a client that went away without closing its side first.
                log::info!("an MCP connection ended: {error:#}");
            }
        });
        let mut running = HashMap::<RequestId, Task<()>>::default();

        while let Some(request) = incoming_rx.next().await {
            running.retain(|_, task| !task.is_ready());

            let Some(request_id) = request.id.clone() else {
                if request.method == Cancelled::METHOD
                    && let Some(params) = request.params
                    && let Some(cancelled) =
                        serde_json::from_str::<CancelledParams>(params.get()).log_err()
                {
                    running.remove(&cancelled.request_id);
                }
                continue;
            };

            let task = if request.method == CallTool::METHOD {
                Self::handle_call_tool(
                    request_id.clone(),
                    request.params,
                    &tools,
                    call_check.as_ref(),
                    &outgoing_tx,
                    cx,
                )
            } else if request.method == ListTools::METHOD {
                Self::handle_list_tools(request_id, &tools, &outgoing_tx);
                continue;
            } else if let Some(handler) = handlers.borrow().get(&request.method.as_ref()) {
                let outgoing_tx = outgoing_tx.clone();

                let task = cx.update(|cx| handler(request_id.clone(), request.params, cx));
                Some(cx.spawn(async move |_| {
                    let response = task.await;
                    outgoing_tx.unbounded_send(response).ok();
                }))
            } else {
                Self::send_err(
                    request_id,
                    format!("unhandled method {}", request.method),
                    &outgoing_tx,
                );
                continue;
            };
            if let Some(task) = task {
                running.insert(request_id, task);
            }
        }
    }

    fn handle_list_tools(
        request_id: RequestId,
        tools: &Tools,
        outgoing_tx: &UnboundedSender<String>,
    ) {
        let response = ListToolsResponse {
            tools: tools.borrow().values().map(|t| t.tool.clone()).collect(),
            next_cursor: None,
            meta: None,
        };

        outgoing_tx
            .unbounded_send(
                serde_json::to_string(&Response {
                    jsonrpc: "2.0",
                    id: request_id,
                    value: CspResult::Ok(Some(response)),
                })
                .unwrap_or_default(),
            )
            .ok();
    }

    fn handle_call_tool(
        request_id: RequestId,
        params: Option<Box<RawValue>>,
        tools: &Tools,
        call_check: Option<&CallCheck>,
        outgoing_tx: &UnboundedSender<String>,
        cx: &mut AsyncApp,
    ) -> Option<Task<()>> {
        let result: Result<CallToolParams, serde_json::Error> = match params.as_ref() {
            Some(params) => serde_json::from_str(params.get()),
            None => serde_json::from_value(serde_json::Value::Null),
        };

        match result {
            Ok(params) => {
                if let Some(tool) = tools.borrow().get(&params.name.as_ref()) {
                    let outgoing_tx = outgoing_tx.clone();

                    let refusal = call_check.and_then(|check| cx.update(|cx| check(cx)).err());
                    let task = match refusal {
                        Some(refusal) => Task::ready(Err(refusal)),
                        None => (tool.handler)(params.arguments, cx),
                    };
                    Some(cx.spawn(async move |_| {
                        let response = match task.await {
                            Ok(result) => CallToolResponse {
                                content: result.content,
                                is_error: Some(false),
                                meta: None,
                                structured_content: if result.structured_content.is_null() {
                                    None
                                } else {
                                    Some(result.structured_content)
                                },
                            },
                            Err(err) => CallToolResponse {
                                content: vec![ToolResponseContent::Text {
                                    text: err.to_string(),
                                }],
                                is_error: Some(true),
                                meta: None,
                                structured_content: None,
                            },
                        };

                        outgoing_tx
                            .unbounded_send(
                                serde_json::to_string(&Response {
                                    jsonrpc: "2.0",
                                    id: request_id,
                                    value: CspResult::Ok(Some(response)),
                                })
                                .unwrap_or_default(),
                            )
                            .ok();
                    }))
                } else {
                    Self::send_err(
                        request_id,
                        format!("Tool not found: {}", params.name),
                        outgoing_tx,
                    );
                    None
                }
            }
            Err(err) => {
                Self::send_err(request_id, err.to_string(), outgoing_tx);
                None
            }
        }
    }

    fn send_err(
        request_id: RequestId,
        message: impl Into<String>,
        outgoing_tx: &UnboundedSender<String>,
    ) {
        outgoing_tx
            .unbounded_send(
                serde_json::to_string(&Response::<()> {
                    jsonrpc: "2.0",
                    id: request_id,
                    value: CspResult::Error(Some(crate::client::Error {
                        message: message.into(),
                        code: -32601,
                    })),
                })
                .unwrap(),
            )
            .ok();
    }

    // Feather: reads and writes side by side. A read that a write interrupted would lose the part of
    // a line that had arrived.
    async fn handle_io(
        mut outgoing_rx: UnboundedReceiver<String>,
        incoming_tx: UnboundedSender<RawRequest>,
        error_tx: UnboundedSender<String>,
        mut outgoing_bytes: impl Unpin + AsyncWrite,
        incoming_bytes: impl Unpin + AsyncRead,
    ) -> Result<()> {
        let write = async {
            while let Some(message) = outgoing_rx.next().await {
                log::trace!("send: {message}");
                outgoing_bytes.write_all(message.as_bytes()).await?;
                outgoing_bytes.write_all(b"\n").await?;
                outgoing_bytes.flush().await?;
            }
            anyhow::Ok(())
        };
        let read = async {
            let mut incoming_bytes = BufReader::new(incoming_bytes);
            let mut incoming_line = Vec::new();
            loop {
                incoming_line.clear();
                let bytes_read = (&mut incoming_bytes)
                    .take(LONGEST_MESSAGE)
                    .read_until(b'\n', &mut incoming_line)
                    .await?;
                if bytes_read == 0 {
                    return anyhow::Ok(());
                }
                ensure!(
                    incoming_line.ends_with(b"\n") || (bytes_read as u64) < LONGEST_MESSAGE,
                    "a message is longer than {LONGEST_MESSAGE} bytes"
                );
                log::trace!("recv: {}", String::from_utf8_lossy(&incoming_line));
                match serde_json::from_slice(&incoming_line) {
                    Ok(message) => {
                        incoming_tx.unbounded_send(message).log_err();
                    }
                    Err(error) => {
                        // The message itself stays out of the log: it can hold code.
                        log::error!("failed to parse incoming message: {error}");
                        error_tx
                            .unbounded_send(serde_json::to_string(&json!({
                                "jsonrpc": "2.0",
                                "error": json!({
                                    "code": -32603,
                                    "message": format!("Failed to parse: {error}"),
                                }),
                            }))?)
                            .log_err();
                    }
                }
            }
        };
        pin_mut!(write, read);
        select(write, read).await.factor_first().0
    }
}

pub trait McpServerTool {
    type Input: DeserializeOwned + JsonSchema;
    type Output: Serialize + JsonSchema;

    const NAME: &'static str;

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations {
            title: None,
            read_only_hint: None,
            destructive_hint: None,
            idempotent_hint: None,
            open_world_hint: None,
        }
    }

    fn run(
        &self,
        input: Self::Input,
        cx: &mut AsyncApp,
    ) -> impl Future<Output = Result<ToolResponse<Self::Output>>>;
}

#[derive(Debug)]
pub struct ToolResponse<T> {
    pub content: Vec<ToolResponseContent>,
    pub structured_content: T,
}

#[derive(Debug, Serialize, Deserialize)]
struct RawRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<RequestId>,
    method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<Box<serde_json::value::RawValue>>,
}
