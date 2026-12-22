//! What an editor shows about the variables of a request file. Nothing is sent, and no script runs.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use super::{HttpSession, LoadedFile, RunRequest};
use crate::dynamic::parse_dynamic;
use crate::environment::{Environment, load_environment, variable_files};
use crate::error::{HttpError, VariableProblem};
use crate::history::history_folder;
use crate::json_path::JsonPath;
use crate::parser::{BodyPart, Script, ScriptContent, parse};
use crate::paths;
use crate::source::SourceText;
use crate::variables::{FileVariables, ResolveContext, Resolver, Scopes, value_text};

/// A larger script file is not searched for the variables that it sets.
const MAXIMUM_SCRIPT: u64 = 1024 * 1024;
/// These entries of an environment configure something and are no variables.
const CONFIGURATION: &[&str] = &["Security"];

/// The variables of a request file, and what is wrong with them.
#[derive(Clone, Debug, Default)]
pub struct Inspection {
    /// Variables without a value, each at the place where it is used. One that a script of the
    /// file sets is not among them.
    pub problems: Vec<VariableProblem>,
    pub variables: Vec<KnownVariable>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownVariable {
    pub name: String,
    /// As it is written. `None` for a private value.
    pub value: Option<String>,
    pub source: VariableSource,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VariableSource {
    /// In this file, for the environment of this name. See [`environment_key_range`].
    ///
    /// [`environment_key_range`]: crate::environment_key_range
    Environment { path: PathBuf, environment: String },
    /// Set by a script since the project was opened.
    Global,
    /// An `@name = value` line, with its range in the request file.
    File(Range<usize>),
    /// Built in, such as `$uuid`.
    Dynamic,
}

/// The value that an expression has at some place of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DescribedVariable {
    /// The variable that the expression starts with.
    pub name: String,
    /// `None` when it is private.
    pub value: Option<String>,
    /// Why there is no value.
    pub problem: Option<String>,
    pub source: Option<VariableSource>,
}

struct Inspected {
    file: LoadedFile,
    environment: Arc<Environment>,
    context: ResolveContext,
}

impl HttpSession {
    /// Reads the environment files and looks at every variable of the file. It blocks.
    pub fn inspect(&self, run: &RunRequest) -> Result<Inspection, HttpError> {
        let inspected = self.open_for_inspection(run)?;
        let file = &inspected.file;
        let mut problems: Vec<VariableProblem> = Vec::new();
        let mut look_at = |texts: Vec<&SourceText>, position: usize| {
            let scopes = self.scopes_at(&inspected, position);
            let mut resolver = Resolver::new(&scopes, &inspected.context, 0);
            for text in texts {
                resolver.render(text, &file.path);
            }
            if let Err(HttpError::Variables(found)) = resolver.finish() {
                for problem in found {
                    if problem.place.path == file.path
                        && !problems.iter().any(|known| known.place == problem.place)
                    {
                        problems.push(problem);
                    }
                }
            }
        };
        for request in &file.parsed.requests {
            let mut texts = vec![&request.target];
            texts.extend(request.headers.iter().map(|header| &header.value));
            for part in request.body.iter().flat_map(|body| &body.parts) {
                texts.push(match part {
                    BodyPart::Text(text) => text,
                    BodyPart::File(file) => &file.path,
                });
            }
            texts.extend(request.output.as_ref().map(|output| &output.path));
            let scripts = request.pre_request_scripts.iter();
            for script in scripts.chain(&request.response_handlers) {
                if let ScriptContent::File(path) = &script.content {
                    texts.push(path);
                }
            }
            look_at(texts, request.request_line.start);
        }
        for run in &file.parsed.runs {
            let texts = run.overrides.iter().map(|variable| &variable.value);
            look_at(texts.collect(), run.range.start);
        }
        if !problems.is_empty() {
            let scripts = script_texts(file);
            problems.retain(|problem| {
                let name = variable_name(&problem.expression);
                !scripts.iter().any(|script| is_quoted_in(script, &name))
            });
        }
        problems.sort_by_key(|problem| problem.place.range.start);
        Ok(Inspection {
            problems,
            variables: self.known_variables(&inspected, run)?,
        })
    }

