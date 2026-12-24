//! "Generate request in HTTP Client" behind Alt+Enter: on an address in any file, and in an
//! OpenAPI description.

use crate::{new_request, openapi};
use anyhow::Result;
use editor::{CodeActionProvider, Editor};
use gpui::{App, Entity, Task, WeakEntity, Window};
use language::{Anchor, Buffer, LanguageServerId, Point, TextBufferSnapshot, ToPoint as _};
use project::{CodeAction, LspAction, ProjectTransaction};
use std::{ops::Range, rc::Rc, sync::Arc};
use util::ResultExt as _;
use workspace::Workspace;

const URL_COMMAND: &str = "feather_http.generate_request";
const OPENAPI_COMMAND: &str = "feather_http.generate_from_openapi";
pub const TITLE: &str = "Generate request in HTTP Client";
/// An actions server of no language server.
const ACTIONS_SERVER: LanguageServerId = LanguageServerId(usize::MAX - 13);
/// A longer line is data, not code with an address at the cursor.
const LONGEST_LINE: u32 = 4096;
/// The key that says what a file is stands near its start.
const PROBED_LINES: u32 = 400;

pub fn offer_in(editor: &mut Editor, workspace: WeakEntity<Workspace>) {
    editor.add_code_action_provider(Rc::new(GenerateRequests { workspace }));
}

/// Whether the name of a file is one that an API description can have.
pub fn can_be_description(buffer: &Buffer) -> bool {
    let extension = extension_of(buffer);
    matches!(extension.as_str(), "json" | "yaml" | "yml")
}

fn extension_of(buffer: &Buffer) -> String {
    buffer
        .file()
        .and_then(|file| file.path().extension().map(str::to_ascii_lowercase))
        .unwrap_or_default()
}

/// The part of a file that says whether it describes an API.
pub fn start_of(buffer: &TextBufferSnapshot) -> String {
    let last = buffer.max_point().row.min(PROBED_LINES);
    buffer
        .text_for_range(Point::new(0, 0)..Point::new(last, buffer.line_len(last)))
        .take(64)
        .collect()
}

struct GenerateRequests {
    workspace: WeakEntity<Workspace>,
}

/// The `http` or `https` address around a column of a line.
pub fn url_at(line: &str, column: usize) -> Option<&str> {
    let mut from = 0;
    while let Some(found) = line.get(from..)?.find("http") {
        let start = from + found;
        let rest = line.get(start..)?;
        from = start + 4;
        if !rest.starts_with("http://") && !rest.starts_with("https://") {
            continue;
        }
        let length = rest
            .find(|character: char| {
                character.is_whitespace()
                    || character.is_control()
                    || matches!(character, '"' | '\'' | '`' | '<' | '>' | '\\' | '|')
            })
            .unwrap_or(rest.len());
        let mut url = rest.get(..length)?;
        // A bracket that closes what was opened before the address is not part of it.
        loop {
            let shorter = url.strip_suffix(['.', ',', ';', ':']).or_else(|| {
                [('(', ')'), ('[', ']'), ('{', '}')]
                    .into_iter()
                    .find_map(|(open, close)| {
                        let shorter = url.strip_suffix(close)?;
                        (url.matches(close).count() > url.matches(open).count()).then_some(shorter)
                    })
            });
            match shorter {
                Some(shorter) => url = shorter,
                None => break,
            }
        }
        let is_complete = url
            .split_once("://")
            .is_some_and(|(_, host)| !host.is_empty());
        if is_complete && column >= start && column <= start + url.len() {
            return Some(url);
        }
    }
    None
}

/// The request for an address out of a file. Braces that would read variables of the project are
/// written out as their codes, because the address may come from somebody else.
pub fn request_for(url: &str) -> String {
    format!(
        "GET {}",
        url.replace("{{", "%7B%7B").replace("}}", "%7D%7D")
    )
}

impl CodeActionProvider for GenerateRequests {
    fn id(&self) -> Arc<str> {
        "feather_http".into()
    }

    fn code_actions(
        &self,
        buffer: &Entity<Buffer>,
        range: Range<Anchor>,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<CodeAction>>> {
        let buffer = buffer.read(cx);
        let extension = extension_of(buffer);
        let mut actions = Vec::new();
        let mut add = |command: &str, title: &str, arguments: Vec<serde_json::Value>| {
            actions.push(CodeAction {
                server_id: ACTIONS_SERVER,
                range: range.clone(),
                lsp_action: LspAction::Command(lsp::Command {
                    title: title.to_string(),
                    command: command.to_string(),
                    arguments: Some(arguments),
                }),
                resolved: true,
            });
        };
        if !matches!(extension.as_str(), "http" | "rest") {
            let point = range.start.to_point(buffer);
            if buffer.line_len(point.row) <= LONGEST_LINE {
                let line: String = buffer
                    .text_for_range(
                        Point::new(point.row, 0)..Point::new(point.row, buffer.line_len(point.row)),
                    )
                    .collect();
                if let Some(url) = url_at(&line, point.column as usize) {
                    add(URL_COMMAND, TITLE, vec![url.into()]);
                }
            }
            if can_be_description(buffer) && openapi::is_description(&start_of(buffer)) {
                add(
                    OPENAPI_COMMAND,
                    "Generate request in HTTP Client from this API description…",
                    vec![point.row.into()],
                );
            }
        }
        Task::ready(Ok(actions))
    }

    fn apply_code_action(
        &self,
        buffer: Entity<Buffer>,
        action: CodeAction,
        _: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<ProjectTransaction>> {
        let LspAction::Command(command) = action.lsp_action else {
            return Task::ready(Ok(ProjectTransaction::default()));
        };
        let workspace = self.workspace.clone();
        let argument = command
            .arguments
            .and_then(|arguments| arguments.into_iter().next());
        let description =
            (command.command == OPENAPI_COMMAND).then(|| buffer.read(cx).text_snapshot());
        // The editor is being updated, and so may its workspace be.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| match description {
                    Some(description) => {
                        let row = argument.and_then(|row| row.as_u64()).unwrap_or_default();
                        openapi::choose_endpoint(workspace, description, row as u32, window, cx);
                    }
                    None => {
                        if let Some(url) = argument.as_ref().and_then(|url| url.as_str()) {
                            new_request::append_generated(workspace, request_for(url), window, cx);
                        }
                    }
                })
                .log_err();
        });
        Task::ready(Ok(ProjectTransaction::default()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_found_at_the_cursor() {
        let line = r#"let a = fetch("https://example.test/a?x={1}&y=(2)."); // (http://b.test)"#;
        let first = line.find("https").unwrap();
        assert_eq!(
            url_at(line, first + 3),
            Some("https://example.test/a?x={1}&y=(2)")
        );
        assert_eq!(url_at(line, line.len() - 3), Some("http://b.test"));
        assert_eq!(url_at(line, 2), None);
        assert_eq!(url_at("see http://", 6), None);
        assert_eq!(url_at("httpd https:x", 1), None);
        assert_eq!(url_at("ü https://ä.test/ü.", 8), Some("https://ä.test/ü"));
    }

    #[test]
    fn an_address_can_not_read_variables() {
        assert_eq!(
            request_for("https://example.test/{{$env.SECRET}}/{id}"),
            "GET https://example.test/%7B%7B$env.SECRET%7D%7D/{id}"
        );
    }
}
