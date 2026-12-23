//! The run icons beside the operations of an OpenAPI or Swagger file. One makes the request in the
//! HTTP client, as Alt+Enter does; nothing is sent.

use crate::{
    generate, new_request,
    openapi::{self, Description, METHODS},
    show_notice,
    store::HttpStore,
};
use editor::{Addon, Editor, RunMark, RunMarkState};
use gpui::{
    App, AppContext as _, Context, Entity, SharedString, Subscription, Task, TaskExt as _,
    WeakEntity, Window,
};
use language::{Anchor, Buffer, BufferEvent, BufferSnapshot};
use multi_buffer::MultiBuffer;
use std::{rc::Rc, time::Duration};
use util::ResultExt as _;
use workspace::Workspace;

/// Late enough that typing stays smooth.
const SCAN_DELAY: Duration = Duration::from_millis(300);
/// The editor looks at each mark for every picture it draws.
const MOST_MARKS: usize = 3000;

/// An operation of a description, and the byte at which its method stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operation {
    pub method: &'static str,
    pub path: String,
    pub offset: usize,
}

/// Finds the operations of a description without reading the rest of it. What is written in an
/// unusual way, such as a path on one line in YAML, is left out.
pub fn operations(text: &str) -> Vec<Operation> {
    let start = text
        .trim_start_matches('\u{feff}')
        .trim_start_matches(char::is_whitespace);
    let mut operations = if start.starts_with('{') {
        json_operations(text)
    } else {
        yaml_operations(text)
    };
    operations.truncate(MOST_MARKS);
    operations
}

fn method_named(key: &str) -> Option<&'static str> {
    METHODS.into_iter().find(|method| *method == key)
}

fn json_operations(text: &str) -> Vec<Operation> {
    enum Container {
        /// With the key whose value is being read.
        Object(Option<String>),
        Array,
    }
    let bytes = text.as_bytes();
    let mut operations = Vec::new();
    let mut containers: Vec<Container> = Vec::new();
    // From the quote at its start to behind the one at its end.
    let mut string = None;
    let mut index = 0;
    while let Some(byte) = bytes.get(index) {
        match byte {
            b'"' => {
                let mut end = index + 1;
                while let Some(byte) = bytes.get(end) {
                    match byte {
                        b'"' => break,
                        b'\\' => end += 2,
                        _ => end += 1,
                    }
                }
                string = Some(index..end + 1);
                index = end;
            }
            b':' => {
                let key = string
                    .take()
                    .and_then(|range| Some((range.start, json_string(text.get(range)?)?)));
                if let [
                    Container::Object(Some(section)),
                    Container::Object(Some(path)),
                    Container::Object(_),
                ] = containers.as_slice()
                    && section == "paths"
                    && let Some((offset, name)) = &key
                    && let Some(method) = method_named(name)
                {
                    operations.push(Operation {
                        method,
                        path: path.clone(),
                        offset: *offset,
                    });
                }
                if let Some(Container::Object(current)) = containers.last_mut() {
                    *current = key.map(|(_, name)| name);
                }
            }
            b'{' => containers.push(Container::Object(None)),
            b'[' => containers.push(Container::Array),
            b'}' | b']' => {
                containers.pop();
            }
            _ => {}
        }
        index += 1;
    }
    operations
}

fn json_string(quoted: &str) -> Option<String> {
    if quoted.contains('\\') {
        return serde_json::from_str(quoted).ok();
    }
    Some(quoted.strip_prefix('"')?.strip_suffix('"')?.to_string())
}

fn yaml_operations(text: &str) -> Vec<Operation> {
    let mut operations = Vec::new();
    let mut is_in_paths = false;
    let mut path_indent = None;
    let mut method_indent = None;
    let mut path = None;
    let mut line_start = 0;
    for line in text.split_inclusive('\n') {
        let offset = line_start;
        line_start += line.len();
        let line = line.trim_end();
        let content = line.trim_start_matches([' ', '\u{feff}']);
        if content.is_empty() || content.starts_with('#') {
            continue;
        }
        let indent = line.len() - content.len();
        if offset == 0 || indent == 0 {
            is_in_paths = yaml_key(content).as_deref() == Some("paths");
            path_indent = None;
            path = None;
            continue;
        }
        if !is_in_paths {
            continue;
        }
        if indent <= *path_indent.get_or_insert(indent) {
            path = yaml_key(content);
            method_indent = None;
            continue;
        }
        let Some(path) = &path else {
            continue;
        };
        // What stands deeper belongs to an operation, or is a text of several lines.
        if indent == *method_indent.get_or_insert(indent)
            && let Some(method) = yaml_key(content).and_then(|key| method_named(&key))
        {
            operations.push(Operation {
                method,
                path: path.clone(),
                offset: offset + indent,
            });
        }
    }
    operations
}

