use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use editor::Editor;
use fs::{FakeFs, Fs as _, MTime};
use futures::{FutureExt as _, StreamExt as _, channel::mpsc};
use git::repository::repo_path;
use gpui::{
    Entity, KeyBinding, KeyUpEvent, Keystroke, TestAppContext, UpdateGlobal as _,
    VisualTestContext, px, size,
};
use language::Buffer;
use project::{Project, ProjectPath, trusted_worktrees};
use serde_json::json;
use settings::{ExtendingVec, SettingsContent, SettingsStore, SplicingVec};
use util::{path, rel_path::rel_path};
use workspace::{AppState, MultiWorkspace, Workspace};
use zed_actions::local_history::{PutLabel, RecentlyDeleted, ShowHistory, ShowProjectHistory};

use crate::{
    LocalHistory,
    dialogs::{PutLabelDialog, RecentlyDeletedDialog},
    history_view::{ChangeKind, LocalHistoryView, changed_files, revisions_of_rows, tree_rows},
    recorder::{BATCH_DELAY, now, read_unchanged},
    revert::{self, FileRevert},
    store::{
        Cause, Condition, FILE_NAME, HistoryStore, Limits, NewChange, NewLabel, NewVersion,
        Recorded, Scope, path_key,
    },
};

const DAY: i64 = 24 * 60 * 60 * 1000;

fn init(cx: &mut TestAppContext) -> Arc<FakeFs> {
    cx.update(|cx| {
        let app_state = AppState::test(cx);
        editor::init(cx);
        crate::init_with_file(app_state.fs.clone(), None, cx);
        app_state.fs.as_fake()
    })
}

async fn open_project(
    tree: serde_json::Value,
    cx: &mut TestAppContext,
) -> (Arc<FakeFs>, Entity<Project>) {
    let fs = init(cx);
    fs.insert_tree(path!("/project"), tree).await;
    let project = Project::test(fs.clone(), [path!("/project").as_ref()], cx).await;
    settle(cx);
    (fs, project)
}

/// Lets the watcher report and the changes on disk be handled.
fn settle(cx: &mut TestAppContext) {
    for _ in 0..3 {
        cx.run_until_parked();
        cx.executor().advance_clock(BATCH_DELAY * 2);
    }
    cx.run_until_parked();
}

fn change_settings(cx: &mut TestAppContext, change: impl FnOnce(&mut SettingsContent)) {
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| store.update_user_settings(cx, change));
    });
    settle(cx);
}

async fn open_buffer(
    project: &Entity<Project>,
    path: &str,
    cx: &mut TestAppContext,
) -> Entity<Buffer> {
    let buffer = project
        .update(cx, |project, cx| project.open_local_buffer(path, cx))
        .await
        .unwrap();
    cx.run_until_parked();
    buffer
}

fn edit(buffer: &Entity<Buffer>, text: &str, cx: &mut TestAppContext) {
    buffer.update(cx, |buffer, cx| {
        buffer.set_text(text, cx);
    });
}

async fn save(project: &Entity<Project>, buffer: &Entity<Buffer>, cx: &mut TestAppContext) {
    project
        .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
        .await
        .unwrap();
    settle(cx);
}

fn store(cx: &mut TestAppContext) -> Arc<HistoryStore> {
    cx.read(|cx| LocalHistory::global(cx).unwrap().read(cx).store.clone())
}

fn memory_store() -> HistoryStore {
    HistoryStore::new(None, mpsc::unbounded().0)
}

fn file_scope(path: &str) -> Scope {
    Scope {
        keys: vec![path_key(Path::new(path)).unwrap()],
        is_file: true,
    }
}

fn folder_scope(path: &str) -> Scope {
    Scope {
        is_file: false,
        ..file_scope(path)
    }
}

/// The versions of a file, the oldest first.
fn versions(store: &HistoryStore, path: &str) -> Vec<(Cause, Option<Vec<u8>>)> {
    let history = store.history(&file_scope(path)).unwrap();
    let Some(file) = history.files.first() else {
        return Vec::new();
    };
    let mut versions = file
        .contents()
        .map(|(revision, content)| {
            let cause = history
                .revisions
                .iter()
                .find(|shown| shown.id == revision)
                .unwrap()
                .cause;
            (
                cause,
                content.map(|content| store.content(content).unwrap()),
            )
        })
        .collect::<Vec<_>>();
    versions.reverse();
    versions
}

fn version(cause: Cause, text: &str) -> (Cause, Option<Vec<u8>>) {
    (cause, Some(text.as_bytes().to_vec()))
}

fn labels(store: &HistoryStore, path: &str) -> Vec<String> {
    let history = store.history(&folder_scope(path)).unwrap();
    history
        .revisions
        .into_iter()
        .rev()
        .filter(|revision| matches!(revision.cause, Cause::Label | Cause::Action))
        .filter_map(|revision| revision.label)
        .collect()
}

