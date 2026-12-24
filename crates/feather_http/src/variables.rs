use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::Value;

use crate::dynamic::{self, DynamicVariable};
use crate::environment::Environment;
use crate::error::{HttpError, VariableProblem};
use crate::json_path::JsonPath;
use crate::oauth::TokenKind;
use crate::parser::InPlaceVariable;
use crate::source::{Place, SourceText};
use crate::template::{TemplatePart, template_parts};

pub type VariableMap = serde_json::Map<String, Value>;

/// Variables that a chain of variables can go through. More than this is a mistake.
const MAXIMUM_DEPTH: usize = 32;

/// What scripts leave for the requests after them. It lives as long as the session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Globals {
    pub variables: VariableMap,
    /// Headers for every request that does not have them itself.
    pub headers: Vec<(String, String)>,
}

/// Every variable a request can use. When a name exists more than once, the first of these has
/// it: a value written behind `run`, the environment, a global, the file, the request.
#[derive(Clone, Debug, Default)]
pub struct Scopes {
    pub environment: Arc<Environment>,
    pub globals: Globals,
    /// Set by a script for one request.
    pub request: VariableMap,
    pub(crate) overrides: Vec<(String, Rendered)>,
    pub(crate) file: FileVariables,
}

impl Scopes {
    /// The names of the `@name = value` variables of the file and of the `run` line.
    pub fn file_variable_names(&self) -> Vec<&str> {
        self.overrides
            .iter()
            .map(|(name, _)| name.as_str())
            .chain(self.file.definitions.iter().map(|(name, _)| name.as_str()))
            .collect()
    }
}

/// The `@name = value` lines a request sees. A value is worked out once, so that
/// `@id = {{$uuid}}` is the same everywhere in a request and its scripts.
#[derive(Clone, Debug, Default)]
pub(crate) struct FileVariables {
    path: PathBuf,
    definitions: Vec<(String, SourceText)>,
    values: Arc<Mutex<HashMap<String, Rendered>>>,
}

impl FileVariables {
    /// The nearest definition above the request counts, or the first one below it.
    pub fn new(path: PathBuf, variables: &[InPlaceVariable], position: usize) -> Self {
        let mut definitions: Vec<(String, SourceText)> = Vec::new();
        for variable in variables {
            let name = &variable.name.value;
            let is_above = variable.range.start < position;
            match definitions.iter_mut().find(|(known, _)| known == name) {
                Some((_, value)) if is_above => *value = variable.value.clone(),
                Some(_) => {}
                None => definitions.push((name.clone(), variable.value.clone())),
            }
        }
        Self {
            path,
            definitions,
            values: Arc::default(),
        }
    }
}

/// Text with its variables replaced.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Rendered {
    pub text: String,
    /// The text for the history: `{{name}}` stays where the value is private.
    pub logged: String,
    pub is_private: bool,
}

/// A piece of rendered text, for the encoders that treat a value differently from what is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Segment {
    pub text: String,
    pub from_variable: bool,
}

/// What stays the same for all variables of a run.
#[derive(Clone, Debug, Default)]
pub(crate) struct ResolveContext {
    pub project_root: PathBuf,
    pub history_folder: PathBuf,
    /// The tokens that were fetched already. A missing one is asked for in `Resolver::tokens`.
    pub tokens: HashMap<(String, TokenKind), String>,
}

#[derive(Clone, Debug)]
struct Resolved {
    value: Value,
    is_private: bool,
}

/// Replaces variables and collects everything that is wrong with them, so that all problems of a
/// request can be shown at once.
pub(crate) struct Resolver<'a> {
    scopes: &'a Scopes,
    context: &'a ResolveContext,
    /// Which element of a collection is taken.
    iteration: usize,
    /// The collections in use with their lengths.
    collections: Vec<(String, usize)>,
    problems: Vec<VariableProblem>,
    pub tokens: HashSet<(String, TokenKind)>,
    /// The values of the templates in the order they are written.
    pub template_values: Vec<Value>,
    active: Vec<String>,
}

impl<'a> Resolver<'a> {
    pub fn new(scopes: &'a Scopes, context: &'a ResolveContext, iteration: usize) -> Self {
        Self {
            scopes,
            context,
            iteration,
            collections: Vec::new(),
            problems: Vec::new(),
            tokens: HashSet::new(),
            template_values: Vec::new(),
            active: Vec::new(),
        }
    }

