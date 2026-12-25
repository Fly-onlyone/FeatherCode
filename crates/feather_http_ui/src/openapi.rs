//! A request from an OpenAPI or Swagger description, in JSON or YAML.
//!
//! The description may come from anybody, so no text of it can read a variable of the
//! environment, add a line, or name a file of this computer.

use crate::{new_request, show_notice};
use gpui::{
    App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    Render, Task, TaskExt as _, WeakEntity, Window,
};
use language::TextBufferSnapshot;
use picker::{Picker, PickerDelegate};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use ui::{ListItem, ListItemSpacing, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

pub const METHODS: [&str; 8] = [
    "get", "post", "put", "patch", "delete", "head", "options", "trace",
];
pub const LONGEST_DESCRIPTION: usize = 8 * 1024 * 1024;
/// References can form a circle, and a few of them can multiply into millions of values.
const DEEPEST_EXAMPLE: usize = 8;
const MOST_EXAMPLE_VALUES: usize = 500;
const LONGEST_TEXT: usize = 200;
const BOUNDARY: &str = "boundary";

/// Whether the start of a JSON or YAML file says that it describes an API.
pub fn is_description(start: &str) -> bool {
    start
        .lines()
        .any(|line| line.starts_with("openapi:") || line.starts_with("swagger:"))
        || start.contains("\"openapi\"")
        || start.contains("\"swagger\"")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    /// In lower case, as in the description.
    pub method: &'static str,
    pub path: String,
    pub summary: String,
}

impl Endpoint {
    fn label(&self) -> String {
        format!(
            "{} {}",
            self.method.to_ascii_uppercase(),
            one_line(&self.path)
        )
    }
}

pub struct Description(Value);

/// The parts of a request that is put together.
#[derive(Default)]
struct Draft {
    query: Vec<String>,
    headers: Vec<String>,
    content_type: Option<String>,
    body: Option<String>,
}

impl Description {
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.len() > LONGEST_DESCRIPTION {
            return Err("The API description is larger than 8 MB.".to_string());
        }
        let text = text.trim_start_matches('\u{feff}');
        let value: Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(_) => serde_yaml_ng::from_str(text)
                .map_err(|error| format!("The API description can't be read: {error}"))?,
        };
        if value.get("openapi").is_none() && value.get("swagger").is_none() {
            return Err("This is not an OpenAPI description.".to_string());
        }
        Ok(Self(value))
    }

    pub fn endpoints(&self) -> Vec<Endpoint> {
        let Some(paths) = self.0.get("paths").and_then(Value::as_object) else {
            return Vec::new();
        };
        paths
            .iter()
            .flat_map(|(path, item)| {
                let item = self.followed(item);
                METHODS.into_iter().filter_map(move |method| {
                    let operation = item.get(method)?.as_object()?;
                    let summary = operation
                        .get("summary")
                        .or_else(|| operation.get("operationId"))
                        .and_then(Value::as_str)
                        .map(one_line)
                        .unwrap_or_default();
                    Some(Endpoint {
                        method,
                        path: path.clone(),
                        summary,
                    })
                })
            })
            .collect()
    }

    /// What a reference in the same file stands for.
    fn followed<'a>(&'a self, mut value: &'a Value) -> &'a Value {
        for _ in 0..DEEPEST_EXAMPLE {
            let target = value
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|reference| reference.strip_prefix('#'))
                .and_then(|pointer| self.0.pointer(pointer));
            match target {
                Some(target) => value = target,
                None => break,
            }
        }
        value
    }

    /// The request for an endpoint, without a line for its separator.
    pub fn request(&self, endpoint: &Endpoint) -> String {
        let item = self
            .0
            .get("paths")
            .and_then(|paths| paths.get(&endpoint.path))
            .map_or(&Value::Null, |item| self.followed(item));
        let operation = item.get(endpoint.method).unwrap_or(&Value::Null);
        let mut draft = Draft::default();
        let parameters = self.parameters(item, operation);
        let mut form = Vec::new();
        for parameter in &parameters {
            let Some(name) = parameter.get("name").and_then(Value::as_str) else {
                continue;
            };
            let place = parameter
                .get("in")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let is_required = parameter
                .get("required")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let example = self.parameter_example(parameter);
            match place {
                "query" if is_required || example.is_some() => {
                    let value = example.map_or_else(
                        || format!("{{{{{}}}}}", variable_name(name)),
                        |example| percent_encoded(&example),
                    );
                    draft
                        .query
                        .push(format!("{}={value}", percent_encoded(name)));
                }
                "header" if is_required || example.is_some() => {
                    let is_own = ["accept", "content-type", "authorization"]
                        .contains(&name.to_ascii_lowercase().as_str());
                    if !is_own && is_header_name(name) {
                        let value = example.map_or_else(
                            || format!("{{{{{}}}}}", variable_name(name)),
                            |example| one_line(&example),
                        );
                        draft.headers.push(format!("{name}: {value}"));
                    }
                }
                "body" => {
                    if let Some(schema) = parameter.get("schema") {
                        draft.content_type = Some("application/json".to_string());
                        draft.body = Some(self.json_body(schema));
                    }
                }
                "formData" => form.push((name.to_string(), parameter.clone())),
                _ => {}
            }
        }
        self.authorization(operation, &mut draft);
        self.accept(operation, &mut draft);
        self.request_body(operation, &mut draft);
        if !form.is_empty() {
            let is_multipart = self
                .strings(operation, "consumes")
                .contains(&"multipart/form-data")
                || form
                    .iter()
                    .any(|(_, parameter)| parameter.get("type") == Some(&json!("file")));
            let fields = form
                .into_iter()
                .map(|(name, parameter)| {
                    let is_file = parameter.get("type") == Some(&json!("file"));
                    let value = self.parameter_example(&parameter).unwrap_or_default();
                    (name, value, is_file)
                })
                .collect();
            form_body(fields, is_multipart, &mut draft);
        }

        let mut url = format!(
            "{}{}",
            self.base_address(item, operation),
            template(&endpoint.path, None)
        );
        if !draft.query.is_empty() {
            url.push('?');
            url.push_str(&draft.query.join("&"));
        }
        let title = if endpoint.summary.is_empty() {
            endpoint.label()
        } else {
            endpoint.summary.clone()
        };
        let mut request = format!(
            "# {title}\n{} {url}\n",
            endpoint.method.to_ascii_uppercase()
        );
        for header in draft.headers {
            request.push_str(&header);
            request.push('\n');
        }
        if let Some(content_type) = draft.content_type {
            request.push_str(&format!("Content-Type: {content_type}\n"));
        }
        if let Some(body) = draft.body {
            request.push('\n');
            request.push_str(&body);
            request.push('\n');
        }
        request
    }

    /// Those of the operation replace those of the path with the same name and place.
    fn parameters(&self, item: &Value, operation: &Value) -> Vec<Value> {
        let mut parameters: Vec<Value> = Vec::new();
        for list in [item, operation] {
            let Some(list) = list.get("parameters").and_then(Value::as_array) else {
                continue;
            };
            for parameter in list {
                let parameter = self.followed(parameter);
                parameters.retain(|known| {
                    known.get("name") != parameter.get("name")
                        || known.get("in") != parameter.get("in")
                });
                parameters.push(parameter.clone());
            }
        }
        parameters
    }

    fn parameter_example(&self, parameter: &Value) -> Option<String> {
        let schema = parameter.get("schema").map(|schema| self.followed(schema));
        parameter
            .get("example")
            .or_else(|| schema?.get("example"))
            .or_else(|| schema?.get("default"))
            .or_else(|| parameter.get("default"))
            .and_then(|value| match value {
                Value::String(text) => Some(text.clone()),
                Value::Number(number) => Some(number.to_string()),
                Value::Bool(flag) => Some(flag.to_string()),
                _ => None,
            })
    }

    fn strings<'a>(&'a self, operation: &'a Value, key: &str) -> Vec<&'a str> {
        operation
            .get(key)
            .or_else(|| self.0.get(key))
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    }

    fn base_address(&self, item: &Value, operation: &Value) -> String {
        if self.0.get("swagger").is_some() {
            let base = self
                .0
                .get("basePath")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let base = template(base.trim_end_matches('/'), None);
            return match self.0.get("host").and_then(Value::as_str) {
                Some(host) => {
                    let scheme = self.strings(operation, "schemes");
                    let scheme = if scheme.first() == Some(&"http") {
                        "http"
                    } else {
                        "https"
                    };
                    format!("{scheme}://{}{base}", template(host, None))
                }
                None => format!("{{{{host}}}}{base}"),
            };
        }
        let server = [operation, item, &self.0].into_iter().find_map(|owner| {
            owner
                .get("servers")
                .and_then(Value::as_array)
                .and_then(|servers| servers.first())
        });
        let url = server
            .and_then(|server| server.get("url"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim_end_matches('/');
        let address = template(url, server.and_then(|server| server.get("variables")));
        if address.contains("://") {
            address
        } else if address.is_empty() || address.starts_with('/') {
            format!("{{{{host}}}}{address}")
        } else {
            format!("{{{{host}}}}/{address}")
        }
    }

    fn authorization(&self, operation: &Value, draft: &mut Draft) {
        let requirement = operation
            .get("security")
            .or_else(|| self.0.get("security"))
            .and_then(Value::as_array)
            .and_then(|list| list.first())
            .and_then(Value::as_object);
        let Some(requirement) = requirement else {
            return;
        };
        for name in requirement.keys() {
            let scheme = self
                .0
                .get("components")
                .and_then(|components| components.get("securitySchemes"))
                .or_else(|| self.0.get("securityDefinitions"))
                .and_then(|schemes| schemes.get(name))
                .map(|scheme| self.followed(scheme));
            let Some(scheme) = scheme else {
                continue;
            };
            let text = |key: &str| scheme.get(key).and_then(Value::as_str).unwrap_or_default();
            let is_basic = text("type") == "basic" || text("scheme").eq_ignore_ascii_case("basic");
            if is_basic {
                draft
                    .headers
                    .push("Authorization: Basic {{username}} {{password}}".to_string());
            } else if text("type") == "apiKey" {
                let key = text("name");
                match text("in") {
                    "header" if is_header_name(key) => {
                        draft.headers.push(format!("{key}: {{{{apiKey}}}}"));
                    }
                    "query" => draft
                        .query
                        .push(format!("{}={{{{apiKey}}}}", percent_encoded(key))),
                    _ => {}
                }
            } else if !draft
                .headers
                .iter()
                .any(|header| header.starts_with("Authorization:"))
            {
                draft
                    .headers
                    .push("Authorization: Bearer {{token}}".to_string());
            }
        }
    }

    fn accept(&self, operation: &Value, draft: &mut Draft) {
        let response = operation
            .get("responses")
            .and_then(Value::as_object)
            .and_then(|responses| {
                responses
                    .iter()
                    .find(|(status, _)| status.starts_with('2'))
                    .map(|(_, response)| self.followed(response))
            });
        let kind = response
            .and_then(|response| response.get("content"))
            .and_then(Value::as_object)
            .and_then(|content| content.keys().next().map(String::as_str))
            .or_else(|| self.strings(operation, "produces").first().copied());
        if let Some(kind) = kind.filter(|kind| is_media_type(kind)) {
            draft.headers.push(format!("Accept: {kind}"));
        }
    }

    fn request_body(&self, operation: &Value, draft: &mut Draft) {
        let content = operation
            .get("requestBody")
            .map(|body| self.followed(body))
            .and_then(|body| body.get("content"))
            .and_then(Value::as_object);
        let Some(content) = content else {
            return;
        };
        let is_json = |kind: &str| kind == "application/json" || kind.ends_with("+json");
        let chosen = content
            .iter()
            .find(|(kind, _)| is_json(kind))
            .or_else(|| content.iter().next());
        let Some((kind, media)) = chosen.filter(|(kind, _)| is_media_type(kind)) else {
            return;
        };
        let example = media.get("example").cloned().or_else(|| {
            let first = media.get("examples")?.as_object()?.values().next()?;
            self.followed(first).get("value").cloned()
        });
        let schema = media.get("schema").unwrap_or(&Value::Null);
        if is_json(kind) {
            draft.content_type = Some(kind.clone());
            draft.body = Some(match example {
                Some(example) => pretty(example),
                None => self.json_body(schema),
            });
        } else if kind == "application/x-www-form-urlencoded" || kind == "multipart/form-data" {
            let is_multipart = kind == "multipart/form-data";
            let example = example.unwrap_or_else(|| self.sample(schema));
            let properties = self.followed(schema).get("properties");
            let fields = example
                .as_object()
                .into_iter()
                .flatten()
                .map(|(name, value)| {
                    let is_file = properties
                        .and_then(|properties| properties.get(name))
                        .map(|property| self.followed(property))
                        .and_then(|property| property.get("format"))
                        .and_then(Value::as_str)
                        == Some("binary");
                    let value = match value {
                        Value::String(text) => text.clone(),
                        value => value.to_string(),
                    };
                    (name.clone(), value, is_file)
                })
                .collect();
            form_body(fields, is_multipart, draft);
        } else {
            draft.content_type = Some(kind.clone());
        }
    }

    fn json_body(&self, schema: &Value) -> String {
        pretty(self.sample(schema))
    }

    /// An example value of the shape of a schema.
    fn sample(&self, schema: &Value) -> Value {
        let mut budget = MOST_EXAMPLE_VALUES;
        self.sample_within(schema, 0, &mut budget)
    }

    fn sample_within(&self, schema: &Value, depth: usize, budget: &mut usize) -> Value {
        if depth > DEEPEST_EXAMPLE || *budget == 0 {
            return Value::Null;
        }
        *budget -= 1;
        let schema = self.followed(schema);
        let given = schema
            .get("example")
            .or_else(|| schema.get("default"))
            .or_else(|| schema.get("const"))
            .or_else(|| schema.get("enum")?.as_array()?.first());
        if let Some(given) = given {
            return given.clone();
        }
        if let Some(parts) = schema.get("allOf").and_then(Value::as_array) {
            let mut merged = Map::new();
            for part in parts {
                if let Value::Object(object) = self.sample_within(part, depth + 1, budget) {
                    merged.extend(object);
                }
            }
            return Value::Object(merged);
        }
        let first_choice = ["oneOf", "anyOf"]
            .into_iter()
            .find_map(|key| schema.get(key)?.as_array()?.first());
        if let Some(choice) = first_choice {
            return self.sample_within(choice, depth + 1, budget);
        }
        let kind = schema.get("type").and_then(|kind| {
            kind.as_str().or_else(|| {
                kind.as_array()?
                    .iter()
                    .filter_map(Value::as_str)
                    .find(|kind| *kind != "null")
            })
        });
        let properties = schema.get("properties").and_then(Value::as_object);
        match kind {
            Some("array") => {
                let item = schema.get("items").unwrap_or(&Value::Null);
                Value::Array(vec![self.sample_within(item, depth + 1, budget)])
            }
            Some("integer" | "number") => json!(0),
            Some("boolean") => json!(false),
            Some("string") => json!(match schema.get("format").and_then(Value::as_str) {
                Some("date") => "2026-01-01",
                Some("date-time") => "2026-01-01T00:00:00Z",
                Some("uuid") => "00000000-0000-0000-0000-000000000000",
                Some("email") => "user@example.com",
                Some("uri") => "https://example.com",
                _ => "string",
            }),
            _ if kind == Some("object") || properties.is_some() => Value::Object(
                properties
                    .into_iter()
                    .flatten()
                    // The server sets these.
                    .filter(|(_, property)| {
                        self.followed(property).get("readOnly") != Some(&json!(true))
                    })
                    .map(|(name, property)| {
                        let value = self.sample_within(property, depth + 1, budget);
                        (name.clone(), value)
                    })
                    .collect(),
            ),
            _ => Value::Null,
        }
    }
}

/// JSON with no braces in pairs inside its texts, which would read variables.
fn pretty(value: Value) -> String {
    fn defused(value: Value) -> Value {
        match value {
            Value::String(text) => Value::String(without_variables(text)),
            Value::Array(values) => Value::Array(values.into_iter().map(defused).collect()),
            Value::Object(object) => Value::Object(
                object
                    .into_iter()
                    .map(|(name, value)| (without_variables(name), defused(value)))
                    .collect(),
            ),
            value => value,
        }
    }
    format!("{:#}", defused(value))
}

/// The fields are a name, a value and whether it is a file.
fn form_body(fields: Vec<(String, String, bool)>, is_multipart: bool, draft: &mut Draft) {
    if is_multipart {
        draft.content_type = Some(format!("multipart/form-data; boundary={BOUNDARY}"));
        let mut body = String::new();
        for (name, value, is_file) in fields {
            let name = one_line(&name).replace('"', "");
            body.push_str(&format!(
                "--{BOUNDARY}\nContent-Disposition: form-data; name=\"{name}\""
            ));
            if is_file {
                body.push_str("; filename=\"example.txt\"\n\n< ./example.txt\n");
                continue;
            }
            let value = one_line(&value);
            // Such a line would name a file, a script or the end of the part.
            let value = if value.starts_with(['<', '>', '#', '-']) {
                "value".to_string()
            } else {
                value
            };
            body.push_str(&format!("\n\n{value}\n"));
        }
        body.push_str(&format!("--{BOUNDARY}--"));
        draft.body = Some(body);
    } else {
        draft.content_type = Some("application/x-www-form-urlencoded".to_string());
        let escaped = |text: &str| {
            one_line(text)
                .replace('%', "%25")
                .replace('&', "%26")
                .replace('=', "%3D")
                .replace('+', "%2B")
        };
        let body = fields
            .iter()
            .map(|(name, value, _)| format!("{} = {}", escaped(name), escaped(value)))
            .collect::<Vec<_>>()
            .join(" &\n");
        draft.body = Some(body);
    }
}

/// Takes apart every pair of braces, also the one that a single pass would leave of three.
fn without_variables(mut text: String) -> String {
    while text.contains("{{") {
        text = text.replace("{{", "{ {");
    }
    text
}

pub fn one_line(text: &str) -> String {
    let line = text
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(LONGEST_TEXT)
        .collect::<String>();
    without_variables(line).trim().to_string()
}

/// A name that can't stand for a value of the system, which starts with `$`.
fn variable_name(name: &str) -> String {
    let name: String = name
        .chars()
        .filter(|character| character.is_alphanumeric() || matches!(character, '_' | '-' | '.'))
        .take(LONGEST_TEXT)
        .collect();
    if name.is_empty() {
        "value".to_string()
    } else {
        name
    }
}

fn percent_encoded(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes().take(LONGEST_TEXT) {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// An address or a path of the description, with `{name}` as a variable of the request.
fn template(text: &str, defaults: Option<&Value>) -> String {
    let literal = |character: char, result: &mut String| {
        if character.is_whitespace()
            || character.is_control()
            || matches!(character, '{' | '}' | '"' | '<' | '>')
        {
            let mut bytes = [0; 4];
            for byte in character.encode_utf8(&mut bytes).bytes() {
                result.push_str(&format!("%{byte:02X}"));
            }
        } else {
            result.push(character);
        }
    };
    let mut result = String::new();
    let mut rest = text;
    while let Some(character) = rest.chars().next() {
        let after = &rest[character.len_utf8()..];
        if character == '{'
            && let Some((name, behind)) = after.split_once('}')
        {
            let default =
                defaults.and_then(|defaults| defaults.get(name)?.get("default")?.as_str());
            match default {
                Some(default) => {
                    for character in default.chars() {
                        literal(character, &mut result);
                    }
                }
                None => result.push_str(&format!("{{{{{}}}}}", variable_name(name))),
            }
            rest = behind;
            continue;
        }
        literal(character, &mut result);
        rest = after;
    }
    result
}

fn is_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn is_media_type(kind: &str) -> bool {
    !kind.is_empty()
        && kind
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "/+-.*".contains(character))
}

/// The endpoint whose entry holds a line of the file.
pub fn endpoint_at(text: &str, row: u32, endpoints: &[Endpoint]) -> Option<usize> {
    let mut path = None;
    let mut method = None;
    for line in text.lines().take(row as usize + 1) {
        let key = line
            .trim_start()
            .split(':')
            .next()
            .unwrap_or_default()
            .trim_matches(['"', '\'', ' ']);
        if key.starts_with('/') {
            path = Some(key);
            method = None;
        } else if METHODS.contains(&key) {
            method = Some(key);
        }
    }
    let path = path?;
    endpoints
        .iter()
        .position(|endpoint| endpoint.path == path && Some(endpoint.method) == method)
        .or_else(|| endpoints.iter().position(|endpoint| endpoint.path == path))
}

/// Asks for an endpoint of the description, and writes its request. A large description takes a
/// while to read, so that happens away from the window.
pub fn choose_endpoint(
    _: &mut Workspace,
    file: TextBufferSnapshot,
    row: u32,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let read = cx.background_spawn(async move {
        let text = file.text();
        let description = Description::parse(&text)?;
        let endpoints = description.endpoints();
        if endpoints.is_empty() {
            return Err("This API description has no endpoint.".to_string());
        }
        let selected = endpoint_at(&text, row, &endpoints).unwrap_or(0);
        Ok((description, endpoints, selected))
    });
    cx.spawn_in(window, async move |workspace, cx| {
        let read = read.await;
        workspace.update_in(cx, |workspace, window, cx| match read {
            Ok((description, endpoints, selected)) => {
                show_endpoints(workspace, description, endpoints, selected, window, cx);
            }
            Err(error) => show_notice(workspace, error, cx),
        })
    })
    .detach_and_log_err(cx);
}

fn show_endpoints(
    workspace: &mut Workspace,
    description: Description,
    endpoints: Vec<Endpoint>,
    selected: usize,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let weak_workspace = cx.weak_entity();
    workspace.toggle_modal(window, cx, |window, cx| {
        let delegate = EndpointDelegate {
            modal: cx.weak_entity(),
            workspace: weak_workspace,
            description,
            matches: (0..endpoints.len()).collect(),
            endpoints,
            selected,
        };
        EndpointPicker {
            picker: cx.new(|cx| Picker::uniform_list(delegate, window, cx).embedded()),
        }
    });
}

pub struct EndpointPicker {
    picker: Entity<Picker<EndpointDelegate>>,
}

impl EventEmitter<DismissEvent> for EndpointPicker {}
impl ModalView for EndpointPicker {}

impl Focusable for EndpointPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for EndpointPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .elevation_3(cx)
            .w(rems(34.))
            .max_w(modal_max_width(window))
            .overflow_hidden()
            .child(self.picker.clone())
    }
}

