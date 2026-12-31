use super::*;
use crate::{
    open_files::OpenFile,
    routing::place_of,
    test_support::{Fixture, capabilities, open_in_editor, wait},
};
use fs::Fs as _;
use futures::channel::mpsc::UnboundedReceiver;
use gpui::TestAppContext;
use language::FakeLspAdapter;
use lsp::FakeLanguageServer;
use std::{path::Path, time::Duration};
use util::path;

const MAIN: &str = path!("/project/main.rs");
const OTHER: &str = path!("/project/other.rs");

fn server(fixture: &Fixture) -> UnboundedReceiver<FakeLanguageServer> {
    fixture.rust_server(FakeLspAdapter {
        capabilities: capabilities(),
        ..Default::default()
    })
}

/// Uses a file as a call does.
async fn use_file(session: &ToolSession, path: &str, cx: &mut TestAppContext) {
    let cx_of_call = &mut cx.to_async();
    let place = place_of(session, path, cx_of_call).await.unwrap();
    let file = OpenFile::open(place, cx_of_call).await.unwrap();
    cx.run_until_parked();
    drop(file);
    cx.run_until_parked();
}

/// The names of the files that are open in the project.
fn open_files(project: &Entity<Project>, cx: &mut TestAppContext) -> Vec<String> {
    cx.run_until_parked();
    project.read_with(cx, |project, cx| {
        project
            .opened_buffers(cx)
            .iter()
            .filter_map(|buffer| Some(buffer.read(cx).file()?.file_name(cx).to_string()))
            .collect()
    })
}

#[gpui::test]
async fn the_last_file_of_the_same_servers_stays_open_for_a_while(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = server(&fixture);
    let (project, session) = fixture.rust_project(cx).await;
    use_file(&session, path!("/project/notes.txt"), cx).await;
    assert!(open_files(&project, cx).is_empty(), "it needs no server");
    use_file(&session, MAIN, cx).await;
    wait(IDLE_TIME - Duration::from_secs(5), cx);
    use_file(&session, OTHER, cx).await;
    assert_eq!(open_files(&project, cx), ["other.rs"]);
    wait(IDLE_TIME - Duration::from_secs(5), cx);
    assert_eq!(open_files(&project, cx), ["other.rs"]);
    wait(Duration::from_secs(10), cx);
    assert!(open_files(&project, cx).is_empty());
}

#[gpui::test]
async fn a_kept_file_follows_the_disk(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = server(&fixture);
    let (project, session) = fixture.rust_project(cx).await;
    use_file(&session, MAIN, cx).await;
    fixture
        .fs
        .insert_file(MAIN, b"fn changed() {}\n".to_vec())
        .await;
    assert_eq!(open_files(&project, cx), ["main.rs"]);
    project.read_with(cx, |project, cx| {
        let buffer = project.opened_buffers(cx).remove(0);
        assert_eq!(buffer.read(cx).text(), "fn changed() {}\n");
        assert!(!is_unsaved(buffer.read(cx)));
    });

    fixture
        .fs
        .remove_file(Path::new(MAIN), fs::RemoveOptions::default())
        .await
        .unwrap();
    assert!(open_files(&project, cx).is_empty());
}

#[gpui::test]
async fn unsaved_edits_that_the_user_drops_are_gone(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = server(&fixture);
    let (project, session) = fixture.rust_project(cx).await;
    use_file(&session, MAIN, cx).await;
    let editor = open_in_editor(&project, MAIN, cx).await;
    editor.0.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "// an idea\n")], None, cx)
    });
    // A call in between must not take the file back.
    use_file(&session, MAIN, cx).await;
    assert_eq!(open_files(&project, cx), ["main.rs"]);
    cx.update(|_| drop(editor));
    assert!(open_files(&project, cx).is_empty());
}

#[gpui::test]
async fn files_close_with_their_worktree_session_and_project(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = server(&fixture);
    let (project, session) = fixture.rust_project(cx).await;
    let new_session = |cx: &mut TestAppContext| cx.update(|cx| SessionFiles::new(&session, cx));
    let (first, second) = (new_session(cx), new_session(cx));
    use_file(&session, MAIN, cx).await;
    drop(first);
    assert_eq!(open_files(&project, cx), ["main.rs"]);
    drop(second);
    assert!(open_files(&project, cx).is_empty());

    use_file(&session, MAIN, cx).await;
    let buffer = project.read_with(cx, |project, cx| {
        project.opened_buffers(cx).remove(0).downgrade()
    });
    project.update(cx, |project, cx| {
        let worktree = project.worktrees(cx).next().unwrap();
        project.remove_worktree(worktree.read(cx).id(), cx);
    });
    cx.run_until_parked();
    assert!(buffer.upgrade().is_none());

    let (project, session) = fixture.rust_project(cx).await;
    use_file(&session, MAIN, cx).await;
    let buffer = project.read_with(cx, |project, cx| {
        project.opened_buffers(cx).remove(0).downgrade()
    });
    cx.update(|_| drop(project));
    cx.run_until_parked();
    assert!(session.project.upgrade().is_none());
    assert!(buffer.upgrade().is_none());
}