fn record(store: &HistoryStore, time: i64, path: &str, content: Option<&[u8]>) -> usize {
    store
        .record(
            &mut NewChange::new(time, Cause::Saved),
            &[NewVersion {
                path: PathBuf::from(path),
                content: content.map(<[u8]>::to_vec),
                condition: Condition::Changed,
                is_new: false,
            }],
            &[],
        )
        .unwrap()
        .versions
}

/// Does not compress.
fn noise(seed: u64, size: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..size)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        })
        .collect()
}

#[gpui::test]
async fn test_a_file_without_git_is_kept_at_each_step(cx: &mut TestAppContext) {
    let (fs, project) = open_project(json!({ "a.txt": "one" }), cx).await;
    let file = path!("/project/a.txt");

    let buffer = open_buffer(&project, file, cx).await;
    settle(cx);
    edit(&buffer, "two", cx);
    save(&project, &buffer, cx).await;
    fs.insert_file(file, b"three".to_vec()).await;
    settle(cx);

    let deletion = project.update(cx, |project, cx| {
        let path = project.find_project_path(file, cx).unwrap();
        project.trash_file(path, cx).unwrap()
    });
    deletion.await.unwrap();
    settle(cx);

    let store = store(cx);
    assert_eq!(
        versions(&store, file),
        [
            version(Cause::Opened, "one"),
            version(Cause::Saved, "two"),
            version(Cause::External, "three"),
            (Cause::Deleted, None),
        ]
    );
    let deleted = store
        .deleted_files(&folder_scope(path!("/project")))
        .unwrap();
    assert_eq!(deleted.len(), 1);
    assert_eq!(store.content(deleted[0].content).unwrap(), b"three");
}

#[gpui::test]
async fn test_files_that_differ_from_git_are_kept_before_anything_happens(cx: &mut TestAppContext) {
    let fs = init(cx);
    fs.insert_tree(
        path!("/project"),
        json!({ ".git": {}, "changed.txt": "my work", "same.txt": "same", "new.txt": "new" }),
    )
    .await;
    fs.set_head_and_index_for_repo(
        path!("/project/.git").as_ref(),
        &[
            ("changed.txt", "old".to_string()),
            ("same.txt", "same".to_string()),
        ],
    );
    let project = Project::test(fs.clone(), [path!("/project").as_ref()], cx).await;
    settle(cx);

    let store = store(cx);
    assert_eq!(
        versions(&store, path!("/project/changed.txt")),
        [version(Cause::DifferentFromGit, "my work")]
    );
    assert_eq!(
        versions(&store, path!("/project/new.txt")),
        [version(Cause::DifferentFromGit, "new")]
    );
    assert!(versions(&store, path!("/project/same.txt")).is_empty());

    // Another program deletes it. The watcher can only tell that it is gone.
    fs.remove_file(path!("/project/changed.txt").as_ref(), Default::default())
        .await
        .unwrap();
    settle(cx);
    assert_eq!(
        versions(&store, path!("/project/changed.txt")).last(),
        Some(&(Cause::External, None))
    );

    // Git has the old content of this file, but the first edit keeps it here as well.
    let buffer = open_buffer(&project, path!("/project/same.txt"), cx).await;
    settle(cx);
    assert!(versions(&store, path!("/project/same.txt")).is_empty());
    edit(&buffer, "edited", cx);
    save(&project, &buffer, cx).await;
    assert_eq!(
        versions(&store, path!("/project/same.txt")),
        [
            version(Cause::BeforeChange, "same"),
            version(Cause::Saved, "edited"),
        ]
    );
}

#[gpui::test]
async fn test_a_label_is_put_before_git_discards_changes(cx: &mut TestAppContext) {
    let fs = init(cx);
    fs.insert_tree(path!("/project"), json!({ ".git": {}, "a.txt": "my work" }))
        .await;
    fs.set_head_and_index_for_repo(
        path!("/project/.git").as_ref(),
        &[("a.txt", "committed".to_string())],
    );
    let project = Project::test(fs, [path!("/project").as_ref()], cx).await;
    settle(cx);

    let repository = project.read_with(cx, |project, cx| {
        let git_store = project.git_store().read(cx);
        git_store.repositories().values().next().unwrap().clone()
    });
    let discard = repository.update(cx, |repository, cx| {
        repository.checkout_files(Some("HEAD"), vec![repo_path("a.txt")], cx)
    });
    settle(cx);
    discard.await.unwrap();
    settle(cx);

    let store = store(cx);
    assert_eq!(labels(&store, path!("/project")), ["Before Git Discard"]);
    let file = path!("/project/a.txt");
    assert_eq!(
        versions(&store, file),
        [
            version(Cause::DifferentFromGit, "my work"),
            version(Cause::External, "committed"),
        ]
    );
    let history = store.history(&file_scope(file)).unwrap();
    let causes = history
        .revisions
        .iter()
        .map(|revision| revision.cause)
        .collect::<Vec<_>>();
    assert_eq!(
        causes,
        [Cause::External, Cause::Action, Cause::DifferentFromGit]
    );
}

