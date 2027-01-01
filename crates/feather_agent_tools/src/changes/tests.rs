use super::*;
use crate::test_support::{Fixture, call, capabilities, finish, open_in_editor, uri};
use fs::Fs as _;
use futures::{
    StreamExt as _,
    channel::{mpsc::UnboundedReceiver, oneshot},
    future,
};
use gpui::{Task, TestAppContext};
use language::FakeLspAdapter;
use lsp::FakeLanguageServer;
use std::{path::Path, sync::Arc};
use util::path;

const MAIN: &str = path!("/project/main.rs");
const OTHER: &str = path!("/project/other.rs");

/// Answers each request for formatting with these edits, or with an error.
fn formatting_server(
    fixture: &Fixture,
    edits: Option<Vec<lsp::TextEdit>>,
) -> UnboundedReceiver<FakeLanguageServer> {
    fixture.rust_server(FakeLspAdapter {
        capabilities: lsp::ServerCapabilities {
            document_formatting_provider: Some(lsp::OneOf::Left(true)),
            ..capabilities()
        },
        initializer: Some(Box::new(move |server| {
            let edits = edits.clone();
            server.set_request_handler::<lsp::request::Formatting, _, _>(move |_, _| {
                future::ready(
                    edits
                        .clone()
                        .map(Some)
                        .ok_or_else(|| anyhow!("line 2 is not Rust")),
                )
            });
        })),
        ..Default::default()
    })
}

fn insert(text: &str) -> lsp::TextEdit {
    lsp::TextEdit::new(lsp::Range::default(), text.to_string())
}

async fn format(session: &ToolSession, file: &str, cx: &mut TestAppContext) -> FormattedFile {
    let session = session.clone();
    let file = file.to_string();
    let task = call(
        async move |cx| format_files(&session, &[file], cx).await,
        cx,
    );
    finish(task, cx).await.remove(0)
}

#[gpui::test]
async fn a_file_is_formatted_and_saved(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = formatting_server(&fixture, Some(vec![insert("// formatted\n")]));
    let (_project, session) = fixture.rust_project(cx).await;
    let before = fixture.disk_text(MAIN);
    let formatted = format(&session, MAIN, cx).await;
    assert_eq!(formatted.status, FormatStatus::Formatted, "{formatted:?}");
    assert_eq!(formatted.note, None);
    assert_eq!(fixture.disk_text(MAIN), format!("// formatted\n{before}"));
}

#[gpui::test]
async fn a_formatter_without_changes_differs_from_no_formatter(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = formatting_server(&fixture, Some(Vec::new()));
    let (_project, session) = fixture.rust_project(cx).await;
    let formatted = format(&session, MAIN, cx).await;
    assert_eq!(formatted.status, FormatStatus::Unchanged, "{formatted:?}");
    let formatted = format(&session, path!("/project/notes.txt"), cx).await;
    assert_eq!(formatted.status, FormatStatus::NoFormatter, "{formatted:?}");
}

#[gpui::test]
async fn a_server_that_cannot_format_is_no_formatter(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = fixture.rust_server(FakeLspAdapter {
        capabilities: capabilities(),
        ..Default::default()
    });
    let (_project, session) = fixture.rust_project(cx).await;
    let formatted = format(&session, MAIN, cx).await;
    assert_eq!(formatted.status, FormatStatus::NoFormatter, "{formatted:?}");
}

#[gpui::test]
async fn the_error_of_a_formatter_is_told_and_changes_nothing(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = formatting_server(&fixture, None);
    let (project, session) = fixture.rust_project(cx).await;
    // The spaces at the end would go before the formatter runs.
    let text = "fn main() {}   \n";
    fixture.fs.insert_file(MAIN, text.into()).await;
    cx.run_until_parked();
    let (buffer, _editor) = open_in_editor(&project, MAIN, cx).await;
    let formatted = format(&session, MAIN, cx).await;
    assert_eq!(formatted.status, FormatStatus::Failed, "{formatted:?}");
    let note = formatted.note.unwrap();
    assert!(note.contains("line 2 is not Rust"), "{note}");
    assert_eq!(fixture.disk_text(MAIN), text);
    buffer.read_with(cx, |buffer, _| {
        assert_eq!(buffer.text(), text);
        assert!(!buffer.is_dirty());
    });
}

