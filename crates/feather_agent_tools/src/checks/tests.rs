use super::*;
use crate::{
    ClosedWindowServers,
    test_support::{
        CHECK_TOKEN, Fixture, add_worktree, call, capabilities, finish, open_in_editor, problem,
        publish, repository, wait,
    },
};
use futures::{channel::mpsc::UnboundedReceiver, future};
use gpui::{Global, TestAppContext, UpdateGlobal as _};
use language::{FakeLspAdapter, Language, LanguageConfig, LanguageMatcher};
use lsp::{FakeLanguageServer, notification::DidSaveTextDocument};
use settings::SettingsStore;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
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
    // Each call has changed the text and taken the change back.
    publish(&server, MAIN, Some(4), Vec::new());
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
    publish(&server, MAIN, Some(2), Vec::new());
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

#[gpui::test]
async fn errors_of_the_check_in_other_files_leave_a_doubt(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = answering_server(&fixture, Some(CHECK_TOKEN), Vec::new());
    let (_project, session) = fixture.rust_project(cx).await;
    let task = check(&session, &[MAIN, OTHER], 60, cx);
    let mut server = servers.next().await.unwrap();
    wait(Duration::from_secs(2), cx);
    server.receive_notification::<DidSaveTextDocument>().await;
    server.start_progress(CHECK_TOKEN).await;
    // The crate of this file is broken, so the compiler does not get to those that need it.
    let error = || {
        vec![problem(
            0,
            3..8,
            lsp::DiagnosticSeverity::ERROR,
            "it does not compile",
        )]
    };
    publish(&server, OTHER, None, error());
    server.end_progress(CHECK_TOKEN);
    let checked = finish(task, cx).await;
    assert_eq!(checked[0].status, CheckStatus::Incomplete);
    assert!(
        note(&checked[0]).contains(&format!("at errors in {OTHER}, so this file can")),
        "{:?}",
        checked[0]
    );
    // The errors of the file itself leave no doubt about it.
    assert_eq!(checked[1].status, CheckStatus::Checked);
    assert_eq!(checked[1].problems.as_ref().unwrap().len(), 1);

    for name in ["a", "b", "c"] {
        let path = format!("{}{name}.rs", path!("/elsewhere/"));
        publish(&server, &path, None, error());
    }
    cx.run_until_parked();
    let task = check(&session, &[MAIN], 60, cx);
    wait(Duration::from_secs(2), cx);
    server.start_progress(CHECK_TOKEN).await;
    server.end_progress(CHECK_TOKEN);
    let checked = finish(task, cx).await.remove(0);
    assert_eq!(checked.status, CheckStatus::Incomplete);
    assert!(note(&checked).contains("and 1 more"), "{checked:?}");
}

#[gpui::test]
async fn problems_sent_before_the_project_was_loaded_do_not_count(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = publishing_server(&fixture);
    let (_project, session) = fixture.rust_project(cx).await;
    let task = check(&session, &[MAIN], 60, cx);
    let server = servers.next().await.unwrap();
    wait(Duration::from_millis(300), cx);
    publish(&server, MAIN, Some(0), Vec::new());
    cx.run_until_parked();
    server.start_progress("loading").await;
    wait(Duration::from_secs(10), cx);
    server.end_progress("loading");
    wait(Duration::from_secs(10), cx);
    assert!(!task.is_ready());

    // It gets the text again, and now it knows the project.
    publish(
        &server,
        MAIN,
        Some(2),
        vec![problem(
            0,
            3..7,
            lsp::DiagnosticSeverity::ERROR,
            "found later",
        )],
    );
    let checked = finish(task, cx).await.remove(0);
    assert_eq!(checked.status, CheckStatus::Checked);
    assert_eq!(checked.problems.unwrap()[0].message, "found later");
}

#[gpui::test]
async fn a_server_without_versions_gets_more_time_and_a_note(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = publishing_server(&fixture);
    let (_project, session) = fixture.rust_project(cx).await;
    let task = check(&session, &[MAIN], 60, cx);
    let server = servers.next().await.unwrap();
    wait(Duration::from_secs(2), cx);
    publish(&server, MAIN, None, Vec::new());
    wait(Duration::from_secs(4), cx);
    assert!(!task.is_ready());
    publish(
        &server,
        MAIN,
        None,
        vec![problem(
            0,
            3..7,
            lsp::DiagnosticSeverity::ERROR,
            "the second step",
        )],
    );
    wait(Duration::from_secs(4), cx);
    assert!(!task.is_ready());
    let checked = finish(task, cx).await.remove(0);
    assert_eq!(checked.status, CheckStatus::Checked);
    assert_eq!(checked.problems.as_ref().unwrap().len(), 1);
    assert!(
        note(&checked).contains("publisher does not say when it is done"),
        "{checked:?}"
    );
}