    pub fn render(&mut self, text: &SourceText, path: &std::path::Path) -> Rendered {
        self.render_segments(text, path).1
    }

    pub fn render_segments(
        &mut self,
        text: &SourceText,
        path: &std::path::Path,
    ) -> (Vec<Segment>, Rendered) {
        self.render_at(text.as_str(), &|range| Place {
            path: path.to_path_buf(),
            range: text.source_range(range),
        })
    }

    fn render_at(
        &mut self,
        text: &str,
        place: &dyn Fn(Range<usize>) -> Place,
    ) -> (Vec<Segment>, Rendered) {
        let mut segments = Vec::new();
        let mut rendered = Rendered::default();
        for part in template_parts(text) {
            match part {
                TemplatePart::Text(range) => {
                    rendered.text.push_str(&text[range.clone()]);
                    rendered.logged.push_str(&text[range.clone()]);
                    segments.push(Segment {
                        text: text[range].to_string(),
                        from_variable: false,
                    });
                }
                TemplatePart::Expression { outer, inner } => {
                    let expression = &text[inner];
                    let resolved = self.resolve(expression, &place(outer.clone()));
                    let (value, is_private) = match resolved {
                        Some(resolved) => (resolved.value, resolved.is_private),
                        None => (Value::Null, true),
                    };
                    let value_text = value_text(&value);
                    if self.active.is_empty() {
                        self.template_values.push(value);
                    }
                    if is_private {
                        rendered.logged.push_str(&text[outer]);
                        rendered.is_private = true;
                    } else {
                        rendered.logged.push_str(&value_text);
                    }
                    rendered.text.push_str(&value_text);
                    segments.push(Segment {
                        text: value_text,
                        from_variable: true,
                    });
                }
            }
        }
        (segments, rendered)
    }

    /// The value of one expression, for scripts.
    pub fn evaluate(&mut self, expression: &str, path: &std::path::Path) -> Option<Value> {
        let place = Place {
            path: path.to_path_buf(),
            range: 0..0,
        };
        self.resolve(expression, &place)
            .map(|resolved| resolved.value)
    }

    /// The value of an `@name = value` line, although the environment may have the same name.
    pub fn file_variable(&mut self, name: &str) -> Option<String> {
        let scopes = self.scopes;
        if let Some((_, rendered)) = scopes.overrides.iter().find(|(known, _)| known == name) {
            return Some(rendered.text.clone());
        }
        let (_, text) = scopes
            .file
            .definitions
            .iter()
            .find(|(known, _)| known == name)?;
        Some(self.resolve_file_variable(name, text).text)
    }

    /// The problems, or the number of requests that the collections ask for.
    pub fn finish(mut self) -> Result<Option<usize>, HttpError> {
        if !self.problems.is_empty() {
            return Err(HttpError::Variables(std::mem::take(&mut self.problems)));
        }
        let Some((first, length)) = self.collections.first() else {
            return Ok(None);
        };
        for (other, other_length) in &self.collections {
            if other_length != length {
                let values = |count: usize| match count {
                    1 => "1 value".to_string(),
                    count => format!("{count} values"),
                };
                return Err(HttpError::Request(format!(
                    "{{{{{first}}}}} has {} and {{{{{other}}}}} has {}. The lists of a request must have the same length, so nothing was sent.",
                    values(*length),
                    values(*other_length)
                )));
            }
        }
        Ok(Some(*length))
    }

    fn problem(&mut self, expression: &str, message: String, place: &Place) {
        self.problems.push(VariableProblem {
            expression: expression.to_string(),
            message,
            place: place.clone(),
        });
    }

    fn resolve(&mut self, expression: &str, place: &Place) -> Option<Resolved> {
        if expression.is_empty() {
            self.problem(
                expression,
                "There is no name between {{ and }}.".to_string(),
                place,
            );
            return None;
        }
        if self.active.len() >= MAXIMUM_DEPTH {
            self.problem(
                expression,
                format!("The variable {{{{{expression}}}}} goes through too many others."),
                place,
            );
            return None;
        }
        match dynamic::parse_dynamic(expression) {
            Some(Ok(variable)) => self.resolve_dynamic(expression, &variable, place),
            Some(Err(message)) => {
                self.problem(
                    expression,
                    format!("The variable {{{{{expression}}}}} can't be read: {message}."),
                    place,
                );
                None
            }
            None => self.resolve_path(expression, place),
        }
    }

