use super::*;
use crate::{
    ClosedWindowServers,
    test_support::{
        CHECK_TOKEN, Fixture, call, capabilities, finish, open_in_editor, problem, publish, wait,
    },
};
use futures::{StreamExt as _, channel::mpsc::UnboundedReceiver, future};
use gpui::{Global, TestAppContext};
use language::FakeLspAdapter;
use lsp::{FakeLanguageServer, notification::DidSaveTextDocument};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use util::path;

const MAIN: &str = path!("/project/main.rs");
const OTHER: &str = path!("/project/other.rs");

fn check(
    session: &ToolSession,
    files: &[&str],
    wait_seconds: u64,
    cx: &mut TestAppContext,
) -> Task<Vec<CheckedFile>> {
    let session = session.clone();
    let files = files
        .iter()
        .map(|file| file.to_string())
        .collect::<Vec<_>>();
    call(
        async move |cx| {
            let options = CheckOptions {
                errors_only: false,
                wait: Duration::from_secs(wait_seconds),
            };
            check_files(&session, &files, &options, cx).await
        },
        cx,
    )
}

async fn check_one(
    session: &ToolSession,
    file: &str,
    wait_seconds: u64,
    cx: &mut TestAppContext,
) -> CheckedFile {
    let task = check(session, &[file], wait_seconds, cx);
    finish(task, cx).await.remove(0)
}

fn note(checked: &CheckedFile) -> &str {
    checked.note.as_deref().unwrap_or_default()
}

/// Says something about a file only when it wants to.
fn publishing_server(fixture: &Fixture) -> UnboundedReceiver<FakeLanguageServer> {
    fixture.rust_server(FakeLspAdapter {
        name: "publisher",
        capabilities: capabilities(),
        ..Default::default()
    })
}

/// Answers questions about the problems of a file.
fn answering_server(
    fixture: &Fixture,
    check_token: Option<&str>,
    problems: Vec<lsp::Diagnostic>,
) -> UnboundedReceiver<FakeLanguageServer> {
    fixture.rust_server(FakeLspAdapter {
        name: "answerer",
        capabilities: lsp::ServerCapabilities {
            diagnostic_provider: Some(lsp::DiagnosticServerCapabilities::Options(
                lsp::DiagnosticOptions::default(),
            )),
            ..capabilities()
        },
        disk_based_diagnostics_progress_token: check_token.map(str::to_string),
        initializer: Some(Box::new(move |server| {
            let problems = problems.clone();
            server.set_request_handler::<lsp::request::DocumentDiagnosticRequest, _, _>(
                move |_, _| future::ready(Ok(answer(problems.clone()))),
            );
        })),
        ..Default::default()
    })
}

fn answer(problems: Vec<lsp::Diagnostic>) -> lsp::DocumentDiagnosticReportResult {
    lsp::DocumentDiagnosticReportResult::Report(lsp::DocumentDiagnosticReport::Full(
        lsp::RelatedFullDocumentDiagnosticReport {
            related_documents: None,
            full_document_diagnostic_report: lsp::FullDocumentDiagnosticReport {
                result_id: None,
                items: problems,
            },
        },
    ))
}

#[gpui::test]
async fn a_file_without_a_language_server_is_not_checked(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let (_project, session) = fixture.rust_project(cx).await;
    for file in [path!("/project/notes.txt"), MAIN] {
        let checked = check_one(&session, file, 120, cx).await;
        assert_eq!(checked.status, CheckStatus::NoLanguageServer);
        assert_eq!(checked.problems, None);
    }
}

#[gpui::test]
async fn a_starting_server_is_not_ready(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = fixture.rust_server(FakeLspAdapter {
        name: "sleeper",
        capabilities: capabilities(),
        initializer: Some(Box::new(|server| {
            server.set_request_handler::<lsp::request::Initialize, _, _>(|_, _| future::pending());
        })),
        ..Default::default()
    });
    let (_project, session) = fixture.rust_project(cx).await;
    let checked = check_one(&session, MAIN, 10, cx).await;
    assert_eq!(checked.status, CheckStatus::NotReady);
    assert_eq!(checked.problems, None);
    assert!(
        note(&checked).contains("sleeper is starting"),
        "{checked:?}"
    );
}