#[gpui::test]
async fn a_file_with_unsaved_edits_is_not_formatted(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = formatting_server(&fixture, Some(vec![insert("// formatted\n")]));
    let (project, session) = fixture.rust_project(cx).await;
    let (buffer, _editor) = open_in_editor(&project, MAIN, cx).await;
    let on_disk = fixture.disk_text(MAIN);
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "// mine\n")], None, cx)
    });
    let edited = buffer.read_with(cx, |buffer, _| buffer.text());
    let formatted = format(&session, MAIN, cx).await;
    assert_eq!(
        formatted.status,
        FormatStatus::UnsavedChanges,
        "{formatted:?}"
    );
    assert_eq!(buffer.read_with(cx, |buffer, _| buffer.text()), edited);
    assert_eq!(fixture.disk_text(MAIN), on_disk);
}

/// Renames `main` in the first line of one file and `other` in that of the other.
fn renaming_server(fixture: &Fixture, can_rename: bool) -> UnboundedReceiver<FakeLanguageServer> {
    fixture.rust_server(FakeLspAdapter {
        capabilities: lsp::ServerCapabilities {
            rename_provider: Some(lsp::OneOf::Right(lsp::RenameOptions {
                prepare_provider: Some(true),
                work_done_progress_options: Default::default(),
            })),
            ..capabilities()
        },
        initializer: Some(Box::new(move |server| {
            server.set_request_handler::<lsp::request::PrepareRenameRequest, _, _>(
                move |params, _| {
                    let position = params.position;
                    future::ready(Ok(can_rename.then(|| {
                        lsp::PrepareRenameResponse::Range(lsp::Range::new(
                            position,
                            lsp::Position::new(position.line, position.character + 4),
                        ))
                    })))
                },
            );
            server.set_request_handler::<lsp::request::Rename, _, _>(|params, _| {
                assert_eq!(params.new_name, "renamed");
                future::ready(Ok(Some(renames_in_both_files())))
            });
        })),
        ..Default::default()
    })
}

fn start_rename(
    session: &ToolSession,
    line: u32,
    symbol: &str,
    cx: &mut TestAppContext,
) -> Task<Result<Renamed>> {
    let session = session.clone();
    let input = Rename {
        file: MAIN.to_string(),
        line,
        symbol: symbol.to_string(),
        new_name: "renamed".to_string(),
        column: None,
    };
    call(async move |cx| rename(&session, input, cx).await, cx)
}

#[gpui::test]
async fn a_rename_saves_all_files_but_those_with_unsaved_edits(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = renaming_server(&fixture, true);
    let (project, session) = fixture.rust_project(cx).await;
    let (other, _editor) = open_in_editor(&project, OTHER, cx).await;
    let other_on_disk = fixture.disk_text(OTHER);
    other.update(cx, |buffer, cx| {
        let end = buffer.len();
        buffer.edit([(end..end, "// mine\n")], None, cx)
    });

    let task = start_rename(&session, 1, "main", cx);
    let renamed = finish(task, cx).await.unwrap();
    assert_eq!(renamed.changed_files.len(), 2);
    let [main_file, other_file] = renamed.changed_files.as_slice() else {
        panic!("two files changed");
    };
    assert_eq!((main_file.file.as_str(), main_file.edits), (MAIN, 1));
    assert!(main_file.saved);
    assert_eq!((other_file.file.as_str(), other_file.edits), (OTHER, 1));
    assert!(!other_file.saved);
    assert!(
        other_file.note.as_ref().unwrap().contains("unsaved edits"),
        "{other_file:?}"
    );

    assert!(fixture.disk_text(MAIN).starts_with("fn renamed() {"));
    assert_eq!(fixture.disk_text(OTHER), other_on_disk);
    other.read_with(cx, |buffer, _| {
        assert_eq!(buffer.text(), "fn renamed() {}\n// mine\n");
        assert!(buffer.is_dirty());
    });
}

