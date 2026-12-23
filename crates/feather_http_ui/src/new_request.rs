//! New request files, examples for them, and the files of the environments.

use crate::{
    curl,
    document::HttpDocument,
    env_edit,
    run::{file_name, open_file},
    show_notice,
};
use anyhow::{Context as _, Result};
use editor::{Editor, MultiBufferOffset};
use feather_http::{COOKIES_FILE, LOG_FILE, PRIVATE_FILE, PUBLIC_FILE, history_folder, parse};
use fs::{CreateOptions, Fs};
use gpui::{App, Context, Entity, Focusable as _, PromptLevel, TaskExt as _, WeakEntity, Window};
use language::Point;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use util::ResultExt as _;
use workspace::{OpenOptions, OpenVisible, Workspace, notifications::NotifyTaskExt as _};

const GENERATED_FILE: &str = "generated-requests.http";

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

/// The label in the menu "Add Request", and the text of the request.
pub const REQUESTS: &[(&str, &str)] = &[
    (
        "GET Request",
        "GET https://example.com/items?limit=10\nAccept: application/json",
    ),
    (
        "POST Request",
        "POST https://example.com/items\nContent-Type: application/json\n\n{\n  \"name\": \"example\"\n}",
    ),
    (
        "POST Form Request",
        "POST https://example.com/form\nContent-Type: application/x-www-form-urlencoded\n\nname = example &\nnumber = 1",
    ),
    (
        "POST Multipart Request",
        "POST https://example.com/upload\nContent-Type: multipart/form-data; boundary=boundary\n\n--boundary\nContent-Disposition: form-data; name=\"file\"; filename=\"example.txt\"\nContent-Type: text/plain\n\n< ./example.txt\n--boundary--",
    ),
    (
        "GraphQL Query Request",
        "GRAPHQL https://example.com/graphql\n\nquery Items($limit: Int) {\n  items(limit: $limit) {\n    name\n  }\n}\n\n{\n  \"limit\": 10\n}",
    ),
    (
        "WebSocket Request",
        "WEBSOCKET wss://example.com/socket\nContent-Type: application/json\n\n{\"hello\": \"server\"}\n=== wait-for-server\n{\"goodbye\": \"server\"}",
    ),
    (
        "gRPC Request",
        "GRPC localhost:50051/package.Service/Method\n\n{\n  \"name\": \"example\"\n}",
    ),
];