#[gpui::test]
async fn test_some_files_are_never_kept(cx: &mut TestAppContext) {
    let fs = init(cx);
    let tree = |content: &str| {
        json!({
            ".git": { "config": content },
            ".gitignore": "ignored/\n",
            ".env": content,
            "excluded": { "a.txt": content },
            "ignored": { "a.txt": content },
            "keys": { "server.pem": content },
            "large.txt": content.repeat(2000),
            "plain.txt": content,
        })
    };
    fs.insert_tree(path!("/project"), tree("old")).await;
    fs.insert_tree(path!("/elsewhere"), json!({ "a.txt": "old" }))
        .await;
    change_settings(cx, |settings| {
        settings.project.worktree.file_scan_exclusions =
            Some(SplicingVec::from(vec!["**/excluded".to_string()]));
        settings.project.worktree.private_files = Some(ExtendingVec::from(vec![
            "**/.env*".to_string(),
            "**/*.pem".to_string(),
        ]));
        settings
            .local_history
            .get_or_insert_default()
            .maximum_file_size_kb = Some(1);
    });
    let project = Project::test(fs.clone(), [path!("/project").as_ref()], cx).await;
    settle(cx);

    for file in [
        "plain.txt",
        ".env",
        "keys/server.pem",
        "ignored/a.txt",
        "excluded/a.txt",
        "large.txt",
        ".git/config",
    ] {
        let path = PathBuf::from(path!("/project")).join(file);
        let buffer = open_buffer(&project, path.to_str().unwrap(), cx).await;
        edit(
            &buffer,
            &"changed".repeat(if file == "large.txt" { 2000 } else { 1 }),
            cx,
        );
        save(&project, &buffer, cx).await;
    }
    let outside = open_buffer(&project, path!("/elsewhere/a.txt"), cx).await;
    edit(&outside, "changed", cx);
    save(&project, &outside, cx).await;
    fs.insert_tree(path!("/project"), tree("changed again"))
        .await;
    settle(cx);

    let store = store(cx);
    assert_eq!(
        versions(&store, path!("/project/plain.txt")).last(),
        Some(&version(Cause::External, "changed again"))
    );
    let kept = store.history(&folder_scope(path!("/project"))).unwrap();
    let kept = kept
        .files
        .iter()
        .map(|file| file.path.file_name().unwrap().to_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(kept, [".gitignore", "plain.txt"]);
    assert_eq!(store.count("files"), 2);
}

#[gpui::test]
async fn test_a_project_is_kept_only_when_it_is_trusted(cx: &mut TestAppContext) {
    let fs = init(cx);
    cx.update(|cx| trusted_worktrees::init(Default::default(), cx));
    fs.insert_tree(path!("/project"), json!({ "a.txt": "one" }))
        .await;
    let project = Project::test_with_worktree_trust(fs, [path!("/project").as_ref()], cx).await;
    settle(cx);
    let buffer = open_buffer(&project, path!("/project/a.txt"), cx).await;
    edit(&buffer, "two", cx);
    save(&project, &buffer, cx).await;
    let store = store(cx);
    assert_eq!(store.count("versions"), 0);
    assert_eq!(store.count("contents"), 0);
}

#[gpui::test]
async fn test_nothing_is_kept_while_it_is_switched_off(cx: &mut TestAppContext) {
    let (_, project) = open_project(json!({ "a.txt": "one" }), cx).await;
    let file = path!("/project/a.txt");
    let buffer = open_buffer(&project, file, cx).await;
    settle(cx);
    change_settings(cx, |settings| {
        settings.local_history.get_or_insert_default().enabled = Some(false);
    });
    edit(&buffer, "two", cx);
    save(&project, &buffer, cx).await;
    let store = store(cx);
    // What was kept before stays.
    assert_eq!(versions(&store, file), [version(Cause::Opened, "one")]);

    change_settings(cx, |settings| {
        settings.local_history.get_or_insert_default().enabled = Some(true);
    });
    edit(&buffer, "three", cx);
    save(&project, &buffer, cx).await;
    assert_eq!(
        versions(&store, file),
        [
            version(Cause::Opened, "one"),
            version(Cause::BeforeChange, "two"),
            version(Cause::Saved, "three"),
        ]
    );
}

#[gpui::test]
async fn test_the_history_follows_a_renamed_file(cx: &mut TestAppContext) {
    let (fs, project) = open_project(json!({ "src": { "a.txt": "one" } }), cx).await;
    let buffer = open_buffer(&project, path!("/project/src/a.txt"), cx).await;
    settle(cx);
    edit(&buffer, "two", cx);
    save(&project, &buffer, cx).await;

    let renamed = project.update(cx, |project, cx| {
        let path = project
            .find_project_path(path!("/project/src/a.txt"), cx)
            .unwrap();
        let entry = project.entry_for_path(&path, cx).unwrap().id;
        let new_path = ProjectPath {
            worktree_id: path.worktree_id,
            path: rel_path("src/b.txt").into(),
        };
        project.rename_entry(entry, new_path, cx)
    });
    renamed.await.unwrap();
    settle(cx);

    let store = store(cx);
    assert!(versions(&store, path!("/project/src/a.txt")).is_empty());
    let kept = [
        version(Cause::Opened, "one"),
        version(Cause::Saved, "two"),
        version(Cause::Renamed, "two"),
    ];
    assert_eq!(versions(&store, path!("/project/src/b.txt")), kept);

    // Another program renames the folder.
    fs.rename(
        path!("/project/src").as_ref(),
        path!("/project/lib").as_ref(),
        Default::default(),
    )
    .await
    .unwrap();
    settle(cx);
    assert_eq!(
        versions(&store, path!("/project/lib/b.txt"))[..kept.len()],
        kept
    );
    assert!(
        store
            .deleted_files(&folder_scope(path!("/project")))
            .unwrap()
            .is_empty()
    );
}

#[gpui::test]
async fn test_a_thousand_changes_are_one_moment(cx: &mut TestAppContext) {
    let tree = |content: &str| {
        let files = (0..1000)
            .map(|index| (format!("{index}.txt"), format!("{content} {index}").into()))
            .collect::<serde_json::Map<String, serde_json::Value>>();
        json!({ "files": files })
    };
    let (fs, _project) = open_project(tree("old"), cx).await;
    fs.insert_tree(path!("/project"), tree("new")).await;
    settle(cx);

    let store = store(cx);
    assert_eq!(store.count("versions"), 1000);
    let moments = store.count("changes");
    assert!(moments <= 5, "{moments} moments");
}

#[gpui::test]
async fn test_two_projects_with_the_same_file(cx: &mut TestAppContext) {
    let (fs, project) = open_project(json!({ "a.txt": "one" }), cx).await;
    let other_project = Project::test(fs, [path!("/project").as_ref()], cx).await;
    settle(cx);
    let file = path!("/project/a.txt");
    let buffer = open_buffer(&project, file, cx).await;
    let _other_buffer = open_buffer(&other_project, file, cx).await;
    settle(cx);
    edit(&buffer, "two", cx);
    save(&project, &buffer, cx).await;
    assert_eq!(
        versions(&store(cx), file),
        [version(Cause::Opened, "one"), version(Cause::Saved, "two")]
    );
}

#[gpui::test]
async fn test_a_revert_keeps_unsaved_edits_and_is_one_step_of_undo(cx: &mut TestAppContext) {
    let (fs, project) = open_project(json!({ "a.txt": "one\r\n1\r\n" }), cx).await;
    let file = path!("/project/a.txt");
    let buffer = open_buffer(&project, file, cx).await;
    settle(cx);
    edit(&buffer, "two\n2\n", cx);
    save(&project, &buffer, cx).await;
    edit(&buffer, "not saved\n", cx);

    let problems = cx.update(|cx| {
        let files = vec![FileRevert {
            path: PathBuf::from(file),
            content: Some(b"one\r\n1\r\n".to_vec()),
        }];
        revert::revert(project, files, "Revert to one".to_string(), cx)
    });
    settle(cx);
    assert_eq!(problems.await, Vec::<String>::new());
    settle(cx);

    assert_eq!(fs.load_bytes(file.as_ref()).await.unwrap(), b"one\r\n1\r\n");
    buffer.read_with(cx, |buffer, _| {
        assert_eq!(buffer.text(), "one\n1\n");
        assert!(!buffer.is_dirty());
    });
    assert_eq!(
        versions(&store(cx), file),
        [
            version(Cause::Opened, "one\r\n1\r\n"),
            version(Cause::Saved, "two\r\n2\r\n"),
            version(Cause::Unsaved, "not saved\r\n"),
            version(Cause::Reverted, "one\r\n1\r\n"),
        ]
    );
    buffer.update(cx, |buffer, cx| {
        buffer.undo(cx);
        assert_eq!(buffer.text(), "not saved\n");
    });
}

#[gpui::test]
async fn test_files_come_back_byte_for_byte(cx: &mut TestAppContext) {
    let (fs, project) = open_project(json!({}), cx).await;
    let contents: [(&str, &[u8]); 5] = [
        ("windows.txt", b"one\r\ntwo\r\n"),
        ("mixed.txt", b"one\r\ntwo\nthree\r\n"),
        ("latin.txt", b"caf\xe9 au lait, cr\xe8me br\xfbl\xe9e\r\n"),
        ("mark.txt", b"\xef\xbb\xbfone\n"),
        ("image.bin", b"\x00\x01\xff\xfe\r\n\x00"),
    ];
    for (name, content) in contents {
        fs.insert_file(
            PathBuf::from(path!("/project")).join(name),
            content.to_vec(),
        )
        .await;
    }
    settle(cx);
    let mut buffers = Vec::new();
    for (name, _) in contents {
        let path = PathBuf::from(path!("/project")).join(name);
        if name != "image.bin" {
            buffers.push(open_buffer(&project, path.to_str().unwrap(), cx).await);
        }
        fs.insert_file(&path, b"something else\n".to_vec()).await;
    }
    settle(cx);

    let store = store(cx);
    let files = contents
        .iter()
        .map(|(name, _)| {
            let path = PathBuf::from(path!("/project")).join(name);
            let kept = versions(&store, path.to_str().unwrap());
            FileRevert {
                content: kept[0].1.clone(),
                path,
            }
        })
        .collect();
    let problems = cx.update(|cx| revert::revert(project, files, "Revert".to_string(), cx));
    settle(cx);
    assert_eq!(problems.await, Vec::<String>::new());
    settle(cx);
    for (name, content) in contents {
        let path = PathBuf::from(path!("/project")).join(name);
        assert_eq!(fs.load_bytes(&path).await.unwrap(), content, "{name}");
    }
}

async fn open_workspace(
    tree: serde_json::Value,
    cx: &mut TestAppContext,
) -> (Arc<FakeFs>, Entity<Workspace>, &mut VisualTestContext) {
    let (fs, project) = open_project(tree, cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    (fs, workspace, cx)
}

#[gpui::test]
async fn test_the_project_is_reverted_from_its_view(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = open_workspace(json!({ "src": {} }), cx).await;
    let changed = path!("/project/src/changed.txt");
    let deleted = path!("/project/src/deleted.txt");
    let added = path!("/project/src/added.txt");
    fs.insert_file(changed, b"old\nsame\n".to_vec()).await;
    fs.insert_file(deleted, b"deleted\n".to_vec()).await;
    settle(cx);
    let first_revision = store(cx)
        .history(&folder_scope(path!("/project")))
        .unwrap()
        .revisions[0]
        .id;
    fs.insert_file(changed, b"new\nsame\n".to_vec()).await;
    fs.insert_file(added, b"added\n".to_vec()).await;
    fs.remove_file(deleted.as_ref(), Default::default())
        .await
        .unwrap();
    settle(cx);

    cx.dispatch_action(ShowProjectHistory);
    settle(cx);
    let view = workspace.read_with(cx, |workspace, cx| {
        workspace.active_item_as::<LocalHistoryView>(cx).unwrap()
    });
    view.update_in(cx, |view, window, cx| {
        assert!(view.revisions().len() >= 2);
        view.select_for_test(first_revision, window, cx);
        let kinds = view
            .changed()
            .iter()
            .map(|file| (file.path.clone(), file.kind))
            .collect::<Vec<_>>();
        assert_eq!(
            kinds,
            [
                (PathBuf::from(added), ChangeKind::Added),
                (PathBuf::from(changed), ChangeKind::Changed),
                (PathBuf::from(deleted), ChangeKind::Deleted),
            ]
        );
    });
    settle(cx);
    let editor = view.read_with(cx, |view, _| view.diff_editor().unwrap());
    editor.read_with(cx, |editor, cx| {
        assert_eq!(editor.rhs_editor().read(cx).text(cx), "added\n");
    });

    view.update_in(cx, |view, window, cx| view.revert_for_test(window, cx));
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Revert");
    settle(cx);

    assert_eq!(
        fs.load_bytes(changed.as_ref()).await.unwrap(),
        b"old\nsame\n"
    );
    assert_eq!(fs.load_bytes(deleted.as_ref()).await.unwrap(), b"deleted\n");
    assert!(!fs.is_file(added.as_ref()).await);
    // The revert can be reverted as well.
    assert_eq!(
        versions(&store(cx), added),
        [version(Cause::External, "added\n"), (Cause::Deleted, None)]
    );
}

#[gpui::test]
async fn test_a_hunk_is_reverted_from_the_view(cx: &mut TestAppContext) {
    let text = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n";
    let (_, workspace, cx) = open_workspace(json!({ "a.txt": text }), cx).await;
    let file = path!("/project/a.txt");
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
    let buffer = open_buffer(&project, file, cx).await;
    settle(cx);
    edit(&buffer, &text.replace("two", "2").replace("nine", "9"), cx);
    save(&project, &buffer, cx).await;

    let entry_id = project.read_with(cx, |project, cx| {
        let path = project.find_project_path(file, cx).unwrap();
        project.entry_for_path(&path, cx).unwrap().id.to_proto()
    });
    cx.dispatch_action(ShowHistory {
        entry_id: Some(entry_id),
    });
    settle(cx);
    let view = workspace.read_with(cx, |workspace, cx| {
        workspace.active_item_as::<LocalHistoryView>(cx).unwrap()
    });
    assert_eq!(view.read_with(cx, |view, _| view.message()), None);
    let editor = view.read_with(cx, |view, cx| {
        view.diff_editor().unwrap().read(cx).rhs_editor().clone()
    });

    for (width, is_wide) in [(560., false), (1400., true)] {
        cx.simulate_resize(size(px(width), px(700.)));
        cx.run_until_parked();
        let revisions = cx
            .debug_bounds("local-history-revisions")
            .expect("the versions are drawn");
        let diff = cx
            .debug_bounds("local-history-diff")
            .expect("the difference is drawn");
        if is_wide {
            assert!(revisions.right() <= diff.left());
        } else {
            assert!(revisions.bottom() <= diff.top());
            assert_eq!(revisions.size.width, diff.size.width);
        }
    }

    let hunks = editor.update(cx, |editor, cx| {
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        snapshot.diff_hunks().collect::<Vec<_>>()
    });
    assert_eq!(hunks.len(), 2);
    editor.update_in(cx, |editor: &mut Editor, window, cx| {
        editor.apply_restore(vec![hunks[0].clone()], window, cx);
    });
    cx.run_until_parked();
    buffer.read_with(cx, |buffer, _| {
        assert_eq!(buffer.text(), text.replace("nine", "9"));
    });
}

#[gpui::test]
async fn test_a_deleted_file_comes_back_after_a_question(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = open_workspace(json!({}), cx).await;
    let file = path!("/project/a.txt");
    fs.insert_file(file, b"mine".to_vec()).await;
    settle(cx);
    fs.remove_file(file.as_ref(), Default::default())
        .await
        .unwrap();
    settle(cx);

    let restore = |cx: &mut VisualTestContext| {
        let dialog = workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<RecentlyDeletedDialog>(cx).unwrap()
        });
        dialog.update_in(cx, |dialog, window, cx| {
            assert_eq!(dialog.shown_files(), [PathBuf::from(file)]);
            dialog.restore_selected(window, cx);
        });
        cx.run_until_parked();
    };

    // Something else took its place while the dialog was open.
    cx.dispatch_action(RecentlyDeleted);
    cx.run_until_parked();
    fs.insert_file(file, b"other".to_vec()).await;
    restore(cx);
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    settle(cx);
    assert_eq!(fs.load_bytes(file.as_ref()).await.unwrap(), b"other");

    fs.remove_file(file.as_ref(), Default::default())
        .await
        .unwrap();
    settle(cx);
    cx.dispatch_action(RecentlyDeleted);
    cx.run_until_parked();
    restore(cx);
    settle(cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(fs.load_bytes(file.as_ref()).await.unwrap(), b"other");
}

#[gpui::test]
async fn test_tab_reaches_the_buttons_of_put_label(cx: &mut TestAppContext) {
    let (_, workspace, cx) = open_workspace(json!({ "a.txt": "one" }), cx).await;
    cx.update(|_, cx| {
        cx.bind_keys([
            KeyBinding::new("tab", menu::SelectNext, None),
            KeyBinding::new("enter", menu::Confirm, None),
        ]);
    });
    settle(cx);
    let is_open = |cx: &mut VisualTestContext| {
        workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<PutLabelDialog>(cx).is_some()
        })
    };
    // A focused button is pressed when the key is let go.
    let put = |label: &str, keys: &str, cx: &mut VisualTestContext| {
        cx.dispatch_action(PutLabel);
        cx.run_until_parked();
        cx.simulate_input(label);
        cx.simulate_keystrokes(keys);
        cx.simulate_keystrokes("enter");
        cx.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse("enter").unwrap(),
        });
        settle(cx);
    };

    put("Unwanted", "tab", cx);
    assert!(!is_open(cx));
    put("Wanted", "tab tab", cx);
    assert!(!is_open(cx));
    assert_eq!(labels(&store(cx), path!("/project")), ["Wanted"]);
}