#[gpui::test]
async fn a_failed_server_is_not_ready_and_ends_the_wait(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = fixture.rust_server(FakeLspAdapter {
        name: "broken",
        capabilities: capabilities(),
        initializer: Some(Box::new(|server| {
            server.set_request_handler::<lsp::request::Initialize, _, _>(|_, _| {
                future::ready(Err(anyhow::anyhow!("no toolchain")))
            });
        })),
        ..Default::default()
    });
    let (_project, session) = fixture.rust_project(cx).await;
    let task = check(&session, &[MAIN], 900, cx);
    wait(Duration::from_secs(5), cx);
    assert!(task.is_ready());
    let checked = finish(task, cx).await.remove(0);
    assert_eq!(checked.status, CheckStatus::NotReady);
    assert_eq!(checked.problems, None);
    assert!(note(&checked).contains("no toolchain"), "{checked:?}");
}

#[gpui::test]
async fn a_server_that_loads_the_project_is_not_ready(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = answering_server(&fixture, None, Vec::new());
    let (project, session) = fixture.rust_project(cx).await;
    let _editor = open_in_editor(&project, MAIN, cx).await;
    let server = servers.next().await.unwrap();
    cx.run_until_parked();
    server.start_progress("indexing").await;
    cx.run_until_parked();

    let checked = check_one(&session, MAIN, 10, cx).await;
    assert_eq!(checked.status, CheckStatus::NotReady);
    assert_eq!(checked.problems, None);
    assert!(note(&checked).contains("indexing"), "{checked:?}");

    let task = check(&session, &[MAIN], 60, cx);
    wait(Duration::from_secs(5), cx);
    server.end_progress("indexing");
    let checked = finish(task, cx).await.remove(0);
    assert_eq!(checked.status, CheckStatus::Checked);
}

#[gpui::test]
async fn an_answer_from_before_the_project_was_loaded_does_not_count(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = answering_server(&fixture, Some(CHECK_TOKEN), Vec::new());
    let (_project, session) = fixture.rust_project(cx).await;
    let task = check(&session, &[MAIN], 600, cx);
    let mut server = servers.next().await.unwrap();
    wait(Duration::from_secs(3), cx);
    server.receive_notification::<DidSaveTextDocument>().await;

    // The server has answered, and only now begins to read the project.
    server.start_progress("indexing").await;
    wait(Duration::from_secs(3), cx);
    server.set_request_handler::<lsp::request::DocumentDiagnosticRequest, _, _>(|_, _| {
        future::ready(Ok(answer(vec![problem(
            0,
            3..7,
            lsp::DiagnosticSeverity::ERROR,
            "found later",
        )])))
    });
    server.end_progress("indexing");
    wait(Duration::from_secs(3), cx);
    server.receive_notification::<DidSaveTextDocument>().await;
    server.start_progress(CHECK_TOKEN).await;
    server.end_progress(CHECK_TOKEN);

    let checked = finish(task, cx).await.remove(0);
    assert_eq!(checked.status, CheckStatus::Checked);
    assert_eq!(checked.problems.unwrap()[0].message, "found later");
}

struct MadeUpEvents(usize);
impl Global for MadeUpEvents {}

#[gpui::test]
async fn silence_and_made_up_events_are_no_confirmation(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = publishing_server(&fixture);
    let (project, session) = fixture.rust_project(cx).await;
    cx.update(|cx| {
        cx.set_global(MadeUpEvents(0));
        let lsp_store = project.read(cx).lsp_store();
        cx.subscribe(&lsp_store, |_, event: &LspStoreEvent, cx| {
            if let LspStoreEvent::DiskBasedDiagnosticsFinished { .. } = event {
                cx.global_mut::<MadeUpEvents>().0 += 1;
            }
        })
        .detach();
    });
    let checked = check_one(&session, MAIN, 20, cx).await;
    assert!(cx.read(|cx| cx.global::<MadeUpEvents>().0) > 0);
    assert_eq!(checked.status, CheckStatus::Incomplete);
    assert!(checked.checked_by.is_empty());
    assert!(
        note(&checked).contains("publisher has said nothing about this text"),
        "{checked:?}"
    );
}

