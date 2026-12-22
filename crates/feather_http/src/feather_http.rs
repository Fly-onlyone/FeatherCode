//! Sends the requests of JetBrains `.http` files, over HTTP, WebSocket and gRPC.
//!
//! [`parse`] reads a file while it is typed. [`HttpSession::run`] sends its requests.
//! Everything that sends runs on Tokio, and dropping the future cancels it at any point.

mod auth;
mod body;
mod client;
mod cookies;
mod curl;
mod dynamic;
mod encoding;
mod environment;
mod error;
mod events;
mod graphql;
mod grpc;
mod history;
mod json_path;
mod oauth;
mod parser;
mod paths;
mod proto;
mod proxy;
mod request;
mod script;
mod session;
mod source;
mod stream;
mod template;
mod tls;
mod variables;
mod websocket;

#[cfg(test)]
mod tests;

pub use body::ResponseBody;
pub use client::{
    CertificateCheck, ClientSettings, Exchange, ProxyChoice, Response, RootCertificates, Timing,
};
pub use curl::{ConvertedCurl, curl_to_request};
pub use environment::{
    Environment, PRIVATE_FILE, PUBLIC_FILE, environment_key_range, environment_names,
};
pub use error::{HttpError, VariableProblem};
pub use events::ServerEvent;
pub use grpc::GrpcStatus;
pub use history::{COOKIES_FILE, LOG_FILE, history_folder};
pub use json_path::JsonPath;
pub use oauth::{DeviceCode, TokenKind};
pub use parser::{
    Body, BodyPart, Diagnostic, FileReference, Header, HttpFile, HttpRequest, HttpVersion,
    ImportDirective, InPlaceVariable, OutputFile, RequestKind, RunDirective, RunTarget, Script,
    ScriptContent, Severity, Spanned, Step, Tag, Tags, parse,
};
pub use paths::{is_inside, resolve as resolve_path};
pub use proto::{GrpcMethod, GrpcService};
pub use script::{
    ScriptEngine, ScriptOutcome, ScriptPhase, ScriptReport, ScriptRequest, ScriptRun, ScriptSource,
    ScriptText, TestResult,
};
pub use session::{
    DescribedVariable, HttpSession, Inspection, Interaction, KnownVariable, NoInteraction,
    RequestResult, RunEvent, RunReport, RunRequest, Selection, VariableSource,
};
pub use source::{Place, SourceText};
pub use stream::{
    Conversation, OutgoingMessage, StreamContent, StreamDirection, StreamHandle, StreamMessage,
};
pub use template::{TemplatePart, template_parts};
pub use variables::{Globals, Scopes, VariableMap};