#[gpui::test]
async fn test_a_label_of_the_user(cx: &mut TestAppContext) {
    let (_, project) = open_project(json!({ "a.txt": "one" }), cx).await;
    cx.update(|cx| {
        let history = LocalHistory::global(cx).unwrap();
        history.update(cx, |history, cx| {
            history
                .put_label(&project, "Before lunch".to_string(), cx)
                .unwrap();
        });
    });
    settle(cx);
    let store = store(cx);
    assert_eq!(labels(&store, path!("/project")), ["Before lunch"]);
    assert_eq!(labels(&store, path!("/project/src")), ["Before lunch"]);
    assert!(labels(&store, path!("/other")).is_empty());
}

#[test]
fn test_a_version_keeps_what_the_encoding_of_the_file_cannot_hold() {
    let written = |text| {
        crate::recorder::encode(
            text,
            language::LineEnding::Unix,
            encoding_rs::WINDOWS_1252,
            false,
        )
    };
    assert_eq!(written("café\n"), b"caf\xe9\n");
    assert_eq!(written("café → new\n"), "café → new\n".as_bytes());
}

#[test]
fn test_the_same_content_is_stored_once() {
    let store = memory_store();
    assert_eq!(record(&store, 1, "/p/a.txt", Some(b"same")), 1);
    assert_eq!(record(&store, 2, "/p/a.txt", Some(b"same")), 0);
    assert_eq!(record(&store, 3, "/p/b.txt", Some(b"same")), 1);
    assert_eq!(record(&store, 4, "/p/a.txt", Some(b"other")), 1);
    assert_eq!(record(&store, 5, "/p/a.txt", Some(b"same")), 1);
    assert_eq!(store.count("versions"), 4);
    assert_eq!(store.count("contents"), 2);

    // Deleting one of the files leaves the content that the other one needs.
    store
        .delete(Some(&[path_key(Path::new("/p/a.txt")).unwrap()]))
        .unwrap();
    assert_eq!(store.count("contents"), 1);
    assert_eq!(
        versions(&store, "/p/b.txt"),
        [version(Cause::Saved, "same")]
    );
}