/// The key at the start of a line.
fn yaml_key(content: &str) -> Option<String> {
    let is_end = |rest: &str| {
        rest.trim_start()
            .strip_prefix(':')
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
    };
    if let Some(rest) = content.strip_prefix('\'') {
        let (key, rest) = rest.split_once('\'')?;
        return is_end(rest).then(|| key.to_string());
    }
    if let Some(rest) = content.strip_prefix('"') {
        let (key, rest) = rest.split_once('"')?;
        return (is_end(rest) && !key.contains('\\')).then(|| key.to_string());
    }
    let end = content
        .match_indices(':')
        .find(|(index, _)| {
            content
                .get(index + 1..)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
        })
        .map(|(index, _)| index)?;
    Some(content.get(..end)?.trim_end().to_string())
}

struct Mark {
    method: &'static str,
    path: SharedString,
    label: SharedString,
    position: Anchor,
}

/// The marks of one editor.
pub struct OpenApiMarks {
    buffer: WeakEntity<Buffer>,
    editor: WeakEntity<Editor>,
    workspace: WeakEntity<Workspace>,
    marks: Vec<Mark>,
    scan: Task<()>,
    _subscription: Subscription,
}

pub struct OpenApiAddon {
    marks: Entity<OpenApiMarks>,
    multi_buffer: WeakEntity<MultiBuffer>,
}

impl Addon for OpenApiAddon {
    fn run_marks(&self, cx: &App) -> Vec<RunMark> {
        let marks = self.marks.read(cx);
        if marks.marks.is_empty() {
            return Vec::new();
        }
        let Some(multi_buffer) = self.multi_buffer.upgrade() else {
            return Vec::new();
        };
        let snapshot = multi_buffer.read(cx).snapshot(cx);
        marks
            .marks
            .iter()
            .filter_map(|mark| {
                let method = mark.method;
                let path = mark.path.clone();
                let buffer = marks.buffer.clone();
                let workspace = marks.workspace.clone();
                Some(RunMark {
                    position: snapshot.anchor_in_excerpt(mark.position)?,
                    state: RunMarkState::Ready,
                    label: mark.label.clone(),
                    on_click: Rc::new(move |window, cx| {
                        let path = path.clone();
                        let buffer = buffer.clone();
                        let workspace = workspace.clone();
                        window.defer(cx, move |window, cx| {
                            if let Some(buffer) = buffer.upgrade() {
                                make_request(&buffer, method, path, &workspace, window, cx);
                            }
                        });
                    }),
                })
            })
            .collect()
    }

    fn to_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Gives the editor of a JSON or YAML file its marks. Other files are not looked at.
pub fn attach(editor: &mut Editor, cx: &mut Context<Editor>) {
    if !editor.mode().is_full() || editor.addon::<OpenApiAddon>().is_some() {
        return;
    }
    let workspace = editor
        .project()
        .and_then(|project| HttpStore::existing(project, cx))
        .filter(|store| store.read(cx).is_supported(cx))
        .map(|store| store.read(cx).workspace().clone());
    let multi_buffer = editor.buffer().clone();
    let (Some(workspace), Some(buffer)) = (workspace, multi_buffer.read(cx).as_singleton()) else {
        return;
    };
    if !generate::can_be_description(buffer.read(cx)) {
        return;
    }
    let editor_handle = cx.weak_entity();
    let marks = cx.new(|cx| {
        let mut marks = OpenApiMarks {
            buffer: buffer.downgrade(),
            editor: editor_handle,
            workspace,
            marks: Vec::new(),
            scan: Task::ready(()),
            _subscription: cx.subscribe(&buffer, |this: &mut OpenApiMarks, _, event, cx| {
                if matches!(event, BufferEvent::Edited { .. } | BufferEvent::Reloaded) {
                    this.scan(SCAN_DELAY, cx);
                }
            }),
        };
        marks.scan(Duration::ZERO, cx);
        marks
    });
    editor.register_addon(OpenApiAddon {
        marks,
        multi_buffer: multi_buffer.downgrade(),
    });
}

impl OpenApiMarks {
    fn scan(&mut self, delay: Duration, cx: &mut Context<Self>) {
        self.scan = cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            // The file was closed when one of these fails.
            let snapshot = this.read_with(cx, |this, cx| {
                Some(this.buffer.upgrade()?.read(cx).snapshot())
            });
            let Some(snapshot) = snapshot.ok().flatten() else {
                return;
            };
            let marks = cx
                .background_spawn(async move { marks_of(&snapshot) })
                .await;
            this.update(cx, |this, cx| {
                if marks.is_empty() && this.marks.is_empty() {
                    return;
                }
                this.marks = marks;
                this.editor.update(cx, |_, cx| cx.notify()).ok();
            })
            .ok();
        });
    }
}

