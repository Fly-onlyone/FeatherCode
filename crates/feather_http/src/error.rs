use std::path::PathBuf;
use std::time::Duration;

use crate::parser::RequestKind;
use crate::source::Place;

/// Why nothing was sent, or why sending failed. The text of each error is written for the user
/// and never holds a password or a token.
#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    #[error("This project isn't trusted, so nothing was sent.")]
    NotTrusted,
    #[error("{}", describe_problems(.0))]
    Variables(Vec<VariableProblem>),
    #[error(
        "Scripts are not available. The request has a script that must run before it, so nothing was sent."
    )]
    ScriptsNotAvailable,
    #[error("The script failed: {0}")]
    Script(String),
    #[error("{0}")]
    Request(String),
    #[error("{message}: {}", .path.display())]
    File { path: PathBuf, message: String },
    #[error("{0} requests are not available, so nothing was sent.")]
    OtherProtocol(RequestKind),
    #[error("The address of {host} can't be found: {message}")]
    Lookup { host: String, message: String },
    #[error("Can't connect to {address}: {message}")]
    Connect { address: String, message: String },
    #[error("The certificate of {host} isn't accepted: {message}")]
    Certificate { host: String, message: String },
    #[error("No secure connection to {host}: {message}")]
    Tls { host: String, message: String },
    #[error("The proxy {proxy} refused the connection: {message}")]
    Proxy { proxy: String, message: String },
    #[error("{what} took longer than {}.", describe_duration(.after))]
    Timeout { what: &'static str, after: Duration },
    #[error("The connection to {host} broke: {message}")]
    Connection { host: String, message: String },
    #[error("{0}")]
    Redirect(String),
    /// The server answered, but not in the way of WebSocket or gRPC.
    #[error("{0}")]
    Protocol(String),
    #[error("The sign-in \"{id}\" failed: {message}")]
    SignIn { id: String, message: String },
    #[error("Writing to {} was not allowed, so nothing was sent.", .0.display())]
    WriteNotAllowed(PathBuf),
}

impl HttpError {
    pub(crate) fn file(path: impl Into<PathBuf>, message: impl Into<String>) -> Self {
        Self::File {
            path: path.into(),
            message: message.into(),
        }
    }
}

/// A variable that has no value, and where it is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VariableProblem {
    /// The text between the braces.
    pub expression: String,
    pub message: String,
    pub place: Place,
}

fn describe_problems(problems: &[VariableProblem]) -> String {
    let mut lines = Vec::new();
    for problem in problems {
        if !lines.contains(&problem.message) {
            lines.push(problem.message.clone());
        }
    }
    lines.push("Nothing was sent.".to_string());
    lines.join("\n")
}

pub(crate) fn describe_duration(duration: &Duration) -> String {
    if duration.subsec_millis() != 0 {
        format!("{} ms", duration.as_millis())
    } else {
        format!("{} s", duration.as_secs())
    }
}

/// The error with its causes, because the outer text of a network error rarely says what is wrong.
pub(crate) fn describe_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !text.contains(&cause_text) {
            text.push_str(": ");
            text.push_str(&cause_text);
        }
        source = cause.source();
    }
    text
}