#[test]
fn test_a_save_takes_the_place_of_the_report_of_the_watcher() {
    let store = memory_store();
    let new_version = || NewVersion {
        path: PathBuf::from("/p/a.txt"),
        content: Some(b"text".to_vec()),
        condition: Condition::Changed,
        is_new: true,
    };
    for cause in [Cause::External, Cause::Saved, Cause::External] {
        store
            .record(&mut NewChange::new(1000, cause), &[new_version()], &[])
            .unwrap();
    }
    assert_eq!(
        versions(&store, "/p/a.txt"),
        [version(Cause::Saved, "text")]
    );
    assert_eq!(store.count("changes"), 1);
}

#[test]
fn test_old_versions_are_deleted() {
    let store = memory_store();
    let limits = Limits {
        days: 5,
        maximum_size: u64::MAX,
    };
    record(&store, 0, "/p/a.txt", Some(b"first"));
    record(&store, 0, "/p/b.txt", Some(b"still the same"));
    record(&store, 3 * DAY, "/p/a.txt", Some(b"second"));
    // It is seen again when the project is opened, so it is not old.
    record(&store, 4 * DAY, "/p/b.txt", Some(b"still the same"));
    store.clean_up(limits, 5 * DAY + 1).unwrap();
    assert_eq!(
        versions(&store, "/p/a.txt"),
        [version(Cause::Saved, "second")]
    );
    assert_eq!(
        versions(&store, "/p/b.txt"),
        [version(Cause::Saved, "still the same")]
    );
    assert_eq!(store.count("contents"), 2);

    store.clean_up(limits, 20 * DAY).unwrap();
    for table in ["versions", "contents", "files", "changes"] {
        assert_eq!(store.count(table), 0, "{table}");
    }
}