#[gpui::test]
async fn a_file_with_unsaved_edits_is_not_moved(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = renaming_server(&fixture, true);
    let (project, session) = fixture.rust_project(cx).await;
    let (other, _editor) = open_in_editor(&project, OTHER, cx).await;
    let server = servers.next().await.unwrap();
    server.set_request_handler::<lsp::request::Rename, _, _>(|_, _| {
        let rename = lsp::ResourceOp::Rename(lsp::RenameFile {
            old_uri: uri(OTHER),
            new_uri: uri(path!("/project/renamed.rs")),
            options: None,
            annotation_id: None,
        });
        future::ready(Ok(Some(lsp::WorkspaceEdit {
            document_changes: Some(lsp::DocumentChanges::Operations(vec![
                lsp::DocumentChangeOperation::Op(rename),
            ])),
            ..Default::default()
        })))
    });
    let on_disk = fixture.disk_text(OTHER);
    other.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "// mine\n")], None, cx)
    });
    let task = start_rename(&session, 1, "main", cx);
    let error = finish(task, cx).await.unwrap_err().to_string();
    assert!(error.contains("would also move"), "{error}");
    assert_eq!(fixture.disk_text(OTHER), on_disk);
    assert!(other.read_with(cx, |buffer, _| buffer.is_dirty()));
}

#[gpui::test]
async fn a_rename_sees_an_edit_from_a_moment_ago(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = renaming_server(&fixture, true);
    let (project, session) = fixture.rust_project(cx).await;
    let _editor = open_in_editor(&project, OTHER, cx).await;
    fixture.fs.pause_events();
    fixture
        .fs
        .insert_file(OTHER, b"fn other() { new() }\n".to_vec())
        .await;
    let task = start_rename(&session, 1, "main", cx);
    finish(task, cx).await.unwrap();
    assert_eq!(fixture.disk_text(OTHER), "fn renamed() { new() }\n");
}

/// Lets a test do something between a question to the server and its answer.
fn hold<T: lsp::request::Request + 'static>(
    server: &FakeLanguageServer,
    answer: T::Result,
) -> oneshot::Sender<()>
where
    T::Params: Send,
    T::Result: Clone + Send,
{
    let (release, released) = oneshot::channel();
    let mut released = Some(released);
    server.set_request_handler::<T, _, _>(move |_, _| {
        let released = released.take();
        let answer = answer.clone();
        async move {
            if let Some(released) = released {
                released.await.ok();
            }
            Ok(answer)
        }
    });
    release
}

fn renames_in_both_files() -> lsp::WorkspaceEdit {
    let edit = |columns: std::ops::Range<u32>| {
        vec![lsp::TextEdit::new(
            lsp::Range::new(
                lsp::Position::new(0, columns.start),
                lsp::Position::new(0, columns.end),
            ),
            "renamed".to_string(),
        )]
    };
    lsp::WorkspaceEdit {
        changes: Some(
            [(uri(MAIN), edit(3..7)), (uri(OTHER), edit(3..8))]
                .into_iter()
                .collect(),
        ),
        ..Default::default()
    }
}

#[gpui::test]
async fn what_the_user_types_during_a_rename_is_not_saved(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = renaming_server(&fixture, true);
    let (project, session) = fixture.rust_project(cx).await;
    let (other, _editor) = open_in_editor(&project, OTHER, cx).await;
    let server = servers.next().await.unwrap();
    let release = hold::<lsp::request::Rename>(&server, Some(renames_in_both_files()));
    let on_disk = fixture.disk_text(OTHER);
    let task = start_rename(&session, 1, "main", cx);
    crate::test_support::wait(std::time::Duration::from_secs(3), cx);
    other.update(cx, |buffer, cx| {
        let end = buffer.len();
        buffer.edit([(end..end, "// mine\n")], None, cx)
    });
    release.send(()).unwrap();
    let renamed = finish(task, cx).await.unwrap();
    assert!(renamed.changed_files[0].saved);
    assert_eq!(renamed.changed_files[1].file, OTHER);
    assert!(!renamed.changed_files[1].saved, "{renamed:?}");
    assert_eq!(fixture.disk_text(OTHER), on_disk);
    other.read_with(cx, |buffer, _| {
        assert_eq!(buffer.text(), "fn renamed() {}\n// mine\n");
        assert!(buffer.is_dirty());
    });
}