fn marks_of(snapshot: &BufferSnapshot) -> Vec<Mark> {
    if snapshot.len() > openapi::LONGEST_DESCRIPTION
        || !openapi::is_description(&generate::start_of(snapshot))
    {
        return Vec::new();
    }
    let mut last_row = None;
    operations(&snapshot.text())
        .into_iter()
        .filter(|operation| {
            // A row has room for one icon, and a file without line breaks has a single row.
            let row = Some(snapshot.offset_to_point(operation.offset).row);
            std::mem::replace(&mut last_row, row) != row
        })
        .map(|operation| Mark {
            method: operation.method,
            label: format!(
                "{}: {} {}",
                generate::TITLE,
                operation.method.to_ascii_uppercase(),
                openapi::one_line(&operation.path)
            )
            .into(),
            path: operation.path.into(),
            position: snapshot.anchor_after(operation.offset),
        })
        .collect()
}

/// Reads the description away from the window and writes the request of one operation.
fn make_request(
    buffer: &Entity<Buffer>,
    method: &'static str,
    path: SharedString,
    workspace: &WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let snapshot = buffer.read(cx).snapshot();
    let request = cx.background_spawn(async move {
        let description = Description::parse(&snapshot.text())?;
        description
            .endpoints()
            .into_iter()
            .find(|endpoint| endpoint.method == method && endpoint.path == path.as_ref())
            .map(|endpoint| description.request(&endpoint))
            .ok_or_else(|| "This operation is not in the API description anymore.".to_string())
    });
    workspace
        .update(cx, |_, cx| {
            cx.spawn_in(window, async move |workspace, cx| {
                let request = request.await;
                workspace.update_in(cx, |workspace, window, cx| match request {
                    Ok(request) => new_request::append_generated(workspace, request, window, cx),
                    Err(error) => show_notice(workspace, error, cx),
                })
            })
            .detach_and_log_err(cx);
        })
        .log_err();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<(String, &str)> {
        operations(text)
            .into_iter()
            .map(|operation| {
                let rest = &text[operation.offset..];
                (
                    format!("{} {}", operation.method, operation.path),
                    rest.lines().next().unwrap().trim_end(),
                )
            })
            .collect()
    }

    #[test]
    fn the_operations_of_yaml_are_found_where_they_stand() {
        let text = "openapi: 3.0.0\r\ninfo:\r\n  get: no\r\npaths:\r\n  # a comment\r\n  \"/pets\":\r\n    summary: |\r\n      get: not this\r\n    get:\r\n      responses:\r\n        get: nor this\r\n    parameters: []\r\n    post: {}\r\n  '/pets/{id}:cancel':\r\n    delete:\r\n      x: 1\r\n  /ä/{id}:stop:\r\n      patch: {}\r\ncomponents:\r\n  /pets:\r\n    get: {}\r\n";
        assert_eq!(
            found(text),
            [
                ("get /pets".to_string(), "get:"),
                ("post /pets".to_string(), "post: {}"),
                ("delete /pets/{id}:cancel".to_string(), "delete:"),
                ("patch /ä/{id}:stop".to_string(), "patch: {}"),
            ]
        );
    }

    #[test]
    fn the_operations_of_json_are_found_where_they_stand() {
        let text = r#"{
  "swagger": "2.0", "tags": [{"get": {}}],
  "paths": {
    "/a\/\"b\"": {
      "parameters": [{"get": {"get": 1}}],
      "get": {"summary": "a } \" brace", "post": {}},
      "put": {}
    },
    "/c": {"post": {}}
  },
  "x-paths": {"/d": {"get": {}}}
}"#;
        assert_eq!(
            found(text)
                .into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>(),
            ["get /a/\"b\"", "put /a/\"b\"", "post /c"]
        );
        assert!(found(text)[0].1.starts_with("\"get\": {\"summary\""));
    }

    #[test]
    fn a_broken_file_is_no_problem() {
        for text in [
            "",
            "{",
            "{\"paths\": {\"/a\": {\"get\"",
            "{\"paths\": {\"/a\\",
            "}}}:::",
            "paths:\n\t/a:\n  get",
            "paths:",
        ] {
            assert!(operations(text).is_empty(), "{text:?}");
        }
        let many = format!(
            "paths:\n{}",
            (0..MOST_MARKS + 5)
                .map(|index| format!("  /{index}:\n    get: {{}}\n"))
                .collect::<String>()
        );
        assert_eq!(operations(&many).len(), MOST_MARKS);
    }
}