#[gpui::test]
async fn a_change_on_the_disk_during_the_check_is_checked_as_well(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = answering_server(&fixture, None, Vec::new());
    let (project, session) = fixture.rust_project(cx).await;
    let (buffer, _editor) = open_in_editor(&project, MAIN, cx).await;
    let _server = servers.next().await.unwrap();
    let task = check(&session, &[MAIN], 60, cx);
    wait(Duration::from_millis(500), cx);
    fixture.fs.pause_events();
    fixture
        .fs
        .insert_file(MAIN, b"fn changed() {}\n".to_vec())
        .await;
    let checked = finish(task, cx).await.remove(0);
    assert_eq!(checked.status, CheckStatus::Checked);
    assert_eq!(
        buffer.read_with(cx, |buffer, _| buffer.text()),
        "fn changed() {}\n"
    );
}

#[gpui::test]
async fn a_file_that_no_module_includes_was_not_checked(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut unlinked = problem(
        0,
        0..2,
        lsp::DiagnosticSeverity::HINT,
        "This file is not included anywhere in the module tree",
    );
    unlinked.code = Some(lsp::NumberOrString::String(UNLINKED_FILE.to_string()));
    let _servers = answering_server(&fixture, None, vec![unlinked]);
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
    assert_eq!(checked.status, CheckStatus::Incomplete);
    assert!(
        note(&checked).contains("no module or crate includes it"),
        "{checked:?}"
    );
}

/// Shows work with every answer, which ends some time after it.
fn working_server(fixture: &Fixture, work: Duration) -> UnboundedReceiver<FakeLanguageServer> {
    fixture.rust_server(FakeLspAdapter {
        name: "answerer",
        capabilities: lsp::ServerCapabilities {
            diagnostic_provider: Some(lsp::DiagnosticServerCapabilities::Options(
                lsp::DiagnosticOptions::default(),
            )),
            ..capabilities()
        },
        initializer: Some(Box::new(move |server| {
            let progress = server.clone();
            server.set_request_handler::<lsp::request::DocumentDiagnosticRequest, _, _>(
                move |_, cx| {
                    let progress = progress.clone();
                    async move {
                        progress.start_progress("analyzing").await;
                        cx.spawn(async move |cx| {
                            cx.background_executor().timer(work).await;
                            progress.end_progress("analyzing");
                        })
                        .detach();
                        Ok(answer(Vec::new()))
                    }
                },
            );
        })),
        ..Default::default()
    })
}

#[gpui::test]
async fn a_server_that_keeps_working_confirms_nothing(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = working_server(&fixture, Duration::from_secs(2));
    let (_project, session) = fixture.rust_project(cx).await;
    let checked = check_one(&session, MAIN, 30, cx).await;
    assert_eq!(checked.status, CheckStatus::Incomplete, "{checked:?}");
}

#[gpui::test]
async fn work_for_the_answer_itself_does_no_harm(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = working_server(&fixture, Duration::from_millis(100));
    let (_project, session) = fixture.rust_project(cx).await;
    let checked = check_one(&session, MAIN, 30, cx).await;
    assert_eq!(checked.status, CheckStatus::Checked, "{checked:?}");
}

/// Passes questions on to TypeScript, which finds these problems. Sends nothing on its own.
fn typescript_server(
    fixture: &Fixture,
    semantic: serde_json::Value,
) -> UnboundedReceiver<FakeLanguageServer> {
    fixture.rust_server(FakeLspAdapter {
        name: "vtsls",
        capabilities: capabilities(),
        initializer: Some(Box::new(move |server| {
            let semantic = semantic.clone();
            server.set_request_handler::<lsp::request::ExecuteCommand, _, _>(move |params, _| {
                assert_eq!(params.command, "typescript.tsserverRequest");
                assert_eq!(params.arguments[1], json!({ "file": MAIN }));
                let is_semantic = params.arguments[0] == "semanticDiagnosticsSync";
                future::ready(Ok(Some(if is_semantic {
                    semantic.clone()
                } else {
                    json!({ "type": "response", "success": true, "body": [] })
                })))
            });
        })),
        ..Default::default()
    })
}

#[gpui::test]
async fn a_clean_typescript_file_is_confirmed_by_an_answer(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = typescript_server(&fixture, json!({ "type": "response", "body": [] }));
    let (_project, session) = fixture.rust_project(cx).await;
    for _ in 0..2 {
        let checked = check_one(&session, MAIN, 30, cx).await;
        assert_eq!(checked.status, CheckStatus::Checked, "{checked:?}");
        assert_eq!(checked.problems, Some(Vec::new()));
        assert_eq!(checked.note, None);
    }
}