#[gpui::test]
async fn an_edit_from_outside_during_a_rename_is_not_overwritten(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = renaming_server(&fixture, true);
    let (project, session) = fixture.rust_project(cx).await;
    let (other, _editor) = open_in_editor(&project, OTHER, cx).await;
    let server = servers.next().await.unwrap();
    let release = hold::<lsp::request::Rename>(&server, Some(renames_in_both_files()));
    let main_on_disk = fixture.disk_text(MAIN);
    let task = start_rename(&session, 1, "main", cx);
    crate::test_support::wait(std::time::Duration::from_secs(3), cx);
    fixture.fs.pause_events();
    let outside = "fn from_outside() {}\n";
    fixture.fs.insert_file(OTHER, outside.into()).await;
    release.send(()).unwrap();
    let error = finish(task, cx).await.unwrap_err().to_string();
    assert!(
        error.contains("changed on the disk meanwhile. Try again"),
        "{error}"
    );
    assert_eq!(fixture.disk_text(OTHER), outside);
    assert_eq!(fixture.disk_text(MAIN), main_on_disk);
    assert!(!other.read_with(cx, |buffer, _| buffer.is_dirty()));
}

#[gpui::test]
async fn an_edit_from_outside_while_formatting_is_not_overwritten(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = formatting_server(&fixture, None);
    let (project, session) = fixture.rust_project(cx).await;
    let (buffer, _editor) = open_in_editor(&project, MAIN, cx).await;
    let server = servers.next().await.unwrap();
    let release = hold::<lsp::request::Formatting>(&server, Some(vec![insert("// formatted\n")]));
    let task = call(
        async move |cx| format_files(&session, &[MAIN.to_string()], cx).await,
        cx,
    );
    crate::test_support::wait(std::time::Duration::from_secs(3), cx);
    fixture.fs.pause_events();
    let outside = "fn from_outside() {}\n";
    fixture.fs.insert_file(MAIN, outside.into()).await;
    release.send(()).unwrap();
    let formatted = finish(task, cx).await.remove(0);
    assert_eq!(formatted.status, FormatStatus::Failed, "{formatted:?}");
    assert_eq!(formatted.note.as_deref(), Some(CHANGED_ON_DISK));
    assert_eq!(fixture.disk_text(MAIN), outside);
    assert!(!buffer.read_with(cx, |buffer, _| buffer.is_dirty()));
}

#[gpui::test]
async fn a_rename_that_fails_halfway_leaves_no_unsaved_edits(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = renaming_server(&fixture, true);
    let (project, session) = fixture.rust_project(cx).await;
    let (main, _editor) = open_in_editor(&project, MAIN, cx).await;
    let server = servers.next().await.unwrap();
    let move_file = |from: &str, to: &str| {
        lsp::DocumentChangeOperation::Op(lsp::ResourceOp::Rename(lsp::RenameFile {
            old_uri: uri(from),
            new_uri: uri(to),
            options: None,
            annotation_id: None,
        }))
    };
    let edit = |column: u32, text: &str| {
        let position = lsp::Position::new(0, column);
        lsp::DocumentChangeOperation::Edit(lsp::TextDocumentEdit {
            text_document: lsp::OptionalVersionedTextDocumentIdentifier {
                uri: uri(MAIN),
                version: None,
            },
            edits: vec![lsp::Edit::Plain(lsp::TextEdit::new(
                lsp::Range::new(position, position),
                text.to_string(),
            ))],
        })
    };
    let moved = path!("/project/moved.rs");
    drop(hold::<lsp::request::Rename>(
        &server,
        Some(lsp::WorkspaceEdit {
            document_changes: Some(lsp::DocumentChanges::Operations(vec![
                edit(3, "one_"),
                edit(3, "two_"),
                move_file(OTHER, moved),
                move_file(path!("/project/missing.rs"), path!("/project/new.rs")),
            ])),
            ..Default::default()
        }),
    ));
    let on_disk = fixture.disk_text(MAIN);
    let task = start_rename(&session, 1, "main", cx);
    let error = format!("{:#}", finish(task, cx).await.unwrap_err());
    assert!(error.contains("already moved"), "{error}");
    assert!(error.contains(moved), "{error}");
    assert_eq!(fixture.disk_text(MAIN), on_disk);
    main.read_with(cx, |buffer, _| {
        assert_eq!(buffer.text(), on_disk);
        assert!(!buffer.is_dirty());
    });
}