/// The collections behind "Examples". Each one opens as a new scratch file.
pub const EXAMPLES: &[(&str, &str)] = &[
    (
        "GET Requests",
        "### A request with a query\nGET https://example.com/items?limit=10&sort=name\nAccept: application/json\n\n### Variables of this file\n@host = https://example.com\nGET {{host}}/items/{{$random.integer(1, 100)}}\n",
    ),
    (
        "POST Requests",
        "### JSON\nPOST https://example.com/items\nContent-Type: application/json\n\n{\n  \"id\": \"{{$uuid}}\",\n  \"name\": \"example\"\n}\n\n### Form\nPOST https://example.com/form\nContent-Type: application/x-www-form-urlencoded\n\nname = example &\nnumber = 1\n",
    ),
    (
        "Requests with Authorization",
        "### The values stand in http-client.private.env.json\nGET https://example.com/me\nAuthorization: Bearer {{token}}\n\n### Basic\nGET https://example.com/me\nAuthorization: Basic {{user}} {{password}}\n",
    ),
    (
        "Requests with Tests and Scripts",
        "< {%\n    request.variables.set(\"page\", 1);\n%}\nGET https://example.com/items?page={{page}}\n\n> {%\n    client.test(\"The status is 200\", () => {\n        client.assert(response.status === 200, \"The status is \" + response.status);\n    });\n%}\n",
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

pub fn cursor_row(editor: &Entity<Editor>, cx: &mut App) -> u32 {
    editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        editor.selections.newest::<Point>(&snapshot).head().row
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
    if document.read(cx).buffer().is_some() {
        let offset = cursor_offset(editor, cx);
        insert_behind(editor, Some(offset), request, window, cx);
    }
}

/// Puts a request into the text of an editor, behind the one at `offset`, or at the end.
pub fn insert_behind(
    editor: &Entity<Editor>,
    offset: Option<usize>,
    request: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(buffer) = editor.read(cx).buffer().read(cx).as_singleton() else {
        return;
    };
    if editor.read(cx).read_only(cx) {
        return;
    }
    let text = buffer.read(cx).text();
    let offset = offset.unwrap_or(text.len());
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
    open_of_history(
        workspace,
        history_folder(&root).join(LOG_FILE),
        "No request of this project was sent yet.",
        window,
        cx,
    );
}

/// The file with the cookies. A line that is removed there removes the cookie, because the file
/// is read again before the next request.
pub fn show_cookies(
    workspace: &mut Workspace,
    root: PathBuf,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_of_history(
        workspace,
        history_folder(&root).join(COOKIES_FILE),
        "No server has set a cookie in this project yet.",
        window,
        cx,
    );
}

fn open_of_history(
    workspace: &mut Workspace,
    path: PathBuf,
    missing: &'static str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let fs = workspace.project().read(cx).fs().clone();
    cx.spawn_in(window, async move |workspace, cx| {
        let exists = fs.is_file(&path).await;
        workspace.update_in(cx, |workspace, window, cx| {
            if exists {
                open_file(workspace, path, window, cx);
            } else {
                show_notice(workspace, missing, cx);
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

/// Opens a file, makes it first when there is none, and hands its editor to `edit`. What is
/// typed there stays unsaved, so nothing on the disk is replaced.
pub fn open_and_edit(
    workspace: &mut Workspace,
    path: PathBuf,
    initial: &'static str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    edit: impl FnOnce(Entity<Editor>, &mut Window, &mut App) + 'static,
) {
    let fs = workspace.project().read(cx).fs().clone();
    let handle = cx.weak_entity();
    cx.spawn_in(window, async move |workspace, cx| {
        if !fs.is_file(&path).await {
            if let Some(parent) = path.parent() {
                fs.create_dir(parent)
                    .await
                    .with_context(|| format!("{} can't be made", file_name(&path)))?;
            }
            create_file(&fs, &path, initial).await?;
        }
        let opened = workspace.update_in(cx, |workspace, window, cx| {
            let options = OpenOptions {
                visible: Some(OpenVisible::None),
                focus: Some(true),
                ..OpenOptions::default()
            };
            workspace.open_abs_path(path, options, window, cx)
        })?;
        let item = opened.await?;
        cx.update(|window, cx| {
            if let Some(editor) = item.act_as::<Editor>(cx) {
                edit(editor, window, cx);
            }
        })
    })
    .detach_and_notify_err(handle, window, cx);
}

/// The scratch file that collects generated requests, as in JetBrains IDEs.
pub fn append_generated(
    workspace: &mut Workspace,
    request: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let path = paths::scratches_dir().join(GENERATED_FILE);
    open_and_edit(
        workspace,
        path,
        "",
        window,
        cx,
        move |editor, window, cx| {
            insert_behind(&editor, None, &request, window, cx);
        },
    );
}

/// What "Variable in Public File", "Variable in Private File" and "Auth Configuration" add.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvironmentAddition {
    PublicVariable,
    PrivateVariable,
    Authorization,
}

/// The values of the client secret belong into the private file, so the public one only names it.
const AUTHORIZATION: &str = r#"{
  "Type": "OAuth2",
  "Grant Type": "Client Credentials",
  "Token URL": "https://example.com/oauth/token",
  "Client ID": "",
  "Client Secret": "{{clientSecret}}"
}"#;

/// Opens the environment file that counts for a request file and types a new member into the
/// environment, with its name selected.
pub fn add_to_environment(
    workspace: &mut Workspace,
    request_file: PathBuf,
    root: PathBuf,
    environment: String,
    addition: EnvironmentAddition,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let fs = workspace.project().read(cx).fs().clone();
    let is_private = addition == EnvironmentAddition::PrivateVariable;
    let name = if is_private {
        PRIVATE_FILE
    } else {
        PUBLIC_FILE
    };
    let handle = cx.weak_entity();
    cx.spawn_in(window, async move |workspace, cx| {
        let (path, exists) = environment_file(&fs, &request_file, &root, name).await;
        let asks_about_git = is_private && !exists;
        workspace.update_in(cx, |workspace, window, cx| {
            let weak_workspace = cx.weak_entity();
            open_and_edit(workspace, path.clone(), "{\n}\n", window, cx, {
                let fs = fs.clone();
                move |editor, window, cx| {
                    if !type_addition(&editor, &environment, addition, window, cx) {
                        weak_workspace
                            .update(cx, |workspace, cx| {
                                show_notice(
                                    workspace,
                                    "The environment file is not written the way Feather knows, so nothing was added.",
                                    cx,
                                )
                            })
                            .log_err();
                    }
                    if asks_about_git {
                        ask_about_git(weak_workspace, fs, path, root, window, cx);
                    }
                }
            });
        })
    })
    .detach_and_notify_err(handle, window, cx);
}

fn type_addition(
    editor: &Entity<Editor>,
    environment: &str,
    addition: EnvironmentAddition,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let Some(buffer) = editor.read(cx).buffer().read(cx).as_singleton() else {
        return false;
    };
    if editor.read(cx).read_only(cx) {
        return false;
    }
    let text = buffer.read(cx).text();
    let insertion = match addition {
        EnvironmentAddition::Authorization => env_edit::insertion(
            &text,
            &[environment, "Security", "Auth"],
            "my-auth",
            AUTHORIZATION,
        ),
        EnvironmentAddition::PublicVariable | EnvironmentAddition::PrivateVariable => {
            env_edit::insertion(&text, &[environment], "variable", "\"\"")
        }
    };
    let Some(insertion) = insertion else {
        return false;
    };
    buffer.update(cx, |buffer, cx| {
        buffer.edit(insertion.edits, None, cx);
    });
    editor.update(cx, |editor, cx| {
        let name = MultiBufferOffset(insertion.name.start)..MultiBufferOffset(insertion.name.end);
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([name]);
        });
        window.focus(&editor.focus_handle(cx), cx);
    });
    true
}

fn ask_about_git(
    workspace: WeakEntity<Workspace>,
    fs: Arc<dyn Fs>,
    path: PathBuf,
    root: PathBuf,
    window: &mut Window,
    cx: &mut App,
) {
    window
        .spawn(cx, async move |cx| {
            if is_ignored(&fs, &path, &root).await {
                return;
            }
            let answer = cx
                .update(|window, cx| {
                    window.prompt(
                        PromptLevel::Info,
                        &format!("Keep {} out of Git?", file_name(&path)),
                        Some("The file is for passwords and tokens. A line in .gitignore keeps it on this computer."),
                        &["Add to .gitignore", "Not Now"],
                        cx,
                    )
                });
            let Ok(answer) = answer else {
                return;
            };
            if answer.await == Ok(0)
                && let Err(error) = add_to_gitignore(&fs, &root).await
            {
                workspace
                    .update(cx, |workspace, cx| {
                        show_notice(workspace, format!("{error:#}"), cx)
                    })
                    .log_err();
            }
        })
        .detach();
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