#[test]
fn test_the_oldest_versions_go_when_the_history_is_too_large() {
    let store = memory_store();
    let now = now();
    for index in 0..40 {
        let content = noise(index, 100 * 1024);
        record(
            &store,
            now + index as i64,
            &format!("/p/{index}.bin"),
            Some(&content),
        );
    }
    let maximum_size = 1024 * 1024;
    assert!(store.used_bytes().unwrap() > maximum_size);
    store
        .clean_up(
            Limits {
                days: 5,
                maximum_size,
            },
            now,
        )
        .unwrap();
    assert!(store.used_bytes().unwrap() <= maximum_size);
    assert!(versions(&store, "/p/0.bin").is_empty());
    assert_eq!(versions(&store, "/p/39.bin").len(), 1);
}

#[test]
fn test_a_damaged_file_is_put_aside() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(FILE_NAME);
    std::fs::write(&path, vec![b'x'; 10_000]).unwrap();
    let (notices, mut new_notices) = mpsc::unbounded();
    let store = HistoryStore::new(Some(path.clone()), notices);

    assert_eq!(record(&store, now(), "/p/a.txt", Some(b"text")), 1);
    assert_eq!(
        versions(&store, "/p/a.txt"),
        [version(Cause::Saved, "text")]
    );
    let aside = folder.path().join("damaged-history.sqlite");
    assert_eq!(std::fs::read(&aside).unwrap(), vec![b'x'; 10_000]);
    let notice = new_notices.next().now_or_never().flatten().unwrap();
    assert!(notice.contains("damaged"), "{notice}");
    drop(store);

    // The new one is a real file, which the next start reads.
    let store = HistoryStore::new(Some(path), mpsc::unbounded().0);
    assert_eq!(versions(&store, "/p/a.txt").len(), 1);
    store.delete(None).unwrap();
    assert_eq!(store.count("versions"), 0);
    assert!(!aside.exists());
}