#[gpui::test]
async fn the_problems_of_typescript_must_have_arrived(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = typescript_server(
        &fixture,
        json!({ "type": "response", "body": [
            { "start": { "line": 2, "offset": 9 }, "code": 2322, "category": "error" },
            { "start": { "line": 1, "offset": 1 }, "code": 80001, "category": "suggestion" },
        ] }),
    );
    let (_project, session) = fixture.rust_project(cx).await;
    let task = check(&session, &[MAIN], 60, cx);
    let server = servers.next().await.unwrap();
    wait(Duration::from_secs(3), cx);
    // The syntax is fine, and the types come later.
    publish(&server, MAIN, None, Vec::new());
    wait(Duration::from_secs(15), cx);
    assert!(!task.is_ready());
    let mut wrong_type = problem(1, 8..11, lsp::DiagnosticSeverity::ERROR, "a wrong type");
    wrong_type.code = Some(lsp::NumberOrString::Number(2322));
    publish(&server, MAIN, None, vec![wrong_type]);
    let checked = finish(task, cx).await.remove(0);
    assert_eq!(checked.status, CheckStatus::Checked);
    assert_eq!(checked.problems.unwrap()[0].message, "a wrong type");
}

#[gpui::test]
async fn a_cancelled_answer_of_typescript_is_no_answer(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = typescript_server(&fixture, json!({ "type": "cancelled" }));
    let (_project, session) = fixture.rust_project(cx).await;
    let checked = check_one(&session, MAIN, 10, cx).await;
    assert_eq!(checked.status, CheckStatus::Incomplete);
}

#[gpui::test]
async fn the_csharp_server_must_have_loaded_the_projects(cx: &mut TestAppContext) {
    enum ProjectsLoaded {}
    impl lsp::notification::Notification for ProjectsLoaded {
        type Params = Option<serde_json::Value>;
        const METHOD: &'static str = "workspace/projectInitializationComplete";
    }

    let fixture = Fixture::new(cx);
    let mut servers = fixture.rust_server(FakeLspAdapter {
        name: "roslyn",
        capabilities: lsp::ServerCapabilities {
            diagnostic_provider: Some(lsp::DiagnosticServerCapabilities::Options(
                lsp::DiagnosticOptions::default(),
            )),
            ..capabilities()
        },
        initializer: Some(Box::new(|server| {
            server.set_request_handler::<lsp::request::DocumentDiagnosticRequest, _, _>(|_, _| {
                future::ready(Ok(answer(Vec::new())))
            });
        })),
        ..Default::default()
    });
    let (_project, session) = fixture.rust_project(cx).await;
    let checked = check_one(&session, MAIN, 10, cx).await;
    assert_eq!(checked.status, CheckStatus::NotReady);
    assert!(
        note(&checked).contains("has not loaded the projects"),
        "{checked:?}"
    );

    let server = servers.next().await.unwrap();
    server.notify::<ProjectsLoaded>(None);
    let checked = check_one(&session, MAIN, 10, cx).await;
    assert_eq!(checked.status, CheckStatus::Checked);
}

#[gpui::test]
async fn the_server_of_c_is_asked_for_a_new_look(cx: &mut TestAppContext) {
    enum Change {}
    impl lsp::notification::Notification for Change {
        type Params = serde_json::Value;
        const METHOD: &'static str = "textDocument/didChange";
    }

    let fixture = Fixture::new(cx);
    let mut servers = fixture.rust_server(FakeLspAdapter {
        name: "clangd",
        capabilities: capabilities(),
        ..Default::default()
    });
    let (project, session) = fixture.rust_project(cx).await;
    let _editor = open_in_editor(&project, MAIN, cx).await;
    let mut server = servers.next().await.unwrap();
    let task = check(&session, &[MAIN], 30, cx);
    wait(Duration::from_secs(2), cx);
    let change = server.receive_notification::<Change>().await;
    assert_eq!(change["textDocument"]["version"], 1);
    assert_eq!(change["wantDiagnostics"], true);
    assert_eq!(change["forceRebuild"], true);
    assert_eq!(
        change["contentChanges"][0]["range"],
        json!({ "start": { "line": 0, "character": 0 }, "end": { "line": 3, "character": 0 } })
    );
    publish(&server, MAIN, Some(1), Vec::new());
    let checked = finish(task, cx).await.remove(0);
    assert_eq!(checked.status, CheckStatus::Checked, "{checked:?}");
}

