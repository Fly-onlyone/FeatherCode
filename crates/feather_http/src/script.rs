use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::client::Response;
use crate::error::HttpError;
use crate::source::{Place, SourceText};
use crate::variables::{Globals, ResolveContext, Resolver, Scopes, VariableMap};

/// Runs the scripts of request files. The session calls it from Tokio, and drops the future when
/// the user cancels, so an engine with a thread of its own has to stop the script then.
#[async_trait]
pub trait ScriptEngine: Send + Sync {
    /// Runs the scripts one after another. An error in a script belongs in the outcome, together
    /// with what the script did before it. `Err` is for an engine that can't run at all.
    async fn run(&self, run: ScriptRun) -> Result<ScriptOutcome, HttpError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptPhase {
    /// The request is not built yet. Variables that the script sets take part in it.
    BeforeRequest,
    AfterResponse,
}

/// All a script can see.
#[derive(Clone, Debug)]
pub struct ScriptRun {
    pub phase: ScriptPhase,
    pub scripts: Vec<ScriptSource>,
    /// The `={% ... %}` blocks of the file.
    pub common: Vec<ScriptSource>,
    pub project_root: PathBuf,
    /// The request file.
    pub file: PathBuf,
    pub scopes: Scopes,
    pub request: ScriptRequest,
    pub response: Option<Arc<Response>>,
    pub(crate) context: ResolveContext,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptSource {
    pub code: String,
    /// The request file or the script file, for the place of an error.
    pub path: PathBuf,
    /// Where the code starts in that file.
    pub offset: usize,
    /// The line of the offset, from 1.
    pub line: usize,
    /// The characters before the offset in its line, plus 1.
    pub column: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScriptRequest {
    pub method: String,
    pub url: ScriptText,
    pub headers: Vec<(String, ScriptText)>,
    pub body: ScriptText,
    /// Which element of a collection the request uses, from 0.
    pub iteration: usize,
    /// The values of the templates in the order they are written, after the request was built.
    pub template_values: Vec<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScriptText {
    /// As written, with `{{variables}}`.
    pub raw: String,
    /// With the values of this request. `None` before the request is built, see
    /// [`ScriptRun::substitute`].
    pub substituted: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScriptOutcome {
    /// Replaces the global variables and headers of the session. Start from `run.scopes.globals`.
    pub globals: Globals,
    /// Replaces the variables of the request. Start from `run.scopes.request`.
    pub request_variables: VariableMap,
    pub tests: Vec<TestResult>,
    pub log: Vec<String>,
    /// Whether the script ended itself with `client.exit()`.
    pub has_exited: bool,
    pub error: Option<String>,
    /// Where the error is, in the request file or in a script file.
    pub error_place: Option<Place>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestResult {
    pub name: String,
    /// `None` when the test passed.
    pub failure: Option<String>,
}

/// What the scripts of one request did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScriptReport {
    pub tests: Vec<TestResult>,
    pub log: Vec<String>,
    pub error: Option<String>,
    /// Where the error is, in the request file or in a script file.
    pub error_place: Option<Place>,
    pub has_exited: bool,
    /// The request has scripts, and there is no engine to run them.
    pub is_unavailable: bool,
}

impl ScriptReport {
    pub(crate) fn add(&mut self, outcome: &ScriptOutcome) {
        self.tests.extend(outcome.tests.iter().cloned());
        self.log.extend(outcome.log.iter().cloned());
        self.has_exited |= outcome.has_exited;
        if self.error.is_none() {
            self.error = outcome.error.clone();
            self.error_place = outcome.error_place.clone();
        }
    }
}

impl ScriptRun {
    /// Text of the request with the variables a script has set so far, or `None` when one is
    /// missing.
    pub fn substitute(&self, text: &str, scopes: &Scopes) -> Option<String> {
        let mut resolver = Resolver::new(scopes, &self.context, self.request.iteration);
        let rendered = resolver.render(&SourceText::new(text, 0), &self.file);
        let is_complete = resolver.tokens.is_empty();
        (resolver.finish().is_ok() && is_complete).then_some(rendered.text)
    }

    /// The value of an expression such as `$random.uuid`, `$env.USER` or `users[0].name`.
    pub fn evaluate(&self, expression: &str, scopes: &Scopes) -> Result<Value, HttpError> {
        let mut resolver = Resolver::new(scopes, &self.context, self.request.iteration);
        let value = resolver.evaluate(expression, &self.file);
        resolver.finish()?;
        Ok(value.unwrap_or_default())
    }

    /// The value of an `@name = value` line of the file.
    pub fn file_variable(&self, name: &str, scopes: &Scopes) -> Option<String> {
        let mut resolver = Resolver::new(scopes, &self.context, self.request.iteration);
        let value = resolver.file_variable(name);
        resolver.finish().ok().and(value)
    }
}