    fn resolve_dynamic(
        &mut self,
        expression: &str,
        variable: &DynamicVariable,
        place: &Place,
    ) -> Option<Resolved> {
        let public = |value: String| {
            Some(Resolved {
                value: Value::String(value),
                is_private: false,
            })
        };
        let message = match variable.name.as_str() {
            "projectRoot" => {
                return public(self.context.project_root.to_string_lossy().into_owned());
            }
            "historyFolder" => {
                return public(self.context.history_folder.to_string_lossy().into_owned());
            }
            "exampleServer" => {
                "{{$exampleServer}} is a server inside the JetBrains IDEs. Write another address."
                    .to_string()
            }
            "auth.token" | "auth.idToken" => match variable.arguments.as_slice() {
                [Value::String(id)] => {
                    let kind = if variable.name == "auth.token" {
                        TokenKind::Access
                    } else {
                        TokenKind::Id
                    };
                    let key = (id.clone(), kind);
                    let token = self.context.tokens.get(&key).cloned();
                    if token.is_none() {
                        self.tokens.insert(key);
                    }
                    return Some(Resolved {
                        value: Value::String(token.unwrap_or_default()),
                        is_private: true,
                    });
                }
                _ => format!(
                    "{{{{{expression}}}}} needs the name of a sign-in, for example {{{{$auth.token(\"id\")}}}}."
                ),
            },
            name => {
                if let Some(name) = name.strip_prefix("env.") {
                    match std::env::var(name) {
                        Ok(value) => {
                            return Some(Resolved {
                                value: Value::String(value),
                                is_private: true,
                            });
                        }
                        Err(_) => format!("The system has no environment variable {name}."),
                    }
                } else {
                    match dynamic::generate(variable) {
                        Some(Ok(value)) => {
                            return Some(Resolved {
                                value,
                                is_private: false,
                            });
                        }
                        Some(Err(message)) => {
                            format!("{{{{{expression}}}}} can't be made: {message}.")
                        }
                        None => format!("There is no built-in variable {{{{{expression}}}}}."),
                    }
                }
            }
        };
        self.problem(expression, message, place);
        None
    }

    fn resolve_path(&mut self, expression: &str, place: &Place) -> Option<Resolved> {
        let path = match JsonPath::parse(expression) {
            Ok(path) => path,
            Err(message) => {
                self.problem(
                    expression,
                    format!("The variable {{{{{expression}}}}} can't be read: {message}."),
                    place,
                );
                return None;
            }
        };
        let name = path.variable.as_str();
        if self.active.iter().any(|active| active == name) {
            self.problem(
                expression,
                format!("The variable {{{{{expression}}}}} is made from itself."),
                place,
            );
            return None;
        }

        let scopes = self.scopes;
        if let Some((_, rendered)) = scopes.overrides.iter().find(|(known, _)| known == name) {
            return self.select(
                expression,
                &path,
                &Value::String(rendered.text.clone()),
                rendered.is_private,
                false,
                place,
            );
        }
        let environment = &scopes.environment;
        if let Some(value) = environment.variables.get(name) {
            let is_private = environment.private_names.contains(name);
            return self.select(expression, &path, value, is_private, true, place);
        }
        if let Some(value) = scopes.globals.variables.get(name) {
            return self.select(expression, &path, value, false, false, place);
        }
        if let Some((_, text)) = scopes
            .file
            .definitions
            .iter()
            .find(|(known, _)| known == name)
        {
            let rendered = self.resolve_file_variable(name, text);
            return self.select(
                expression,
                &path,
                &Value::String(rendered.text),
                rendered.is_private,
                false,
                place,
            );
        }
        if let Some(value) = scopes.request.get(name) {
            return self.select(expression, &path, value, false, false, place);
        }
        self.problem(
            expression,
            match &scopes.environment.name {
                Some(environment) => format!(
                    "The variable {{{{{expression}}}}} has no value in the environment \"{environment}\"."
                ),
                None => {
                    format!("The variable {{{{{expression}}}}} has no value. No environment is chosen.")
                }
            },
            place,
        );
        None
    }