#[gpui::test]
async fn a_problem_is_reported_with_its_place(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = publishing_server(&fixture);
    let (_project, session) = fixture.rust_project(cx).await;
    let task = check(&session, &[MAIN], 60, cx);
    let server = servers.next().await.unwrap();
    wait(Duration::from_millis(300), cx);
    publish(
        &server,
        MAIN,
        Some(0),
        vec![
            problem(
                1,
                8..11,
                lsp::DiagnosticSeverity::WARNING,
                "unused variable",
            ),
            problem(0, 3..7, lsp::DiagnosticSeverity::ERROR, "no such thing"),
        ],
    );
    let checked = finish(task, cx).await.remove(0);
    assert_eq!(checked.status, CheckStatus::Checked);
    assert_eq!(checked.checked_by, ["publisher"]);
    assert_eq!(checked.note, None);
    let problems = checked.problems.unwrap();
    assert_eq!(problems.len(), 2);
    assert_eq!(problems[0].severity, "error");
    assert_eq!(
        problems[1],
        Problem {
            severity: "warning",
            line: 2,
            column: 9,
            end_line: 2,
            end_column: 12,
            message: "unused variable".to_string(),
            source: Some("the server".to_string()),
            code: None,
        }
    );
}

#[gpui::test]
async fn only_errors_are_listed_when_asked(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = answering_server(
        &fixture,
        None,
        vec![
            problem(0, 0..2, lsp::DiagnosticSeverity::WARNING, "a warning"),
            problem(1, 4..7, lsp::DiagnosticSeverity::ERROR, "an error"),
        ],
    );
    let (_project, session) = fixture.rust_project(cx).await;
    let task = call(
        async move |cx| {
            let options = CheckOptions {
                errors_only: true,
                wait: Duration::from_secs(60),
            };
            check_files(&session, &[MAIN.to_string()], &options, cx).await
        },
        cx,
    );
    let checked = finish(task, cx).await.remove(0);
    let problems = checked.problems.unwrap();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].message, "an error");
}

#[gpui::test]
async fn a_server_that_knows_the_file_must_speak_about_the_present_text(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = publishing_server(&fixture);
    let (project, session) = fixture.rust_project(cx).await;
    let _editor = open_in_editor(&project, MAIN, cx).await;
    let server = servers.next().await.unwrap();
    cx.run_until_parked();
    publish(&server, MAIN, Some(0), Vec::new());
    cx.run_until_parked();

    // What it has said before the call is not enough, and neither is an answer that comes late.
    let task = check(&session, &[MAIN], 10, cx);
    wait(Duration::from_secs(3), cx);
    publish(&server, MAIN, Some(0), Vec::new());
    let checked = finish(task, cx).await.remove(0);
    assert_eq!(checked.status, CheckStatus::Incomplete);

    let task = check(&session, &[MAIN], 60, cx);
    wait(Duration::from_secs(3), cx);
    // Each call has sent the text once more.
    publish(&server, MAIN, Some(2), Vec::new());
    let checked = finish(task, cx).await.remove(0);
    assert_eq!(checked.status, CheckStatus::Checked);
    assert_eq!(checked.problems, Some(Vec::new()));
}

