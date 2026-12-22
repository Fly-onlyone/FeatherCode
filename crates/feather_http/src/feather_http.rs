//! Sends the requests of JetBrains `.http` files.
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
mod history;
mod json_path;
mod oauth;
mod parser;
mod paths;
mod proxy;
mod request;
mod script;
mod session;
mod source;
mod template;
mod tls;
mod variables;

#[cfg(test)]
mod tests;

pub use body::ResponseBody;
pub use client::{
    CertificateCheck, ClientSettings, Exchange, ProxyChoice, Response, RootCertificates, Timing,
};
pub use curl::{ConvertedCurl, curl_to_request};
pub use environment::{Environment, PRIVATE_FILE, PUBLIC_FILE, environment_names};
pub use error::{HttpError, VariableProblem};
pub use history::{COOKIES_FILE, LOG_FILE, history_folder};
pub use json_path::JsonPath;
pub use oauth::{DeviceCode, TokenKind};
pub use parser::{
    Body, BodyPart, Diagnostic, FileReference, Header, HttpFile, HttpRequest, HttpVersion,
    ImportDirective, InPlaceVariable, OutputFile, RequestKind, RunDirective, RunTarget, Script,
    ScriptContent, Severity, Spanned, Step, Tag, Tags, parse,
};
pub use script::{
    ScriptEngine, ScriptOutcome, ScriptPhase, ScriptReport, ScriptRequest, ScriptRun, ScriptSource,
    ScriptText, TestResult,
};
pub use session::{
    HttpSession, Interaction, NoInteraction, RequestResult, RunEvent, RunReport, RunRequest,
    Selection,
};
pub use source::{Place, SourceText};
pub use template::{TemplatePart, template_parts};
pub use variables::{Globals, Scopes, VariableMap};