#[test]
fn test_a_label_waits_for_the_first_change() {
    let store = memory_store();
    let label = NewLabel {
        time: 1,
        cause: Cause::Action,
        text: "Before the Agent's Changes".to_string(),
        scopes: vec![path_key(Path::new("/p")).unwrap()],
    };
    let record_with_label = |path: &str| -> Recorded {
        store
            .record(
                &mut NewChange::new(2, Cause::Saved),
                &[NewVersion {
                    path: PathBuf::from(path),
                    content: Some(b"text".to_vec()),
                    condition: Condition::Changed,
                    is_new: false,
                }],
                &[&label],
            )
            .unwrap()
    };
    assert!(record_with_label("/other/a.txt").used_labels.is_empty());
    assert_eq!(record_with_label("/p/a.txt").used_labels, [0]);
    // The content is known, so there is no change that the label could be for.
    assert!(record_with_label("/p/a.txt").used_labels.is_empty());

    let history = store.history(&folder_scope("/p")).unwrap();
    let causes = history
        .revisions
        .iter()
        .map(|revision| revision.cause)
        .collect::<Vec<_>>();
    assert_eq!(causes, [Cause::Saved, Cause::Action]);
}

#[test]
fn test_a_folder_shows_what_is_different_now() {
    let store = memory_store();
    record(&store, 1, "/p/src/deep/changed.txt", Some(b"old"));
    record(&store, 1, "/p/deleted.txt", Some(b"deleted"));
    record(&store, 1, "/p/same.txt", Some(b"same"));
    record(&store, 1, "/project/other.txt", Some(b"other"));
    let moment = store.history(&folder_scope("/p")).unwrap().revisions[0].id;
    record(&store, 2, "/p/src/deep/changed.txt", Some(b"new"));
    record(&store, 2, "/p/deleted.txt", None);

    let history = store.history(&folder_scope("/p")).unwrap();
    assert_eq!(history.files.len(), 3);
    let changed = changed_files(&history.files, moment);
    let rows = tree_rows(&changed, &[PathBuf::from("/p")])
        .into_iter()
        .map(|row| {
            let kind = row.file.map(|file| changed[file].kind);
            (row.name.to_string(), row.depth, kind)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            ("src/deep".to_string(), 0, None),
            ("changed.txt".to_string(), 1, Some(ChangeKind::Changed)),
            ("deleted.txt".to_string(), 0, Some(ChangeKind::Deleted)),
        ]
    );
}