#[gpui::test]
async fn a_server_with_a_check_of_saved_files_needs_both(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = answering_server(&fixture, Some(CHECK_TOKEN), Vec::new());
    let (_project, session) = fixture.rust_project(cx).await;
    let checked = check_one(&session, MAIN, 10, cx).await;
    assert_eq!(checked.status, CheckStatus::Incomplete);
    assert!(
        note(&checked).contains("answerer has not begun to check the saved file"),
        "{checked:?}"
    );

    let mut server = servers.next().await.unwrap();
    server.receive_notification::<DidSaveTextDocument>().await;
    let task = check(&session, &[MAIN], 60, cx);
    wait(Duration::from_secs(2), cx);
    server.receive_notification::<DidSaveTextDocument>().await;
    // The check of an earlier save ends because of the new one.
    server.start_progress(CHECK_TOKEN).await;
    server.end_progress(CHECK_TOKEN);
    wait(Duration::from_millis(300), cx);
    server.start_progress(CHECK_TOKEN).await;
    wait(Duration::from_secs(5), cx);
    assert!(!task.is_ready());
    publish(
        &server,
        MAIN,
        None,
        vec![problem(
            0,
            3..7,
            lsp::DiagnosticSeverity::ERROR,
            "from the compiler",
        )],
    );
    server.end_progress(CHECK_TOKEN);
    let checked = finish(task, cx).await.remove(0);
    assert_eq!(checked.status, CheckStatus::Checked);
    assert_eq!(checked.problems.unwrap()[0].message, "from the compiler");
}

#[gpui::test]
async fn every_server_of_the_file_counts(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _answering = answering_server(&fixture, None, Vec::new());
    let _publishing = publishing_server(&fixture);
    let (_project, session) = fixture.rust_project(cx).await;
    let checked = check_one(&session, MAIN, 10, cx).await;
    assert_eq!(checked.status, CheckStatus::Incomplete);
    assert_eq!(checked.checked_by, ["answerer"]);
    assert!(note(&checked).contains("publisher"), "{checked:?}");
}

#[gpui::test]
async fn an_edit_from_outside_is_seen_at_once(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = answering_server(&fixture, None, Vec::new());
    let (project, session) = fixture.rust_project(cx).await;
    let (buffer, _editor) = open_in_editor(&project, MAIN, cx).await;
    let mut server = servers.next().await.unwrap();
    cx.run_until_parked();

    // The news of the change have not come yet.
    fixture.fs.pause_events();
    fixture
        .fs
        .insert_file(MAIN, b"fn changed() {}\n".to_vec())
        .await;
    let checked = check_one(&session, MAIN, 60, cx).await;
    assert_eq!(checked.status, CheckStatus::Checked);
    assert_eq!(
        buffer.read_with(cx, |buffer, _| buffer.text()),
        "fn changed() {}\n"
    );
    server
        .receive_notification::<lsp::notification::DidChangeTextDocument>()
        .await;
}

#[gpui::test]
async fn unsaved_edits_are_neither_saved_nor_dropped(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = answering_server(&fixture, Some(CHECK_TOKEN), Vec::new());
    let (project, session) = fixture.rust_project(cx).await;
    let (buffer, _editor) = open_in_editor(&project, MAIN, cx).await;
    let server = servers.next().await.unwrap();
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "// mine\n")], None, cx)
    });
    let edited = buffer.read_with(cx, |buffer, _| buffer.text());
    let on_disk = fixture.disk_text(MAIN);
    let was_told_of_a_save = Arc::new(AtomicBool::new(false));
    server.handle_notification::<DidSaveTextDocument, _>({
        let was_told_of_a_save = was_told_of_a_save.clone();
        move |_, _| was_told_of_a_save.store(true, Ordering::SeqCst)
    });

    let checked = check_one(&session, MAIN, 60, cx).await;
    // `cargo check` reads the file on the disk, so it cannot confirm the text in the editor.
    assert_eq!(checked.status, CheckStatus::Incomplete);
    assert!(note(&checked).contains("unsaved edits"), "{checked:?}");
    assert!(
        note(&checked).contains("only on saved files"),
        "{checked:?}"
    );
    buffer.read_with(cx, |buffer, _| {
        assert_eq!(buffer.text(), edited);
        assert!(buffer.is_dirty());
    });
    assert_eq!(fixture.disk_text(MAIN), on_disk);
    assert!(!was_told_of_a_save.load(Ordering::SeqCst));
}

