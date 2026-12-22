//! New request files, examples for them, and the files of the environments.

use crate::{
    curl,
    document::HttpDocument,
    run::{file_name, open_file},
    show_notice,
};
use anyhow::{Context as _, Result};
use editor::{Editor, MultiBufferOffset};
use feather_http::{LOG_FILE, PRIVATE_FILE, PUBLIC_FILE, history_folder, parse};
use fs::{CreateOptions, Fs};
use gpui::{App, Context, Entity, Focusable as _, PromptLevel, TaskExt as _, Window};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use workspace::Workspace;

const NEW_FILE: &str = "### New request\nGET https://example.com\nAccept: application/json\n";

const PUBLIC_TEMPLATE: &str = r#"{
  "dev": {
    "host": "http://localhost:8080"
  },
  "prod": {
    "host": "https://example.com"
  }
}
"#;

const PRIVATE_TEMPLATE: &str = r#"{
  "dev": {
    "token": ""
  },
  "prod": {
    "token": ""
  }
}
"#;

/// The label in the menu, and the text of the request.
pub const EXAMPLES: &[(&str, &str)] = &[
    (
        "GET Request",
        "GET https://example.com/items?limit=10\nAccept: application/json",
    ),
    (
        "POST with JSON",
        "POST https://example.com/items\nContent-Type: application/json\n\n{\n  \"name\": \"example\"\n}",
    ),
    (
        "POST with a Form",
        "POST https://example.com/form\nContent-Type: application/x-www-form-urlencoded\n\nname = example &\nnumber = 1",
    ),
    (
        "POST with a File",
        "POST https://example.com/upload\nContent-Type: multipart/form-data; boundary=boundary\n\n--boundary\nContent-Disposition: form-data; name=\"file\"; filename=\"example.txt\"\nContent-Type: text/plain\n\n< ./example.txt\n--boundary--",
    ),
    (
        "Request with a Test",
        "GET https://example.com/items\n\n> {%\n    client.test(\"The status is 200\", () => {\n        client.assert(response.status === 200, \"The status is \" + response.status);\n    });\n%}",
    ),
    (
        "Request with a Bearer Token",
        "GET https://example.com/me\nAuthorization: Bearer {{token}}",
    ),
    (
        "GraphQL Query",
        "GRAPHQL https://example.com/graphql\n\nquery Items($limit: Int) {\n  items(limit: $limit) {\n    name\n  }\n}\n\n{\n  \"limit\": 10\n}",
    ),
    (
        "WebSocket",
        "WEBSOCKET wss://example.com/socket\nContent-Type: application/json\n\n{\"hello\": \"server\"}\n=== wait-for-server\n{\"goodbye\": \"server\"}",
    ),
    (
        "gRPC Call",
        "GRPC localhost:50051/package.Service/Method\n\n{\n  \"name\": \"example\"\n}",
    ),
];

pub fn new_request(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    feather_templates::open_new_scratch(workspace, "http", NEW_FILE.to_string(), window, cx);
}

pub fn cursor_offset(editor: &Entity<Editor>, cx: &mut App) -> usize {
    editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        editor
            .selections
            .newest::<MultiBufferOffset>(&snapshot)
            .head()
            .0
    })
}

/// Puts a request behind the one at the cursor, and the cursor on its first line.
pub fn insert_request(
    document: &Entity<HttpDocument>,
    editor: &Entity<Editor>,
    request: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(buffer) = document.read(cx).buffer() else {
        return;
    };
    if editor.read(cx).read_only(cx) {
        return;
    }
    let text = buffer.read(cx).text();
    let offset = cursor_offset(editor, cx);
    let (place, mut inserted) = curl::insertion(&text, &parse(&text), offset);
    let start = place + inserted.len();
    inserted.push_str(request.trim_end());
    inserted.push('\n');
    if place < text.len() {
        inserted.push('\n');
    }
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(place..place, inserted)], None, cx);
    });
    editor.update(cx, |editor, cx| {
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([MultiBufferOffset(start)..MultiBufferOffset(start)]);
        });
        window.focus(&editor.focus_handle(cx), cx);
    });
}