    /// The value of `expression`, which is written at the offset `position` of the file. It blocks.
    pub fn describe_variable(
        &self,
        run: &RunRequest,
        position: usize,
        expression: &str,
    ) -> Result<DescribedVariable, HttpError> {
        let inspected = self.open_for_inspection(run)?;
        let requests = &inspected.file.parsed.requests;
        // The variables above the request count, not those between its line and the place.
        let position = requests
            .iter()
            .rfind(|request| request.range.contains(&position) || request.range.end == position)
            .map_or(position, |request| request.request_line.start);
        let scopes = self.scopes_at(&inspected, position);
        let name = variable_name(expression);
        let source = if parse_dynamic(expression).is_some() {
            Some(VariableSource::Dynamic)
        } else {
            self.known_variables(&inspected, run)?
                .into_iter()
                .find(|variable| variable.name == name)
                .map(|variable| variable.source)
        };
        let mut resolver = Resolver::new(&scopes, &inspected.context, 0);
        let text = SourceText::new(&format!("{{{{{expression}}}}}"), 0);
        let rendered = resolver.render(&text, &inspected.file.path);
        let needs_token = !resolver.tokens.is_empty();
        let problem = match resolver.finish() {
            Err(HttpError::Variables(problems)) => {
                problems.into_iter().next().map(|problem| problem.message)
            }
            // Lists of different lengths are the matter of the request, not of the variable.
            Err(_) | Ok(_) => None,
        };
        let is_private = needs_token
            || rendered.is_private
            || self.mask(&inspected.environment).contains(&rendered.text);
        Ok(DescribedVariable {
            name,
            value: (problem.is_none() && !is_private).then_some(rendered.text),
            problem,
            source,
        })
    }

    fn open_for_inspection(&self, run: &RunRequest) -> Result<Inspected, HttpError> {
        if !run.is_trusted {
            return Err(HttpError::NotTrusted);
        }
        let file = match &run.text {
            Some(text) => LoadedFile {
                path: run.file.clone(),
                text: text.clone(),
                parsed: parse(text),
            },
            None => LoadedFile::read(&run.file)?,
        };
        let environment =
            load_environment(&run.file, &self.project_root, run.environment.as_deref())?;
        Ok(Inspected {
            file,
            environment: Arc::new(environment),
            context: ResolveContext {
                project_root: self.project_root.clone(),
                history_folder: history_folder(&self.project_root),
                tokens: HashMap::new(),
            },
        })
    }

    fn scopes_at(&self, inspected: &Inspected, position: usize) -> Scopes {
        let file = &inspected.file;
        Scopes {
            environment: inspected.environment.clone(),
            globals: self.globals(),
            file: FileVariables::new(file.path.clone(), &file.parsed.variables, position),
            ..Scopes::default()
        }
    }

    /// In the order in which a name is looked up, so that each name is there once.
    fn known_variables(
        &self,
        inspected: &Inspected,
        run: &RunRequest,
    ) -> Result<Vec<KnownVariable>, HttpError> {
        let environment = &inspected.environment;
        let files = variable_files(&run.file, &self.project_root, run.environment.as_deref())?;
        let mask = self.mask(environment);
        let mut variables: Vec<KnownVariable> = Vec::new();
        let shown = |value: &Value| {
            let text = value_text(value);
            (!mask.contains(&text)).then_some(text)
        };
        for (name, value) in &environment.variables {
            if CONFIGURATION.contains(&name.as_str()) {
                continue;
            }
            let Some(file) = files.iter().find(|file| file.names.contains(name)) else {
                continue;
            };
            let is_private = environment.private_names.contains(name);
            variables.push(KnownVariable {
                name: name.clone(),
                value: if is_private { None } else { shown(value) },
                source: VariableSource::Environment {
                    path: file.path.clone(),
                    environment: file.environment.clone(),
                },
            });
        }
        let is_known = |variables: &[KnownVariable], name: &str| {
            variables.iter().any(|variable| variable.name == name)
        };
        for (name, value) in &self.globals().variables {
            if !is_known(&variables, name) {
                variables.push(KnownVariable {
                    name: name.clone(),
                    value: shown(value),
                    source: VariableSource::Global,
                });
            }
        }
        for variable in &inspected.file.parsed.variables {
            let name = &variable.name.value;
            if !is_known(&variables, name) {
                let text = variable.value.as_str().to_string();
                variables.push(KnownVariable {
                    name: name.clone(),
                    value: (!mask.contains(&text)).then_some(text),
                    source: VariableSource::File(variable.range.clone()),
                });
            }
        }
        Ok(variables)
    }
}

fn variable_name(expression: &str) -> String {
    match JsonPath::parse(expression) {
        Ok(path) => path.variable,
        Err(_) => expression.to_string(),
    }
}

fn is_quoted_in(script: &str, name: &str) -> bool {
    ['"', '\'', '`']
        .iter()
        .any(|quote| script.contains(&format!("{quote}{name}{quote}")))
}

/// The scripts of the file and the script files that it names.
fn script_texts(file: &LoadedFile) -> Vec<String> {
    let requests = file.parsed.requests.iter();
    let scripts: Vec<&Script> = requests
        .flat_map(|request| {
            let before = request.pre_request_scripts.iter();
            before.chain(&request.response_handlers)
        })
        .collect();
    scripts
        .into_iter()
        .filter_map(|script| match &script.content {
            ScriptContent::Inline(code) => Some(code.as_str().to_string()),
            ScriptContent::File(path) => {
                read_script(&paths::resolve(file.directory(), path.as_str()))
            }
        })
        .collect()
}

fn read_script(path: &Path) -> Option<String> {
    let length = std::fs::metadata(path).ok()?.len();
    if length > MAXIMUM_SCRIPT {
        return None;
    }
    std::fs::read_to_string(path).ok()
}