#[gpui::test]
async fn an_edit_during_the_check_starts_it_again(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = publishing_server(&fixture);
    let (project, session) = fixture.rust_project(cx).await;
    let (buffer, _editor) = open_in_editor(&project, MAIN, cx).await;
    let server = servers.next().await.unwrap();
    let task = check(&session, &[MAIN], 20, cx);
    wait(Duration::from_secs(3), cx);
    publish(&server, MAIN, Some(1), Vec::new());
    wait(Duration::from_millis(300), cx);
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "// mine\n")], None, cx)
    });
    let checked = finish(task, cx).await.remove(0);
    assert_eq!(checked.status, CheckStatus::Incomplete);
}

#[gpui::test]
async fn several_files_share_the_wait(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = publishing_server(&fixture);
    let (_project, session) = fixture.rust_project(cx).await;
    let missing = path!("/project/missing.rs");
    let task = check(&session, &[MAIN, OTHER, missing], 10, cx);
    wait(Duration::from_secs(11), cx);
    assert!(task.is_ready());
    let checked = finish(task, cx).await;
    assert_eq!(
        checked
            .iter()
            .map(|checked| (checked.file.as_str(), checked.status))
            .collect::<Vec<_>>(),
        [
            (MAIN, CheckStatus::Incomplete),
            (OTHER, CheckStatus::Incomplete),
            (missing, CheckStatus::Failed),
        ]
    );
    assert_eq!(checked[2].problems, None);
}

#[derive(Default)]
struct WindowServers {
    woken: usize,
    asleep: usize,
}
impl Global for WindowServers {}

fn close_window(project: &gpui::Entity<project::Project>, cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(WindowServers::default());
        let lsp_store = project.read(cx).lsp_store();
        lsp_store.update(cx, |lsp_store, cx| lsp_store.stop_all_language_servers(cx));
    });
}

#[gpui::test]
async fn servers_of_a_closed_window_wake_up_and_sleep_again(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = answering_server(&fixture, None, Vec::new());
    let (project, session) = fixture.rust_project(cx).await;
    close_window(&project, cx);
    cx.update(|cx| {
        cx.set_global(ClosedWindowServers {
            wake: |project, cx| {
                cx.global_mut::<WindowServers>().woken += 1;
                let lsp_store = project.read(cx).lsp_store();
                lsp_store.update(cx, |lsp_store, cx| {
                    lsp_store.restart_all_language_servers(cx)
                });
                true
            },
            sleep: |project, cx| {
                cx.global_mut::<WindowServers>().asleep += 1;
                let lsp_store = project.read(cx).lsp_store();
                lsp_store.update(cx, |lsp_store, cx| lsp_store.stop_all_language_servers(cx));
            },
        })
    });

    for _ in 0..2 {
        let checked = check_one(&session, MAIN, 60, cx).await;
        assert_eq!(checked.status, CheckStatus::Checked);
        wait(Duration::from_secs(9 * 60), cx);
        cx.read(|cx| {
            let servers = cx.global::<WindowServers>();
            assert_eq!((servers.woken, servers.asleep), (1, 0));
        });
    }
    wait(Duration::from_secs(2 * 60), cx);
    cx.read(|cx| {
        let servers = cx.global::<WindowServers>();
        assert_eq!((servers.woken, servers.asleep), (1, 1));
        assert!(
            !project
                .read(cx)
                .lsp_store()
                .read(cx)
                .starts_language_servers()
        );
    });
}

#[gpui::test]
async fn servers_that_the_user_stopped_stay_stopped(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = answering_server(&fixture, None, Vec::new());
    let (project, session) = fixture.rust_project(cx).await;
    close_window(&project, cx);
    for has_windows in [false, true] {
        if has_windows {
            cx.update(|cx| {
                cx.set_global(ClosedWindowServers {
                    wake: |_, _| false,
                    sleep: |_, _| panic!("nothing was woken"),
                })
            });
        }
        let checked = check_one(&session, MAIN, 60, cx).await;
        assert_eq!(checked.status, CheckStatus::NotReady);
        assert_eq!(checked.problems, None);
        assert!(note(&checked).contains("The user stopped"), "{checked:?}");
    }
}