/// vtsls ends itself after a change without a range.
#[gpui::test]
async fn the_text_is_sent_again_as_an_editor_changes_it(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = publishing_server(&fixture);
    let (project, session) = fixture.rust_project(cx).await;
    let _editor = open_in_editor(&project, MAIN, cx).await;
    let mut server = servers.next().await.unwrap();
    let task = check(&session, &[MAIN], 30, cx);
    wait(Duration::from_secs(2), cx);
    let end = lsp::Position::new(3, 0);
    for (range_end, text) in [(end, "\n"), (lsp::Position::new(4, 0), "")] {
        let change = server
            .receive_notification::<lsp::notification::DidChangeTextDocument>()
            .await;
        let [change] = change.content_changes.as_slice() else {
            panic!("one change at a time");
        };
        assert_eq!(change.range, Some(lsp::Range::new(end, range_end)));
        assert_eq!(change.text, text);
    }
    publish(&server, MAIN, Some(2), Vec::new());
    let checked = finish(task, cx).await.remove(0);
    assert_eq!(checked.status, CheckStatus::Checked, "{checked:?}");
}

/// Checks a file while its server ends.
async fn check_until_the_server_dies(
    session: &ToolSession,
    file: &str,
    servers: &mut UnboundedReceiver<FakeLanguageServer>,
    cx: &mut TestAppContext,
) -> CheckedFile {
    let task = check(session, &[file], 900, cx);
    let server = servers.next().await.unwrap();
    wait(Duration::from_secs(5), cx);
    assert!(!task.is_ready());
    server.crash();
    wait(Duration::from_secs(1), cx);
    assert!(task.is_ready(), "nothing is left to wait for");
    finish(task, cx).await.remove(0)
}

fn assert_no_server_starts(servers: &mut UnboundedReceiver<FakeLanguageServer>) {
    assert!(servers.next().now_or_never().flatten().is_none());
}

#[gpui::test]
async fn a_server_that_dies_is_started_again_once(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = publishing_server(&fixture);
    let (project, session) = fixture.rust_project(cx).await;
    let checked = check_until_the_server_dies(&session, MAIN, &mut servers, cx).await;
    assert_eq!(checked.status, CheckStatus::NotReady);
    for part in [
        "publisher has ended unexpectedly",
        "The next call starts it",
    ] {
        assert!(note(&checked).contains(part), "{checked:?}");
    }

    let checked = check_until_the_server_dies(&session, MAIN, &mut servers, cx).await;
    let parts = ["publisher has ended again", "Restart All Servers"];
    for part in parts {
        assert!(note(&checked).contains(part), "{checked:?}");
    }
    let checked = check_one(&session, OTHER, 900, cx).await;
    for part in parts {
        assert!(note(&checked).contains(part), "{checked:?}");
    }
    assert_no_server_starts(&mut servers);

    // What the note says has to help, also when the tools have let go of all files.
    for pause in [Duration::ZERO, Duration::from_secs(11 * 60)] {
        wait(pause, cx);
        project.update(cx, |project, cx| {
            let lsp_store = project.lsp_store();
            lsp_store.update(cx, |lsp_store, cx| {
                lsp_store.restart_all_language_servers(cx)
            });
        });
        cx.run_until_parked();
        for expected in ["has ended unexpectedly", "has ended again"] {
            let checked = check_until_the_server_dies(&session, MAIN, &mut servers, cx).await;
            assert!(note(&checked).contains(expected), "{checked:?}");
        }
    }
}

#[gpui::test]
async fn a_server_that_works_again_gets_another_chance(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = publishing_server(&fixture);
    let (_project, session) = fixture.rust_project(cx).await;
    for _ in 0..4 {
        let task = check(&session, &[MAIN], 60, cx);
        let server = servers.next().await.unwrap();
        wait(Duration::from_secs(3), cx);
        publish(&server, MAIN, None, Vec::new());
        let checked = finish(task, cx).await.remove(0);
        assert_eq!(checked.status, CheckStatus::Checked, "{checked:?}");
        server.crash();
        cx.run_until_parked();
    }
}

#[gpui::test]
async fn a_dead_server_that_the_user_stops_stays_stopped(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = publishing_server(&fixture);
    let (project, session) = fixture.rust_project(cx).await;
    let (buffer, _editor) = open_in_editor(&project, MAIN, cx).await;
    check_until_the_server_dies(&session, MAIN, &mut servers, cx).await;
    project
        .update(cx, |project, cx| {
            let lsp_store = project.lsp_store();
            lsp_store.update(cx, |lsp_store, cx| {
                lsp_store.stop_language_servers_for_buffers(vec![buffer], HashSet::default(), cx)
            })
        })
        .await
        .unwrap();
    let checked = check_one(&session, MAIN, 900, cx).await;
    assert!(note(&checked).contains("was stopped"), "{checked:?}");
    assert_no_server_starts(&mut servers);
}