pub fn show_history(
    workspace: &mut Workspace,
    root: PathBuf,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let path = history_folder(&root).join(LOG_FILE);
    let fs = workspace.project().read(cx).fs().clone();
    cx.spawn_in(window, async move |workspace, cx| {
        let exists = fs.is_file(&path).await;
        workspace.update_in(cx, |workspace, window, cx| {
            if exists {
                open_file(workspace, path, window, cx);
            } else {
                show_notice(workspace, "No request of this project was sent yet.", cx);
            }
        })
    })
    .detach_and_log_err(cx);
}

/// The file that counts for a request file, or where a new one belongs.
async fn environment_file(
    fs: &Arc<dyn Fs>,
    request_file: &Path,
    root: &Path,
    name: &str,
) -> (PathBuf, bool) {
    let directory = request_file.parent().unwrap_or(root);
    if !directory.starts_with(root) {
        let path = directory.join(name);
        let exists = fs.is_file(&path).await;
        return (path, exists);
    }
    for directory in directory
        .ancestors()
        .take_while(|directory| directory.starts_with(root))
    {
        let path = directory.join(name);
        if fs.is_file(&path).await {
            return (path, true);
        }
    }
    (root.join(name), false)
}

/// Opens an environment file, and makes one when there is none.
pub fn open_environment_file(
    workspace: &mut Workspace,
    request_file: PathBuf,
    root: PathBuf,
    is_private: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let fs = workspace.project().read(cx).fs().clone();
    let (name, template) = if is_private {
        (PRIVATE_FILE, PRIVATE_TEMPLATE)
    } else {
        (PUBLIC_FILE, PUBLIC_TEMPLATE)
    };
    cx.spawn_in(window, async move |workspace, cx| {
        let (path, exists) = environment_file(&fs, &request_file, &root, name).await;
        if !exists && let Err(error) = create_file(&fs, &path, template).await {
            return workspace.update(cx, |workspace, cx| {
                show_notice(workspace, format!("{error:#}"), cx)
            });
        }
        workspace.update_in(cx, |workspace, window, cx| {
            open_file(workspace, path.clone(), window, cx)
        })?;
        if exists || !is_private || is_ignored(&fs, &path, &root).await {
            return Ok(());
        }
        let answer = cx.prompt(
            PromptLevel::Info,
            &format!("Keep {} out of Git?", file_name(&path)),
            Some("The file is for passwords and tokens. A line in .gitignore keeps it on this computer."),
            &["Add to .gitignore", "Not Now"],
        );
        if answer.await == Ok(0)
            && let Err(error) = add_to_gitignore(&fs, &root).await
        {
            workspace.update(cx, |workspace, cx| {
                show_notice(workspace, format!("{error:#}"), cx)
            })?;
        }
        Ok(())
    })
    .detach_and_log_err(cx);
}

async fn create_file(fs: &Arc<dyn Fs>, path: &Path, content: &str) -> Result<()> {
    let describe = || format!("{} can't be made", file_name(path));
    // Fails when the file appeared in the meantime, so that nothing is overwritten.
    fs.create_file(path, CreateOptions::default())
        .await
        .with_context(describe)?;
    fs.write(path, content.as_bytes())
        .await
        .with_context(describe)
}

/// Whether nothing has to be asked: the project is no repository, or the file is ignored.
async fn is_ignored(fs: &Arc<dyn Fs>, path: &Path, root: &Path) -> bool {
    if !path.starts_with(root) || !matches!(fs.metadata(&root.join(".git")).await, Ok(Some(_))) {
        return true;
    }
    let text = fs.load(&root.join(".gitignore")).await.unwrap_or_default();
    text.lines().any(|line| {
        let pattern = line
            .trim()
            .trim_start_matches("**/")
            .trim_start_matches('/');
        [PRIVATE_FILE, "*.private.env.json", "*.env.json"].contains(&pattern)
    })
}

async fn add_to_gitignore(fs: &Arc<dyn Fs>, root: &Path) -> Result<()> {
    let path = root.join(".gitignore");
    let mut text = if fs.is_file(&path).await {
        fs.load(&path).await.context(".gitignore can't be read")?
    } else {
        String::new()
    };
    let line_end = if text.contains("\r\n") { "\r\n" } else { "\n" };
    if !text.is_empty() && !text.ends_with('\n') {
        text.push_str(line_end);
    }
    text.push_str(PRIVATE_FILE);
    text.push_str(line_end);
    fs.write(&path, text.as_bytes())
        .await
        .context(".gitignore can't be written")
}