    fn resolve_file_variable(&mut self, name: &str, text: &SourceText) -> Rendered {
        let scopes = self.scopes;
        let known = scopes.file.values.lock().get(name).cloned();
        if let Some(rendered) = known {
            return rendered;
        }
        let state = (
            self.collections.len(),
            self.problems.len(),
            self.tokens.len(),
        );
        self.active.push(name.to_string());
        let rendered = self.render(text, &scopes.file.path);
        self.active.pop();
        // A value with an element of a collection is another one in the next request.
        if state
            == (
                self.collections.len(),
                self.problems.len(),
                self.tokens.len(),
            )
        {
            scopes
                .file
                .values
                .lock()
                .insert(name.to_string(), rendered.clone());
        }
        rendered
    }

    /// Follows the path into the value and, for a list, takes the element of this request.
    fn select(
        &mut self,
        expression: &str,
        path: &JsonPath,
        root: &Value,
        is_private: bool,
        has_templates: bool,
        place: &Place,
    ) -> Option<Resolved> {
        static NULL: Value = Value::Null;
        let found = path.select(root);
        let found_nothing = found.is_empty();
        let elements: Vec<&Value> = if path.is_definite() {
            match found.first() {
                Some(Value::Array(elements)) => elements.iter().collect(),
                Some(value) => {
                    return Some(self.expand(
                        path.variable.as_str(),
                        value,
                        is_private,
                        has_templates,
                        place,
                    ));
                }
                None => Vec::new(),
            }
        } else {
            found
        };
        if elements.is_empty() {
            let message = if !found_nothing {
                format!("The list {{{{{expression}}}}} is empty.")
            } else {
                format!(
                    "The variable \"{}\" exists, but {{{{{expression}}}}} finds nothing in it.",
                    path.variable
                )
            };
            self.problem(expression, message, place);
            return None;
        }
        self.collections
            .push((expression.to_string(), elements.len()));
        // Beyond the end only when lists differ in length, which `finish` reports.
        let element = elements.get(self.iteration).copied().unwrap_or(&NULL);
        Some(self.expand(
            path.variable.as_str(),
            element,
            is_private,
            has_templates,
            place,
        ))
    }

    /// Replaces the variables in a value of an environment file. The values of scripts are not
    /// touched: they can come from a server, which must not get at `{{$env.X}}` that way.
    fn expand(
        &mut self,
        name: &str,
        value: &Value,
        is_private: bool,
        has_templates: bool,
        place: &Place,
    ) -> Resolved {
        if !has_templates {
            return Resolved {
                value: value.clone(),
                is_private,
            };
        }
        self.active.push(name.to_string());
        let mut nested_private = false;
        let value = self.expand_value(value, place, &mut nested_private);
        self.active.pop();
        Resolved {
            value,
            is_private: is_private || nested_private,
        }
    }

    fn expand_value(&mut self, value: &Value, place: &Place, is_private: &mut bool) -> Value {
        match value {
            Value::String(text) if text.contains("{{") => {
                let (_, rendered) = self.render_at(text, &|_| place.clone());
                *is_private |= rendered.is_private;
                Value::String(rendered.text)
            }
            Value::Array(values) => Value::Array(
                values
                    .iter()
                    .map(|value| self.expand_value(value, place, is_private))
                    .collect(),
            ),
            Value::Object(values) => Value::Object(
                values
                    .iter()
                    .map(|(name, value)| {
                        (name.clone(), self.expand_value(value, place, is_private))
                    })
                    .collect(),
            ),
            _ => value.clone(),
        }
    }

    /// The configuration of a sign-in with its variables replaced.
    pub fn render_configuration(
        &mut self,
        configuration: &VariableMap,
        place: &Place,
    ) -> VariableMap {
        let mut is_private = false;
        self.active.push("Security".to_string());
        let values = configuration
            .iter()
            .map(|(name, value)| {
                (
                    name.clone(),
                    self.expand_value(value, place, &mut is_private),
                )
            })
            .collect();
        self.active.pop();
        values
    }
}

pub(crate) fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".to_string(),
        _ => value.to_string(),
    }
}