#[gpui::test]
async fn a_cancelled_rename_changes_no_file_or_all(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = renaming_server(&fixture, true);
    let (_project, session) = fixture.rust_project(cx).await;
    for steps in 0..15 {
        let task = start_rename(&session, 1, "main", cx);
        crate::test_support::wait(std::time::Duration::from_millis(100 * steps), cx);
        drop(task);
        crate::test_support::wait(std::time::Duration::from_secs(5), cx);
        let is_renamed = [MAIN, OTHER].map(|file| fixture.disk_text(file).contains("renamed"));
        assert_eq!(is_renamed[0], is_renamed[1]);
        if is_renamed[0] {
            return;
        }
    }
    panic!("no rename was made");
}

#[gpui::test]
async fn a_rename_says_why_it_was_not_made(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = renaming_server(&fixture, false);
    let (_project, session) = fixture.rust_project(cx).await;
    let before = fixture.disk_text(MAIN);
    for (line, symbol, reason) in [
        (1, "main", "refuses to rename `main` in line 1"),
        (1, "mai", "`mai` is not in line 1. "),
        (2, "main", "`main` is not in line 2"),
        (9, "main", "There is no line 9"),
    ] {
        let task = start_rename(&session, line, symbol, cx);
        let error = format!("{:#}", finish(task, cx).await.unwrap_err());
        assert!(error.contains(reason), "{error}");
        assert!(!error.contains("fn main"), "{error}");
    }
    assert_eq!(fixture.disk_text(MAIN), before);
}

#[gpui::test]
async fn a_server_without_renames_is_named(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = formatting_server(&fixture, None);
    let (_project, session) = fixture.rust_project(cx).await;
    let task = start_rename(&session, 1, "main", cx);
    let error = finish(task, cx).await.unwrap_err().to_string();
    assert!(error.contains("cannot rename symbols"), "{error}");
}

const OUTSIDE: &str = path!("/outside/far.rs");

fn insertion(path: &str) -> lsp::DocumentChangeOperation {
    lsp::DocumentChangeOperation::Edit(lsp::TextDocumentEdit {
        text_document: lsp::OptionalVersionedTextDocumentIdentifier {
            uri: uri(path),
            version: None,
        },
        edits: vec![lsp::Edit::Plain(insert("// changed\n"))],
    })
}

fn operations(operations: Vec<lsp::DocumentChangeOperation>) -> lsp::WorkspaceEdit {
    lsp::WorkspaceEdit {
        document_changes: Some(lsp::DocumentChanges::Operations(operations)),
        ..Default::default()
    }
}

/// With a file outside of the project, and another working copy inside of it.
async fn files_outside(fixture: &Fixture) {
    fixture
        .fs
        .insert_tree(
            path!("/outside"),
            serde_json::json!({ "far.rs": "fn far() {}\n" }),
        )
        .await;
    fixture
        .fs
        .insert_tree(
            path!("/project/worktrees/feature"),
            serde_json::json!({ ".git": "gitdir: nowhere\n", "near.rs": "fn near() {}\n" }),
        )
        .await;
}