#[test]
fn test_the_history_of_a_selection_follows_the_lines() {
    let text = |lines: &[&str]| Some(lines.join("\n") + "\n");
    let current = text(&["new", "a", "b2", "c"]).unwrap();
    let versions = [
        (5, text(&["new", "a", "b2", "c"])),
        // Only a line above the selection is different.
        (4, text(&["a", "b2", "c"])),
        (3, text(&["a", "b", "c"])),
        (2, text(&["x", "y", "a", "b", "c"])),
        (1, text(&["x", "y", "a", "b0", "c"])),
    ];
    let mut shown = revisions_of_rows(&current, 2..3, &versions)
        .into_iter()
        .collect::<Vec<_>>();
    shown.sort_unstable();
    assert_eq!(shown, [1, 2, 4]);
}

#[gpui::test]
async fn test_a_file_that_changes_while_it_is_read_is_read_again(_cx: &mut TestAppContext) {
    let time = |seconds| MTime::from_seconds_and_nanos(seconds, 0);
    let read = |times: Vec<u64>| {
        let mut times = times.into_iter();
        let mut reads = 0;
        read_unchanged(
            move || {
                let metadata = times.next().map(|seconds| (time(seconds), 4));
                async move { anyhow::Ok(metadata) }.boxed()
            },
            move || {
                reads += 1;
                let content = format!("rea{reads}").into_bytes();
                async move { anyhow::Ok(content) }.boxed()
            },
        )
    };
    assert_eq!(read(vec![1, 1]).await.unwrap().unwrap(), b"rea1");
    assert_eq!(read(vec![1, 2, 2, 2]).await.unwrap().unwrap(), b"rea2");
    // It never comes to rest, so nothing is kept. The watcher reports it again.
    assert_eq!(read(vec![1, 2, 3, 4, 5, 6]).await.unwrap(), None);
    assert_eq!(read(Vec::new()).await.unwrap(), None);
}

#[gpui::test]
async fn test_revisions_are_searched_and_written_as_a_patch(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = open_workspace(json!({ "src": {} }), cx).await;
    let file = path!("/project/src/notes.txt");
    fs.insert_file(file, b"first needle\n".to_vec()).await;
    settle(cx);
    fs.insert_file(file, b"second\n".to_vec()).await;
    settle(cx);

    cx.dispatch_action(ShowProjectHistory);
    settle(cx);
    let view = workspace.read_with(cx, |workspace, cx| {
        workspace.active_item_as::<LocalHistoryView>(cx).unwrap()
    });
    let count = view.read_with(cx, |view, _| view.revisions().len());

    view.update_in(cx, |view, window, cx| {
        view.search_for_test("needle", window, cx)
    });
    settle(cx);
    let found = view.read_with(cx, |view, _| view.revisions().to_vec());
    assert!(!found.is_empty() && found.len() < count, "{found:?}");

    view.update_in(cx, |view, window, cx| {
        view.create_patch_for_test(window, cx)
    });
    cx.run_until_parked();
    cx.simulate_new_path_selection(|_| Some(PathBuf::from(path!("/project/changes.patch"))));
    settle(cx);

    let patch = fs
        .load(path!("/project/changes.patch").as_ref())
        .await
        .unwrap();
    assert!(patch.contains("+++ b/src/notes.txt\n"), "{patch}");
    assert!(patch.contains("-first needle\n"), "{patch}");
    assert!(patch.contains("+second\n"), "{patch}");
}