#[gpui::test]
async fn a_dead_server_of_a_loaded_worktree_gets_other_advice(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = publishing_server(&fixture);
    repository(&fixture, path!("/repo")).await;
    add_worktree(&fixture, path!("/repo"), "feature", path!("/feature")).await;
    let project = fixture.open(&[path!("/repo")], cx).await;
    let session = fixture.session(&project);
    let file = path!("/feature/main.rs");
    check_until_the_server_dies(&session, file, &mut servers, cx).await;
    let checked = check_until_the_server_dies(&session, file, &mut servers, cx).await;
    assert!(note(&checked).contains("has ended again"), "{checked:?}");
    assert!(!note(&checked).contains("Restart All"), "{checked:?}");
    assert!(note(&checked).contains("10 minutes"), "{checked:?}");

    // What the note says has to be true.
    wait(Duration::from_secs(11 * 60), cx);
    check_until_the_server_dies(&session, file, &mut servers, cx).await;
}

#[gpui::test]
async fn the_other_servers_answer_when_one_dies(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = publishing_server(&fixture);
    let _answering = answering_server(
        &fixture,
        None,
        vec![problem(
            1,
            8..11,
            lsp::DiagnosticSeverity::ERROR,
            "a wrong type",
        )],
    );
    let (_project, session) = fixture.rust_project(cx).await;
    let task = check(&session, &[MAIN], 900, cx);
    let server = servers.next().await.unwrap();
    wait(Duration::from_millis(300), cx);
    server.crash();
    wait(Duration::from_secs(10), cx);
    assert!(task.is_ready());
    let checked = finish(task, cx).await.remove(0);
    assert_eq!(checked.status, CheckStatus::Incomplete);
    assert_eq!(checked.checked_by, ["answerer"]);
    assert!(
        note(&checked).contains("publisher has ended unexpectedly"),
        "{checked:?}"
    );
    assert_eq!(checked.problems.unwrap()[0].message, "a wrong type");
}

fn companion(fixture: &Fixture) -> UnboundedReceiver<FakeLanguageServer> {
    fixture.rust_server(FakeLspAdapter {
        name: "tailwindcss-language-server",
        capabilities: capabilities(),
        ..Default::default()
    })
}

#[gpui::test]
async fn a_companion_may_stay_silent(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _answering = answering_server(&fixture, None, Vec::new());
    let _companion = companion(&fixture);
    let (_project, session) = fixture.rust_project(cx).await;
    for file in [MAIN, OTHER] {
        let checked = check_one(&session, file, 30, cx).await;
        assert_eq!(checked.status, CheckStatus::Checked, "{checked:?}");
        assert_eq!(checked.checked_by, ["answerer"]);
        assert_eq!(checked.problems, Some(Vec::new()));
        assert!(
            note(&checked).contains("tailwindcss-language-server had nothing to say"),
            "{checked:?}"
        );
    }
}

#[gpui::test]
async fn a_companion_that_dies_is_not_needed(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _answering = answering_server(&fixture, None, Vec::new());
    let mut companions = companion(&fixture);
    let (_project, session) = fixture.rust_project(cx).await;
    let task = check(&session, &[MAIN], 900, cx);
    let server = companions.next().await.unwrap();
    wait(Duration::from_millis(300), cx);
    server.crash();
    let checked = finish(task, cx).await.remove(0);
    assert_eq!(checked.status, CheckStatus::Checked, "{checked:?}");
    assert!(
        note(&checked).contains("tailwindcss-language-server has ended"),
        "{checked:?}"
    );
}