#[gpui::test]
async fn a_rename_does_not_leave_the_project(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = renaming_server(&fixture, true);
    let (project, session) = fixture.rust_project(cx).await;
    files_outside(&fixture).await;
    let (_main, _editor) = open_in_editor(&project, MAIN, cx).await;
    let server = servers.next().await.unwrap();
    let new_file = path!("/outside/new.rs");
    let other_copy = path!("/project/worktrees/feature/near.rs");
    let resource = lsp::DocumentChangeOperation::Op;
    let move_file = |from: &str, to: &str| {
        resource(lsp::ResourceOp::Rename(lsp::RenameFile {
            old_uri: uri(from),
            new_uri: uri(to),
            options: None,
            annotation_id: None,
        }))
    };
    let edits = [
        (
            operations(vec![insertion(MAIN), insertion(OUTSIDE)]),
            OUTSIDE,
        ),
        (
            lsp::WorkspaceEdit {
                changes: Some(
                    [(uri(OUTSIDE), vec![insert("// changed\n")])]
                        .into_iter()
                        .collect(),
                ),
                ..Default::default()
            },
            OUTSIDE,
        ),
        (
            operations(vec![
                insertion(MAIN),
                resource(lsp::ResourceOp::Create(lsp::CreateFile {
                    uri: uri(new_file),
                    options: None,
                    annotation_id: None,
                })),
            ]),
            new_file,
        ),
        (
            operations(vec![insertion(MAIN), move_file(OTHER, new_file)]),
            new_file,
        ),
        (operations(vec![move_file(OUTSIDE, MAIN)]), OUTSIDE),
        (
            operations(vec![
                insertion(MAIN),
                resource(lsp::ResourceOp::Delete(lsp::DeleteFile {
                    uri: uri(OUTSIDE),
                    options: None,
                })),
            ]),
            OUTSIDE,
        ),
        (
            operations(vec![insertion(MAIN), insertion(other_copy)]),
            other_copy,
        ),
    ];
    let files = [MAIN, OTHER, OUTSIDE, other_copy];
    let before = files.map(|file| fixture.disk_text(file));
    for (edit, named) in edits {
        server.set_request_handler::<lsp::request::Rename, _, _>(move |_, _| {
            future::ready(Ok(Some(edit.clone())))
        });
        let task = start_rename(&session, 1, "main", cx);
        let error = format!("{:#}", finish(task, cx).await.unwrap_err());
        assert!(error.contains("outside of this project"), "{error}");
        assert!(error.contains(named), "{error}");
        assert_eq!(files.map(|file| fixture.disk_text(file)), before);
        assert!(!fixture.fs.is_file(Path::new(new_file)).await);
        project.read_with(cx, |project, cx| {
            for buffer in project.opened_buffers(cx) {
                assert!(!buffer.read(cx).is_dirty());
            }
        });
    }

    // A rename by the user stays as it was.
    server.set_request_handler::<lsp::request::Rename, _, _>(|_, _| {
        future::ready(Ok(Some(operations(vec![insertion(OUTSIDE)]))))
    });
    let transaction = project
        .update(cx, |project, cx| {
            let buffer = project.opened_buffers(cx).remove(0);
            project.perform_rename(buffer, 3_usize, "renamed".to_string(), None, cx)
        })
        .await
        .unwrap();
    assert_eq!(transaction.0.len(), 1);
}

#[gpui::test]
async fn a_server_cannot_leave_the_project_by_itself_during_a_rename(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = renaming_server(&fixture, true);
    let (project, session) = fixture.rust_project(cx).await;
    files_outside(&fixture).await;
    let (_main, _editor) = open_in_editor(&project, MAIN, cx).await;
    let server = servers.next().await.unwrap();
    let apply = |server: &FakeLanguageServer, edit: lsp::WorkspaceEdit| {
        let server = server.clone();
        async move {
            let params = lsp::ApplyWorkspaceEditParams { label: None, edit };
            server
                .request::<lsp::request::ApplyWorkspaceEdit>(params, Duration::from_secs(10))
                .await
        }
    };
    let answers = Arc::new(std::sync::Mutex::new(Vec::new()));
    server.set_request_handler::<lsp::request::Rename, _, _>({
        let server = server.clone();
        let answers = answers.clone();
        move |_, _| {
            let far = apply(&server, operations(vec![insertion(OUTSIDE)]));
            let answers = answers.clone();
            async move {
                let answer = far.await.into_response()?;
                answers.lock().unwrap().push(answer.applied);
                Ok(Some(renames_in_both_files()))
            }
        }
    });
    let far_before = fixture.disk_text(OUTSIDE);
    let task = start_rename(&session, 1, "main", cx);
    assert_eq!(finish(task, cx).await.unwrap().changed_files.len(), 2);
    assert_eq!(*answers.lock().unwrap(), [false]);
    assert_eq!(fixture.disk_text(OUTSIDE), far_before);

    // Afterwards the editor does again what a server asks for.
    cx.run_until_parked();
    let answer = cx
        .background_executor
        .spawn(apply(&server, operations(vec![insertion(OUTSIDE)])));
    cx.run_until_parked();
    assert!(answer.await.into_response().unwrap().applied);
}

