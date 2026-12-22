use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Error as SocketError;
use tokio_tungstenite::tungstenite::protocol::Message;

use crate::client::{ClientEvent, PreparedRequest, Response, SendContext};
use crate::error::{HttpError, describe_duration};
use crate::stream::{
    MessageLog, NORMAL_CLOSE, StreamCommand, StreamContent, StreamDirection, StreamHandle,
    Transcript, wait_until,
};
use crate::websocket::{Opening, Socket, closed, describe_error, open_socket};

/// The protocol of today, and the older one of `subscriptions-transport-ws`.
pub(crate) const SUBPROTOCOLS: &str = "graphql-transport-ws, graphql-ws";
const OLD_SUBPROTOCOL: &str = "graphql-ws";
/// One operation for each connection, so any name will do.
const OPERATION_ID: &str = "1";
const CLOSE_WAIT: Duration = Duration::from_secs(3);

/// An operation in the form that a server takes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GraphQlRequest {
    pub body: Value,
    pub is_subscription: bool,
    pub note: Option<String>,
}

/// Reads a query with the variables that can follow it. `name` is the name of the request, which
/// chooses one of several operations.
pub(crate) fn read_request(text: &str, name: Option<&str>) -> Result<GraphQlRequest, HttpError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(HttpError::Request(
            "A GRAPHQL request needs a query in its body.".to_string(),
        ));
    }
    // Copied from somewhere else, a body can be in its final form already.
    if let Ok(body @ Value::Object(_)) = serde_json::from_str::<Value>(text)
        && let Some(query) = body.get("query").and_then(Value::as_str)
    {
        let is_subscription = read_document(query)
            .operations
            .iter()
            .any(|operation| operation.is_subscription);
        return Ok(GraphQlRequest {
            body,
            is_subscription,
            note: None,
        });
    }

    let document = read_document(text);
    let (query, variables) = match document.variables {
        Some(start) => {
            let variables: Value = serde_json::from_str(&text[start..]).map_err(|error| {
                HttpError::Request(format!(
                    "The variables after the GraphQL query are not valid JSON: {error}."
                ))
            })?;
            (text[..start].trim_end(), Some(variables))
        }
        None => (text, None),
    };
    let operations = &document.operations;
    let chosen = operations
        .iter()
        .find(|operation| operation.name.is_some() && operation.name.as_deref() == name)
        .or(operations.first());
    let operation_name = chosen.and_then(|operation| operation.name.clone());
    let note = match &operation_name {
        Some(chosen) if operations.len() > 1 && Some(chosen.as_str()) != name => Some(format!(
            "The body has {} operations, and \"{chosen}\" was sent. Give the request the name of another one to send that.",
            operations.len()
        )),
        _ => None,
    };
    let is_subscription = chosen.is_some_and(|operation| operation.is_subscription);
    let mut body = serde_json::Map::new();
    body.insert("query".to_string(), Value::from(query));
    if let Some(variables) = variables {
        body.insert("variables".to_string(), variables);
    }
    if let Some(name) = operation_name {
        body.insert("operationName".to_string(), Value::from(name));
    }
    Ok(GraphQlRequest {
        body: Value::Object(body),
        is_subscription,
        note,
    })
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Operation {
    name: Option<String>,
    is_subscription: bool,
}

#[derive(Debug, Default)]
struct Document {
    operations: Vec<Operation>,
    /// Where the variables start.
    variables: Option<usize>,
}

/// Finds the operations and the end of the query. Whether the query is right is for the server
/// to say, so this knows just enough to not be misled by strings and comments.
fn read_document(text: &str) -> Document {
    let bytes = text.as_bytes();
    let mut document = Document::default();
    let mut index = 0;
    let mut braces = 0usize;
    let mut parentheses = 0usize;
    let mut is_between = true;
    let mut has_definition = false;
    while let Some(byte) = bytes.get(index) {
        match byte {
            b'#' => {
                index = find(text, index, "\n");
                continue;
            }
            b'"' => {
                index = end_of_string(text, index);
                continue;
            }
            b'(' => parentheses += 1,
            b')' => parentheses = parentheses.saturating_sub(1),
            _ if parentheses > 0 => {}
            b'{' if is_between && has_definition => {
                document.variables = Some(index);
                return document;
            }
            b'{' => {
                if is_between {
                    document.operations.push(Operation::default());
                    is_between = false;
                }
                braces += 1;
            }
            b'}' => {
                braces = braces.saturating_sub(1);
                if braces == 0 {
                    is_between = true;
                    has_definition = true;
                }
            }
            byte if is_between && is_name(*byte) => {
                is_between = false;
                let word = name_at(text, index);
                index += word.len();
                if matches!(word, "query" | "mutation" | "subscription") {
                    index = skip_space(text, index);
                    let name = name_at(text, index);
                    index += name.len();
                    document.operations.push(Operation {
                        name: (!name.is_empty()).then(|| name.to_string()),
                        is_subscription: word == "subscription",
                    });
                }
                continue;
            }
            _ => {}
        }
        index += 1;
    }
    document
}