#[gpui::test]
async fn tailwind_is_needed_where_the_project_uses_it(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _answering = answering_server(&fixture, None, Vec::new());
    let _companion = companion(&fixture);
    let (_project, session) = fixture.rust_project(cx).await;
    let package = r#"{ "devDependencies": { "tailwindcss": "4.1.0" } }"#;
    // Outside of the working copy.
    let outside = path!("/package.json");
    fixture
        .fs
        .insert_file(outside, package.as_bytes().to_vec())
        .await;
    let folder = path!("/project/src");
    fixture
        .fs
        .insert_tree(folder, json!({ "deep": { "style.rs": "fn style() {}\n" } }))
        .await;
    cx.run_until_parked();
    let file = path!("/project/src/deep/style.rs");
    let checked = check_one(&session, file, 20, cx).await;
    assert_eq!(checked.status, CheckStatus::Checked, "{checked:?}");

    let mut has_waited_for_the_start = false;
    for (sign, text) in [
        (path!("/project/package.json"), package),
        (
            path!("/project/src/tailwind.config.ts"),
            "export default {}",
        ),
        (file, "@tailwind base;"),
        (file, "@import \"tailwindcss\";"),
        (file, "@import 'tailwindcss/theme';"),
    ] {
        fixture.fs.insert_file(sign, text.as_bytes().to_vec()).await;
        cx.run_until_parked();
        let task = check(&session, &[file], 120, cx);
        wait(Duration::from_secs(9), cx);
        assert!(!task.is_ready(), "{sign}: {text}");
        // It never says that it has loaded a project, so it gets time for its start as well.
        wait(
            Duration::from_secs(if has_waited_for_the_start { 4 } else { 25 }),
            cx,
        );
        has_waited_for_the_start = true;
        assert!(task.is_ready(), "{sign}: {text}");
        let checked = finish(task, cx).await.remove(0);
        assert_eq!(checked.status, CheckStatus::Checked, "{sign}: {text}");
        assert_eq!(checked.checked_by, ["answerer"]);
        assert!(
            note(&checked).contains("tailwindcss-language-server said nothing about this text"),
            "{checked:?}"
        );
        if sign == file {
            fixture
                .fs
                .insert_file(file, b"fn style() {}\n".to_vec())
                .await;
        } else {
            fixture
                .fs
                .remove_file(Path::new(sign), fs::RemoveOptions::default())
                .await
                .unwrap();
        }
        cx.run_until_parked();
    }
    let checked = check_one(&session, file, 20, cx).await;
    assert_eq!(checked.status, CheckStatus::Checked, "{checked:?}");
}

/// Answers as the server of Tailwind: half a second after the last file was opened or changed, for
/// that file only, and not at all as long as `is_broken` is set. It looks at that again only when a
/// file is opened.
fn tailwind_server(
    fixture: &Fixture,
    is_broken: Arc<AtomicBool>,
) -> UnboundedReceiver<FakeLanguageServer> {
    enum ProjectInitialized {}
    impl lsp::notification::Notification for ProjectInitialized {
        type Params = Option<serde_json::Value>;
        const METHOD: &'static str = "@/tailwindCSS/projectInitialized";
    }

    fixture.rust_server(FakeLspAdapter {
        name: "tailwindcss-language-server",
        capabilities: lsp::ServerCapabilities {
            text_document_sync: Some(lsp::TextDocumentSyncCapability::Kind(
                lsp::TextDocumentSyncKind::FULL,
            )),
            ..Default::default()
        },
        initializer: Some(Box::new(move |server| {
            let is_loaded = Arc::new(AtomicBool::new(false));
            let last = Arc::new(AtomicUsize::new(0));
            let answer = {
                let server = server.clone();
                let is_loaded = is_loaded.clone();
                move |uri: lsp::Uri, cx: AsyncApp| {
                    let number = last.fetch_add(1, Ordering::SeqCst) + 1;
                    let (server, last, is_loaded) =
                        (server.clone(), last.clone(), is_loaded.clone());
                    cx.spawn(async move |cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(500))
                            .await;
                        if last.load(Ordering::SeqCst) == number && is_loaded.load(Ordering::SeqCst)
                        {
                            server.notify::<lsp::notification::PublishDiagnostics>(
                                lsp::PublishDiagnosticsParams {
                                    uri,
                                    diagnostics: Vec::new(),
                                    version: None,
                                },
                            );
                        }
                    })
                    .detach();
                }
            };
            server.handle_notification::<lsp::notification::DidOpenTextDocument, _>({
                let answer = answer.clone();
                let server = server.clone();
                let is_broken = is_broken.clone();
                move |params, cx| {
                    if !is_loaded.load(Ordering::SeqCst) {
                        is_loaded.store(!is_broken.load(Ordering::SeqCst), Ordering::SeqCst);
                        server.notify::<ProjectInitialized>(None);
                    }
                    answer(params.text_document.uri, cx);
                }
            });
            server.handle_notification::<lsp::notification::DidChangeTextDocument, _>(
                move |params, cx| answer(params.text_document.uri, cx),
            );
        })),
        ..Default::default()
    })
}

async fn use_tailwind(fixture: &Fixture, cx: &mut TestAppContext) {
    fixture
        .fs
        .insert_file(path!("/project/tailwind.config.js"), b"{}".to_vec())
        .await;
    cx.run_until_parked();
}

#[gpui::test]
async fn tailwind_is_asked_for_one_file_after_the_other(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _answering = answering_server(&fixture, None, Vec::new());
    let _tailwind = tailwind_server(&fixture, Arc::default());
    let (_project, session) = fixture.rust_project(cx).await;
    use_tailwind(&fixture, cx).await;
    // The second time the files are open already.
    for _ in 0..2 {
        let task = check(&session, &[MAIN, OTHER], 120, cx);
        wait(Duration::from_secs(9), cx);
        assert!(task.is_ready());
        for mut checked in finish(task, cx).await {
            checked.checked_by.sort();
            assert_eq!(checked.status, CheckStatus::Checked, "{checked:?}");
            assert_eq!(
                checked.checked_by,
                ["answerer", "tailwindcss-language-server"]
            );
        }
    }
}