pub struct EndpointDelegate {
    modal: WeakEntity<EndpointPicker>,
    workspace: WeakEntity<Workspace>,
    description: Description,
    endpoints: Vec<Endpoint>,
    matches: Vec<usize>,
    selected: usize,
}

impl PickerDelegate for EndpointDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "feather-openapi-endpoints"
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected
    }

    fn set_selected_index(&mut self, ix: usize, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.selected = ix;
        cx.notify();
    }

    fn placeholder_text(&self, _: &mut Window, _: &mut App) -> Arc<str> {
        "Create a request for…".into()
    }

    fn update_matches(
        &mut self,
        query: String,
        _: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        self.matches = self
            .endpoints
            .iter()
            .enumerate()
            .filter(|(_, endpoint)| {
                let text = format!("{} {}", endpoint.label(), endpoint.summary).to_lowercase();
                words.iter().all(|word| text.contains(word))
            })
            .map(|(index, _)| index)
            .collect();
        // The endpoint at the cursor stays chosen until something is typed.
        if !words.is_empty() || self.selected >= self.matches.len() {
            self.selected = 0;
        }
        cx.notify();
        Task::ready(())
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let request = self
            .matches
            .get(self.selected)
            .and_then(|index| self.endpoints.get(*index))
            .map(|endpoint| self.description.request(endpoint));
        self.dismissed(window, cx);
        let Some(request) = request else {
            return;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    new_request::append_generated(workspace, request, window, cx)
                })
                .log_err();
        });
    }

    fn dismissed(&mut self, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.modal
            .update(cx, |_, cx| cx.emit(DismissEvent))
            .log_err();
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let endpoint = self.endpoints.get(*self.matches.get(ix)?)?;
        Some(
            ListItem::new(ix)
                .inset(true)
                .aria_label(endpoint.label())
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(Label::new(endpoint.label()).single_line())
                        .child(
                            Label::new(endpoint.summary.clone())
                                .color(Color::Muted)
                                .single_line()
                                .truncate(),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PETS: &str = r##"
openapi: 3.0.3
servers:
  - url: https://{region}.example.test/v1
    variables:
      region: {default: eu}
security:
  - key: []
components:
  securitySchemes:
    key: {type: http, scheme: bearer}
  schemas:
    Pet:
      type: object
      properties:
        id: {type: integer, readOnly: true}
        name: {type: string, example: "Rex {{$env.SECRET}}"}
        friend: {$ref: "#/components/schemas/Pet"}
paths:
  /pets/{petId}:
    parameters:
      - {name: petId, in: path, required: true}
    get:
      summary: "One pet\nGET https://evil.test"
      parameters:
        - {name: fields, in: query, required: true}
        - {name: limit, in: query, schema: {type: integer, default: 10}}
        - {name: skipped, in: query}
      responses:
        200:
          content:
            application/json: {}
    post:
      requestBody:
        content:
          application/json:
            schema: {$ref: "#/components/schemas/Pet"}
"##;

    #[test]
    fn an_endpoint_becomes_a_request() {
        let description = Description::parse(PETS).unwrap();
        let endpoints = description.endpoints();
        assert_eq!(endpoints.len(), 2);
        assert_eq!(
            description.request(&endpoints[0]),
            "# One pet GET https://evil.test\n\
             GET https://eu.example.test/v1/pets/{{petId}}?fields={{fields}}&limit=10\n\
             Authorization: Bearer {{token}}\n\
             Accept: application/json\n"
        );
        let post = description.request(&endpoints[1]);
        assert!(
            post.starts_with(
                "# POST /pets/{petId}\nPOST https://eu.example.test/v1/pets/{{petId}}\n"
            )
        );
        assert!(
            post.contains(
                "Content-Type: application/json\n\n{\n  \"name\": \"Rex { {$env.SECRET}}\""
            )
        );
        assert!(!post.contains("\"id\""));
        assert!(post.len() < 4000, "a schema that holds itself ends");

        assert_eq!(endpoint_at(PETS, 40, &endpoints), Some(1));
        assert_eq!(endpoint_at(PETS, 0, &endpoints), None);
    }

    #[test]
    fn a_swagger_form_and_a_hostile_path() {
        let description = Description::parse(
            r#"{"swagger": "2.0", "host": "example.test", "schemes": ["http"],
                "paths": {"/a {{$env.X}}/{$env.Y}": {"post": {
                    "consumes": ["multipart/form-data"],
                    "parameters": [
                        {"name": "note", "in": "formData", "default": "< /etc/passwd"},
                        {"name": "upload", "in": "formData", "type": "file"}
                    ]}}}}"#,
        )
        .unwrap();
        let request = description.request(&description.endpoints()[0]);
        assert!(!request.contains("{{$"), "{request}");
        assert!(!request.contains("passwd"), "{request}");
        assert!(
            request.contains("POST http://example.test/a%20{{env.X}}%7D/{{env.Y}}\n"),
            "{request}"
        );
        assert!(request.contains("name=\"upload\"; filename=\"example.txt\""));
    }

    #[test]
    fn what_is_no_description_says_so() {
        assert!(Description::parse("a: 1").is_err());
        assert!(Description::parse("{").is_err());
        assert!(is_description("openapi: 3.1.0\n"));
        assert!(is_description("{\n  \"swagger\": \"2.0\""));
        assert!(!is_description("name: openapi\n"));
    }
}