fn is_name(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn name_at(text: &str, start: usize) -> &str {
    let rest = &text[start..];
    let end = rest
        .bytes()
        .position(|byte| !is_name(byte))
        .unwrap_or(rest.len());
    &rest[..end]
}

/// White space, commas and comments.
fn skip_space(text: &str, mut index: usize) -> usize {
    while let Some(byte) = text.as_bytes().get(index) {
        if *byte == b'#' {
            index = find(text, index, "\n");
        } else if byte.is_ascii_whitespace() || *byte == b',' {
            index += 1;
        } else {
            break;
        }
    }
    index
}

fn find(text: &str, start: usize, pattern: &str) -> usize {
    text[start..]
        .find(pattern)
        .map_or(text.len(), |offset| start + offset)
}

/// The offset behind the string that starts at `start`.
fn end_of_string(text: &str, start: usize) -> usize {
    const BLOCK: &str = "\"\"\"";
    let bytes = text.as_bytes();
    if text[start..].starts_with(BLOCK) {
        let mut index = start + BLOCK.len();
        loop {
            index = find(text, index, BLOCK);
            if index >= text.len() {
                return index;
            }
            let is_escaped = bytes[index - 1] == b'\\';
            index += BLOCK.len();
            if !is_escaped {
                return index;
            }
        }
    }
    let mut index = start + 1;
    while let Some(byte) = bytes.get(index) {
        match byte {
            b'\\' => index += 2,
            b'"' => return index + 1,
            b'\n' => return index,
            _ => index += 1,
        }
    }
    text.len()
}

/// Runs an operation over a WebSocket until the server has no more results or the user ends it.
pub(crate) async fn subscribe(
    request: &PreparedRequest,
    context: &SendContext<'_>,
    operation: &GraphQlRequest,
) -> Result<Response, HttpError> {
    let mut socket = match open_socket(request, context).await? {
        Opening::Refused(response) => return Ok(*response),
        Opening::Open(socket) => *socket,
    };
    let is_old = socket.protocol.as_deref() == Some(OLD_SUBPROTOCOL);
    let (handle, mut commands) = StreamHandle::receive_only();
    (context.observer)(ClientEvent::Opened(handle));
    let mut log = MessageLog::new(context);
    let mut transcript = Transcript::new(context.settings.memory_limit, "\n");
    send(&socket, &json!({"type": "connection_init", "payload": {}}));

    let mut is_acknowledged = false;
    let mut is_closing = false;
    let mut last_activity = Instant::now();
    let mut failure = None;

    enum Next {
        Received(Option<Result<Message, SocketError>>),
        Command(Option<StreamCommand>),
        Silence,
    }

    loop {
        let limit = if is_closing {
            Some(CLOSE_WAIT)
        } else if is_acknowledged && operation.is_subscription {
            request.stream_timeout
        } else {
            Some(request.stream_timeout.unwrap_or(request.read_timeout))
        };
        let limit = limit.filter(|limit| !limit.is_zero());
        let next = tokio::select! {
            message = socket.next() => Next::Received(message),
            command = commands.next(), if !is_closing => Next::Command(command),
            () = wait_until(limit.map(|limit| last_activity + limit)) => Next::Silence,
        };
        // What ends the operation: nothing yet, its end, or a sentence about what went wrong.
        let mut ending: Option<Option<String>> = None;
        match next {
            Next::Received(None) => break,
            Next::Received(Some(Err(error))) => {
                if !is_closing {
                    failure = Some(describe_error(&error));
                }
                break;
            }
            Next::Received(Some(Ok(Message::Text(text)))) if !is_closing => {
                last_activity = Instant::now();
                let answer: Value = serde_json::from_str(text.as_str()).unwrap_or_default();
                let payload = answer.get("payload").cloned();
                match answer.get("type").and_then(Value::as_str) {
                    Some("connection_ack") => {
                        is_acknowledged = true;
                        let start = if is_old { "start" } else { "subscribe" };
                        send(
                            &socket,
                            &json!({"id": OPERATION_ID, "type": start, "payload": operation.body}),
                        );
                    }
                    Some("ping") => send(&socket, &json!({"type": "pong"})),
                    Some("pong" | "ka") => {}
                    Some("next" | "data") => {
                        let text = payload.unwrap_or_default().to_string();
                        transcript.add(&text).await?;
                        log.add(StreamDirection::Received, StreamContent::Text(text));
                    }
                    Some("complete") => ending = Some(None),
                    Some(kind @ ("error" | "connection_error")) => {
                        let payload = payload.unwrap_or_default();
                        let what = if kind == "error" {
                            "operation"
                        } else {
                            "connection"
                        };
                        ending = Some(Some(match error_message(&payload) {
                            Some(message) => format!("The server refused the {what}: {message}"),
                            None => format!("The server refused the {what}."),
                        }));
                        let text = payload.to_string();
                        transcript.add(&text).await?;
                        log.add(StreamDirection::Received, StreamContent::Text(text));
                    }
                    _ => {
                        ending = Some(Some(
                            "The server sent something that is not GraphQL over WebSocket."
                                .to_string(),
                        ));
                    }
                }
            }
            Next::Received(Some(Ok(Message::Close(frame)))) => {
                let content = closed(frame);
                if !is_closing {
                    failure = Some(describe_close(&content));
                    is_closing = true;
                    last_activity = Instant::now();
                }
                log.add(StreamDirection::Received, content);
            }
            Next::Received(Some(Ok(_))) => {}
            Next::Command(Some(StreamCommand::Finish | StreamCommand::Close(_))) => {
                if is_acknowledged {
                    let stop = if is_old { "stop" } else { "complete" };
                    send(&socket, &json!({"id": OPERATION_ID, "type": stop}));
                }
                ending = Some(None);
            }
            Next::Command(_) => {}
            Next::Silence if is_closing => break,
            Next::Silence => {
                ending = Some(Some(format!(
                    "The server sent nothing for {}.",
                    describe_duration(&limit.unwrap_or_default())
                )));
            }
        }
        if let Some(reason) = ending {
            failure = reason;
            socket.close(&mut log, NORMAL_CLOSE, "");
            is_closing = true;
            last_activity = Instant::now();
        }
    }
    drop(commands);
    let content_type = if operation.is_subscription {
        "application/x-ndjson"
    } else {
        "application/json"
    };
    socket
        .finish(content_type, transcript, log.finish(), failure)
        .await
}

fn send(socket: &Socket, message: &Value) {
    socket.send(Message::text(message.to_string()));
}

/// The first message in a list of GraphQL errors, or in a single one.
fn error_message(payload: &Value) -> Option<String> {
    let error = match payload {
        Value::Array(errors) => errors.first()?,
        error => error,
    };
    error
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn describe_close(content: &StreamContent) -> String {
    let start = "The server closed the connection before the operation was complete";
    match content {
        StreamContent::Closed {
            code: Some(code),
            reason,
        } if reason.is_empty() => format!("{start} (code {code})."),
        StreamContent::Closed {
            code: Some(code),
            reason,
        } => format!("{start} (code {code}): {reason}"),
        _ => format!("{start}."),
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn body(text: &str, name: Option<&str>) -> Value {
        read_request(text, name).unwrap().body
    }

    #[test]
    fn variables_follow_the_query() {
        let query = "query Find($name: String = \"} {\", $in: In = {a: 1}) {\n  # a } comment\n  \
                     find(name: $name, text: \"\"\"a \\\"\"\" } \"\"\", in: {b: [2]}) { id }\n}";
        assert_eq!(
            body(&format!("{query}\n\n{{\"name\": \"x\"}}"), None),
            json!({"query": query, "variables": {"name": "x"}, "operationName": "Find"})
        );
        assert_eq!(
            body("{ a { b } }\n{}", None),
            json!({"query": "{ a { b } }", "variables": {}})
        );
        assert_eq!(body("{ a }", None), json!({"query": "{ a }"}));
        let error = read_request("{ a } { \"b\": }", None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("not valid JSON"), "{error}");
        assert!(read_request(" \n", None).is_err());
    }

    #[test]
    fn one_of_several_operations_is_chosen() {
        let text = "fragment F on T { id }\nquery One { a { ...F } }\nsubscription Two { b }";
        let first = read_request(text, None).unwrap();
        assert_eq!(first.body["operationName"], "One");
        assert!(!first.is_subscription);
        assert!(first.note.unwrap().contains("2 operations"));

        let second = read_request(text, Some("Two")).unwrap();
        assert_eq!(second.body["operationName"], "Two");
        assert!(second.is_subscription);
        assert_eq!(second.note, None);
        assert_eq!(second.body["query"], text);
    }

    #[test]
    fn a_finished_body_is_not_wrapped_again() {
        let text = r#"{"query": "subscription { a }", "variables": {"b": 1}}"#;
        let request = read_request(text, None).unwrap();
        assert_eq!(
            request.body,
            json!({"query": "subscription { a }", "variables": {"b": 1}})
        );
        assert!(request.is_subscription);
    }

    #[test]
    fn a_broken_query_does_not_confuse_the_reader() {
        for text in [
            "query {", "}", "\"", "\"\"\"", "query ä", "{ a(", "#", "{ \"\\",
        ] {
            assert!(read_request(text, None).is_ok(), "{text}");
        }
    }
}