#[gpui::test]
async fn a_tailwind_that_gave_up_does_not_cost_the_wait(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let is_broken = Arc::new(AtomicBool::new(true));
    let _answering = answering_server(&fixture, None, Vec::new());
    let _tailwind = tailwind_server(&fixture, is_broken.clone());
    let (project, session) = fixture.rust_project(cx).await;
    use_tailwind(&fixture, cx).await;
    let (_, _editor) = open_in_editor(&project, MAIN, cx).await;
    let task = check(&session, &[MAIN], 120, cx);
    wait(Duration::from_secs(9), cx);
    assert!(!task.is_ready());
    wait(Duration::from_secs(4), cx);
    assert!(task.is_ready());
    let checked = finish(task, cx).await.remove(0);
    assert_eq!(checked.status, CheckStatus::Checked, "{checked:?}");
    assert_eq!(checked.checked_by, ["answerer"]);
    assert!(note(&checked).contains("can be missing"), "{checked:?}");

    // Someone mends the CSS file. The next question makes the server try again.
    is_broken.store(false, Ordering::SeqCst);
    let mut checked = check_one(&session, MAIN, 120, cx).await;
    checked.checked_by.sort();
    assert_eq!(
        checked.checked_by,
        ["answerer", "tailwindcss-language-server"]
    );
}

#[gpui::test]
async fn a_saved_file_wakes_a_tailwind_that_gave_up(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let is_broken = Arc::new(AtomicBool::new(true));
    let _tailwind = tailwind_server(&fixture, is_broken.clone());
    let (project, _session) = fixture.rust_project(cx).await;
    let (buffer, _editor) = open_in_editor(&project, MAIN, cx).await;
    wait(Duration::from_secs(1), cx);
    let has_spoken = |cx: &mut TestAppContext| {
        project.read_with(cx, |project, cx| {
            let lsp_store = project.lsp_store().read(cx);
            lsp_store
                .language_server_statuses()
                .any(|(id, _)| lsp_store.last_publish(id, Path::new(MAIN)).count > 0)
        })
    };
    assert!(!has_spoken(cx));
    is_broken.store(false, Ordering::SeqCst);
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "// mended\n")], None, cx)
    });
    wait(Duration::from_secs(1), cx);
    assert!(!has_spoken(cx));
    project
        .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
        .await
        .unwrap();
    wait(Duration::from_secs(1), cx);
    assert!(has_spoken(cx));
}

#[gpui::test]
async fn a_save_is_no_news_for_a_tailwind_without_a_project(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let closed = Arc::new(AtomicUsize::new(0));
    let _companion = fixture.rust_server(FakeLspAdapter {
        name: "tailwindcss-language-server",
        capabilities: capabilities(),
        initializer: Some(Box::new({
            let closed = closed.clone();
            move |server| {
                let closed = closed.clone();
                server.handle_notification::<lsp::notification::DidCloseTextDocument, _>(
                    move |_, _| {
                        closed.fetch_add(1, Ordering::SeqCst);
                    },
                );
            }
        })),
        ..Default::default()
    });
    let (project, _session) = fixture.rust_project(cx).await;
    let (buffer, _editor) = open_in_editor(&project, MAIN, cx).await;
    cx.run_until_parked();
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "// new\n")], None, cx));
    project
        .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
        .await
        .unwrap();
    wait(Duration::from_secs(1), cx);
    assert_eq!(closed.load(Ordering::SeqCst), 0);
}

#[gpui::test]
async fn a_tailwind_that_cannot_start_is_missed_where_it_is_used(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _answering = answering_server(&fixture, None, Vec::new());
    let _companion = fixture.rust_server(FakeLspAdapter {
        name: "tailwindcss-language-server",
        capabilities: capabilities(),
        initializer: Some(Box::new(|server| {
            server.set_request_handler::<lsp::request::Initialize, _, _>(|_, _| {
                future::ready(Err(anyhow::anyhow!("no memory")))
            });
        })),
        ..Default::default()
    });
    let (_project, session) = fixture.rust_project(cx).await;
    let checked = check_one(&session, MAIN, 30, cx).await;
    assert_eq!(checked.status, CheckStatus::Checked, "{checked:?}");
    fixture
        .fs
        .insert_file(path!("/project/tailwind.config.js"), b"{}".to_vec())
        .await;
    let checked = check_one(&session, MAIN, 30, cx).await;
    assert_eq!(checked.status, CheckStatus::Incomplete);
    assert!(note(&checked).contains("no memory"), "{checked:?}");
}