#[gpui::test]
async fn a_change_does_not_wait_for_ever_for_another(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = formatting_server(&fixture, Some(vec![insert("// new\n")]));
    let (project, session) = fixture.rust_project(cx).await;
    let deadline = cx.executor().now() + SERVER_WAIT;
    let another = begin_change(
        &project,
        "the formatting of slow.rs".to_string(),
        deadline,
        &mut cx.to_async(),
    )
    .await
    .unwrap();
    let start_format = |cx: &mut TestAppContext| {
        let session = session.clone();
        let files = [MAIN.to_string(), OTHER.to_string()];
        call(async move |cx| format_files(&session, &files, cx).await, cx)
    };
    let waiting = [start_format(cx)];
    let renaming = start_rename(&session, 1, "main", cx);
    // The second file does not get a wait of its own.
    crate::test_support::wait(SERVER_WAIT + Duration::from_secs(1), cx);
    for task in waiting {
        assert!(task.is_ready());
        for formatted in finish(task, cx).await {
            assert_eq!(formatted.status, FormatStatus::Failed);
            let note = formatted.note.unwrap();
            assert!(
                note.contains("the formatting of slow.rs still runs"),
                "{note}"
            );
        }
    }
    assert!(renaming.is_ready());
    let error = finish(renaming, cx).await.unwrap_err().to_string();
    assert!(error.contains("slow.rs still runs"), "{error}");

    drop(another);
    let task = start_format(cx);
    for formatted in finish(task, cx).await {
        assert_eq!(formatted.status, FormatStatus::Formatted, "{formatted:?}");
    }
}

#[gpui::test]
async fn the_files_to_format_share_one_wait(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = formatting_server(&fixture, Some(Vec::new()));
    let mut companions = fixture.rust_server(FakeLspAdapter {
        name: "package-version-server",
        capabilities: capabilities(),
        ..Default::default()
    });
    let (project, session) = fixture.rust_project(cx).await;
    let _editor = open_in_editor(&project, MAIN, cx).await;
    let server = servers.next().await.unwrap();
    let companion = companions.next().await.unwrap();
    // This one does not format, so nobody waits for it.
    companion.start_progress("reading").await;
    cx.run_until_parked();
    let formatted = format(&session, MAIN, cx).await;
    assert_eq!(formatted.status, FormatStatus::Unchanged, "{formatted:?}");

    server.start_progress("indexing").await;
    cx.run_until_parked();
    let files = [MAIN, OTHER, MAIN, OTHER].map(str::to_string);
    let task = call(async move |cx| format_files(&session, &files, cx).await, cx);
    crate::test_support::wait(SERVER_WAIT + Duration::from_secs(2), cx);
    assert!(task.is_ready());
    for formatted in finish(task, cx).await {
        assert_eq!(formatted.status, FormatStatus::Failed);
        assert!(formatted.note.unwrap().contains("indexing"));
    }
}

#[gpui::test]
async fn a_change_that_cannot_be_saved_is_undone(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    // The encoding of the file does not have this character.
    let _servers = formatting_server(&fixture, Some(vec![insert("// \u{6f22}\n")]));
    let (project, session) = fixture.rust_project(cx).await;
    let on_disk = b"// caf\xe9 d\xe9j\xe0 vu, pr\xe9cis\xe9ment\nfn main() {}\n".to_vec();
    fixture.fs.insert_file(MAIN, on_disk.clone()).await;
    cx.run_until_parked();
    let (buffer, _editor) = open_in_editor(&project, MAIN, cx).await;
    let before = buffer.read_with(cx, |buffer, _| buffer.text());
    // The second call must not see edits of the user.
    for _ in 0..2 {
        let formatted = format(&session, MAIN, cx).await;
        assert_eq!(formatted.status, FormatStatus::Failed, "{formatted:?}");
        let note = formatted.note.unwrap();
        assert!(note.contains("so the change is undone"), "{note}");
        buffer.read_with(cx, |buffer, _| {
            assert_eq!(buffer.text(), before);
            assert!(!is_unsaved(buffer));
        });
        assert_eq!(fixture.fs.read_file_sync(MAIN).unwrap(), on_disk);
    }
}