#[gpui::test]
async fn a_companion_that_has_spoken_once_is_needed(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _answering = answering_server(&fixture, None, Vec::new());
    let mut companions = fixture.rust_server(FakeLspAdapter {
        name: "package-version-server",
        capabilities: capabilities(),
        ..Default::default()
    });
    let (project, session) = fixture.rust_project(cx).await;
    let _editor = open_in_editor(&project, MAIN, cx).await;
    let server = companions.next().await.unwrap();
    publish(&server, OTHER, None, Vec::new());
    cx.run_until_parked();

    let checked = check_one(&session, MAIN, 20, cx).await;
    assert_eq!(checked.status, CheckStatus::Incomplete);
    assert_eq!(checked.checked_by, ["answerer"]);
    assert!(
        note(&checked).contains("package-version-server has said nothing about this text"),
        "{checked:?}"
    );

    let task = check(&session, &[MAIN], 60, cx);
    wait(Duration::from_secs(3), cx);
    publish(&server, MAIN, None, Vec::new());
    let mut checked = finish(task, cx).await.remove(0);
    checked.checked_by.sort();
    assert_eq!(checked.status, CheckStatus::Checked);
    assert_eq!(checked.checked_by, ["answerer", "package-version-server"]);
}

#[gpui::test]
async fn a_companion_alone_checks_nothing(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _companion = companion(&fixture);
    let (_project, session) = fixture.rust_project(cx).await;
    let checked = check_one(&session, MAIN, 30, cx).await;
    assert_eq!(checked.status, CheckStatus::NoLanguageServer);
    assert_eq!(checked.problems, None);
}

#[gpui::test]
async fn a_companion_that_cannot_start_is_not_needed(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _answering = answering_server(&fixture, None, Vec::new());
    let _companion = fixture.rust_server(FakeLspAdapter {
        name: "package-version-server",
        capabilities: capabilities(),
        initializer: Some(Box::new(|server| {
            server.set_request_handler::<lsp::request::Initialize, _, _>(|_, _| {
                future::ready(Err(anyhow::anyhow!("no runtime library.")))
            });
        })),
        ..Default::default()
    });
    let (_project, session) = fixture.rust_project(cx).await;
    let checked = check_one(&session, MAIN, 30, cx).await;
    assert_eq!(checked.status, CheckStatus::Checked, "{checked:?}");
    assert_eq!(checked.checked_by, ["answerer"]);
    for part in [
        "package-version-server could not start",
        "no runtime library",
    ] {
        assert!(note(&checked).contains(part), "{checked:?}");
    }
}

/// Feather does this when it loads a language for the first time.
fn change_settings(cx: &mut TestAppContext) {
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store
                .set_extension_settings(
                    settings::ExtensionsSettingsContent {
                        all_languages: Default::default(),
                    },
                    cx,
                )
                .unwrap();
        });
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn a_file_of_another_language_does_not_stop_the_servers(cx: &mut TestAppContext) {
    let data = path!("/project/data.json");
    let fixture = Fixture::new(cx);
    let mut servers = answering_server(&fixture, None, Vec::new());
    let languages = &fixture.app_state.languages;
    languages.add(Arc::new(Language::new(
        LanguageConfig {
            name: "JSON".into(),
            matcher: Arc::new(LanguageMatcher {
                path_suffixes: vec!["json".into()],
                ..Default::default()
            }),
            ..Default::default()
        },
        None,
    )));
    let mut data_servers = languages.register_fake_lsp(
        "JSON",
        FakeLspAdapter {
            name: "data",
            capabilities: capabilities(),
            ..Default::default()
        },
    );
    let (_project, session) = fixture.rust_project(cx).await;
    fixture.fs.insert_file(data, b"{}".to_vec()).await;
    cx.run_until_parked();

    for _ in 0..2 {
        let checked = check_one(&session, MAIN, 30, cx).await;
        assert_eq!(checked.status, CheckStatus::Checked, "{checked:?}");
        change_settings(cx);
        check_one(&session, data, 5, cx).await;
        change_settings(cx);
    }
    for servers in [&mut servers, &mut data_servers] {
        assert!(servers.next().await.is_some());
        assert_no_server_starts(servers);
    }
}

#[gpui::test]
async fn a_private_file_is_not_checked(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = answering_server(&fixture, None, Vec::new());
    let (_project, session) = fixture.rust_project(cx).await;
    let secret = path!("/project/.env.rs");
    fixture.fs.insert_file(secret, b"KEY=1".to_vec()).await;
    let checked = check_one(&session, secret, 30, cx).await;
    assert_eq!(checked.status, CheckStatus::Failed);
    assert_eq!(checked.problems, None);
    assert!(note(&checked).contains("`private_files`"), "{checked:?}");
}
