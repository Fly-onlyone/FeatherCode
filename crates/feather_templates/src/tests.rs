use std::{cell::Cell, rc::Rc, sync::Arc};

use editor::{Editor, MultiBufferOffset};
use fs::FakeFs;
use gpui::{
    App, Entity, KeyBinding, KeyUpEvent, Keystroke, Task, TestAppContext, VisualTestContext, Window,
};
use project::{Project, ProjectPath, WorktreeId};
use serde_json::json;
use task::{TaskVariables, VariableName};
use util::{path, rel_path::rel_path};
use workspace::{AppState, MultiWorkspace, Workspace, notifications::NotificationId};

use super::*;

async fn open_project(
    tree: serde_json::Value,
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, Arc<FakeFs>, &mut VisualTestContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        editor::init(cx);
        init(app_state.fs.clone(), cx);
        app_state
    });
    let fs = app_state.fs.as_fake();
    fs.insert_tree(path!("/root"), tree).await;
    let project = Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
    project.read_with(cx, |project, _| {
        project.languages().add(language::rust_lang());
    });
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    cx.run_until_parked();
    (workspace, fs, cx)
}

fn worktree_id(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> WorktreeId {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .project()
            .read(cx)
            .visible_worktrees(cx)
            .next()
            .expect("a project folder")
            .read(cx)
            .id()
    })
}

async fn open_file(workspace: &Entity<Workspace>, name: &str, cx: &mut VisualTestContext) {
    let path = ProjectPath {
        worktree_id: worktree_id(workspace, cx),
        path: rel_path(name).into(),
    };
    workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_path(path, None, true, window, cx)
        })
        .await
        .expect("opened");
    cx.run_until_parked();
}

fn form(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<Entity<Form>> {
    workspace.read_with(cx, |workspace, cx| workspace.active_modal::<Form>(cx))
}

/// Fills the open form in and confirms it.
fn submit(workspace: &Entity<Workspace>, values: &[&str], cx: &mut VisualTestContext) {
    let form = form(workspace, cx).expect("a form is open");
    form.update_in(cx, |form, window, cx| {
        for (index, value) in values.iter().enumerate() {
            form.set_value(index, value, window, cx);
        }
    });
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
}

fn labels(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<ChoicePopup>(cx)
            .expect("a list is open")
            .read(cx)
            .picker
            .read(cx)
            .delegate
            .visible_labels()
    })
}

fn filter(workspace: &Entity<Workspace>, query: &str, cx: &mut VisualTestContext) {
    let popup = workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<ChoicePopup>(cx)
        })
        .expect("a list is open");
    popup.update_in(cx, |popup, window, cx| {
        popup.picker.update(cx, |picker, cx| {
            picker.set_query(query, window, cx);
        });
    });
    cx.run_until_parked();
}

/// The path, content and cursor of the editor in front.
fn active_editor(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> (PathBuf, String, usize) {
    let (editor, path) = workspace.read_with(cx, |workspace, cx| {
        let item = workspace.active_item(cx).expect("something is open");
        let path = item
            .project_path(cx)
            .and_then(|path| workspace.project().read(cx).absolute_path(&path, cx))
            .expect("a file");
        (item.act_as::<Editor>(cx).expect("an editor"), path)
    });
    editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        let cursor = editor
            .selections
            .newest::<MultiBufferOffset>(&snapshot)
            .head()
            .0;
        (path, editor.text(cx), cursor)
    })
}

#[gpui::test]
async fn test_new_file_from_a_project_template(cx: &mut TestAppContext) {
    let (workspace, fs, cx) = open_project(
        json!({
            ".editorconfig": "root = true\n[*]\nend_of_line = crlf\ninsert_final_newline = true\n",
            ".idea": { "fileTemplates": {
                "Service.rs": "// ${NAME} of ${Owner}\n#[[$END$]]#fn run() {}",
            }},
            "src": {},
        }),
        cx,
    )
    .await;
    let worktree_id = worktree_id(&workspace, cx);
    let keys = workspace.read_with(cx, |workspace, cx| {
        template_keys(workspace.project(), worktree_id, cx)
    });
    assert!(keys.contains(&TemplateKey::new("Service", "rs")));
    assert!(keys.contains(&TemplateKey::new("Rust Module", "rs")));

    let start = |cx: &mut VisualTestContext| {
        workspace.update_in(cx, |workspace, window, cx| {
            new_file_from_template(
                workspace,
                worktree_id,
                rel_path("src").into(),
                TemplateKey::new("Service", "rs"),
                window,
                cx,
            );
        });
        cx.run_until_parked();
    };
    start(cx);
    submit(&workspace, &["a/b/thing", "me"], cx);

    let created = PathBuf::from(path!("/root/src/a/b/thing.rs"));
    assert_eq!(
        fs.load(&created).await.expect("created"),
        "// thing of me\r\nfn run() {}\r\n"
    );
    assert!(form(&workspace, cx).is_none());
    let (path, text, cursor) = active_editor(&workspace, cx);
    assert_eq!(path, created);
    assert_eq!(text, "// thing of me\nfn run() {}\n");
    assert_eq!(cursor, "// thing of me\n".len());

    start(cx);
    submit(&workspace, &["a/b/thing", "someone else"], cx);
    let open = form(&workspace, cx).expect("the form stays open");
    let error = open.read_with(cx, |form, _| form.error.clone());
    assert!(
        error.is_some_and(|error| error.contains("already exists")),
        "an existing file is refused"
    );
    assert_eq!(
        fs.load(&created).await.expect("still there"),
        "// thing of me\r\nfn run() {}\r\n"
    );

    submit(&workspace, &["CON", "me"], cx);
    let error = open.read_with(cx, |form, _| form.error.clone());
    assert!(error.is_some_and(|error| error.contains("reserves")));
}

#[gpui::test]
async fn test_a_refused_template_writes_nothing(cx: &mut TestAppContext) {
    let (workspace, fs, cx) = open_project(
        json!({ ".idea": { "fileTemplates": { "Loop.rs": "\n#foreach($a in $b)\n#end" } } }),
        cx,
    )
    .await;
    let worktree_id = worktree_id(&workspace, cx);
    let before = fs.files();
    workspace.update_in(cx, |workspace, window, cx| {
        new_file_from_template(
            workspace,
            worktree_id,
            rel_path("").into(),
            TemplateKey::new("Loop", "rs"),
            window,
            cx,
        );
    });
    cx.run_until_parked();

    assert!(form(&workspace, cx).is_none());
    workspace.read_with(cx, |workspace, _| {
        assert_eq!(
            workspace.notification_ids(),
            [NotificationId::unique::<TemplateNotice>()]
        );
    });
    assert_eq!(fs.files(), before);
}

#[gpui::test]
async fn test_the_new_list(cx: &mut TestAppContext) {
    let (workspace, _, cx) = open_project(json!({ "main.rs": "" }), cx).await;
    let worktree_id = worktree_id(&workspace, cx);
    open_file(&workspace, "main.rs", cx).await;
    let toggle = |cx: &mut VisualTestContext| {
        workspace.update_in(cx, |workspace, window, cx| {
            toggle_new_menu(
                workspace,
                worktree_id,
                rel_path("").into(),
                // Stands in for the project panel's action, which this crate does not know.
                NewScratchFile.boxed_clone(),
                ShowScratchFiles.boxed_clone(),
                window,
                cx,
            );
        });
        cx.run_until_parked();
    };

    toggle(cx);
    assert_eq!(
        labels(&workspace, cx),
        [
            "File",
            "Scratch File",
            "Directory",
            "HTML File",
            "JavaScript File",
            "Markdown Document",
            "Python Script",
            "Rust Module",
            "Shell Script",
            "TypeScript File",
        ]
    );
    filter(&workspace, "Rust Module", cx);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    let open = form(&workspace, cx).expect("the name is asked for");
    assert_eq!(open.read_with(cx, |form, cx| form.values(cx)), [""]);
    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();

    // "File" comes first and is selected.
    toggle(cx);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert!(
        labels(&workspace, cx).contains(&"Rust".to_string()),
        "the given action ran"
    );
}

#[gpui::test]
async fn test_new_scratch_file_and_restoring_it(cx: &mut TestAppContext) {
    let (workspace, fs, cx) = open_project(json!({ "notes.txt": "alpha beta" }), cx).await;
    open_file(&workspace, "notes.txt", cx).await;
    let editor = workspace
        .read_with(cx, |workspace, cx| workspace.active_item_as::<Editor>(cx))
        .expect("an editor");
    editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([MultiBufferOffset(6)..MultiBufferOffset(10)]);
        });
    });

    cx.dispatch_action(NewScratchFile);
    cx.run_until_parked();
    filter(&workspace, "Rust", cx);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();

    let scratch = paths::scratches_dir().join("scratch.rs");
    assert_eq!(fs.load(&scratch).await.expect("created"), "beta");
    let (path, text, _) = active_editor(&workspace, cx);
    assert_eq!((path, text), (scratch.clone(), "beta".to_string()));
    workspace.read_with(cx, |workspace, cx| {
        assert_eq!(
            workspace.project().read(cx).visible_worktrees(cx).count(),
            1
        );
    });

    cx.dispatch_action(NewScratchFile);
    cx.run_until_parked();
    filter(&workspace, "Rust", cx);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    let second = paths::scratches_dir().join("scratch_1.rs");
    assert_eq!(fs.load(&second).await.expect("created"), "");

    // What the gutter's run button is given: a file of no project still has a folder to start in.
    let context = workspace.update(cx, |workspace, cx| {
        let item = workspace.active_item(cx).expect("the scratch file is open");
        let project = workspace.project().clone();
        let path = item.project_path(cx).expect("a file");
        let buffer = project
            .read(cx)
            .get_open_buffer(&path, cx)
            .expect("an open buffer");
        let start = buffer.read(cx).anchor_before(0);
        let location = language::Location {
            buffer,
            range: start..start,
        };
        let task_store = project.read(cx).task_store().clone();
        task_store.update(cx, |task_store, cx| {
            task_store.task_context_for_location(TaskVariables::default(), location, cx)
        })
    });
    let context = context.await.expect("resolved").expect("a context");
    assert_eq!(
        context.task_variables.get(&VariableName::WorktreeRoot),
        Some(paths::scratches_dir().to_string_lossy().as_ref())
    );

    // What restoring a tab after a restart does with a file outside of every project folder.
    let project = Project::test(fs, [], cx).await;
    project.read_with(cx, |project, _| {
        project.languages().add(language::rust_lang());
    });
    let buffer = project
        .update(cx, |project, cx| project.open_local_buffer(&scratch, cx))
        .await
        .expect("opened again");
    cx.run_until_parked();
    buffer.read_with(cx, |buffer, _| {
        assert_eq!(buffer.text(), "beta");
        assert_eq!(
            buffer
                .language()
                .map(|language| language.name().to_string()),
            Some("Rust".to_string())
        );
    });
    project.read_with(cx, |project, cx| {
        assert_eq!(project.visible_worktrees(cx).count(), 0);
    });
}

#[gpui::test]
async fn test_renaming_and_deleting_scratch_files(cx: &mut TestAppContext) {
    let (workspace, fs, cx) = open_project(json!({}), cx).await;
    let directory = paths::scratches_dir();
    fs.insert_tree(
        directory,
        json!({ "old.rs": "\nfirst", "new.py": "second" }),
    )
    .await;
    fs.touch_path(directory.join("new.py")).await;
    let list = |cx: &mut VisualTestContext| {
        cx.dispatch_action(ShowScratchFiles);
        cx.run_until_parked();
    };
    let tabs = |cx: &mut VisualTestContext| {
        workspace.read_with(cx, |workspace, cx| workspace.items(cx).count())
    };

    list(cx);
    assert_eq!(labels(&workspace, cx), ["new.py", "old.rs"]);
    filter(&workspace, "old", cx);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert_eq!(active_editor(&workspace, cx).0, directory.join("old.rs"));

    list(cx);
    filter(&workspace, "old", cx);
    cx.dispatch_action(RenameScratch);
    cx.run_until_parked();
    submit(&workspace, &["renamed"], cx);
    assert!(!fs.is_file(&directory.join("old.rs")).await);
    assert_eq!(
        fs.load(&directory.join("renamed.rs")).await.expect("moved"),
        "\nfirst"
    );
    assert_eq!(tabs(cx), 1);
    assert_eq!(
        active_editor(&workspace, cx).0,
        directory.join("renamed.rs")
    );

    list(cx);
    filter(&workspace, "renamed", cx);
    cx.dispatch_action(DeleteScratch);
    cx.run_until_parked();
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(fs.is_file(&directory.join("renamed.rs")).await);

    list(cx);
    filter(&workspace, "renamed", cx);
    cx.dispatch_action(DeleteScratch);
    cx.run_until_parked();
    cx.simulate_prompt_answer("Move to Recycle Bin");
    cx.run_until_parked();
    assert!(!fs.is_file(&directory.join("renamed.rs")).await);
    assert_eq!(tabs(cx), 0);
}

#[gpui::test]
async fn test_save_file_as_template(cx: &mut TestAppContext) {
    let content = "echo $HOME ${1}\n## done\n";
    let (workspace, fs, cx) = open_project(json!({ "build.sh": content }), cx).await;
    open_file(&workspace, "build.sh", cx).await;
    cx.dispatch_action(SaveFileAsTemplate);
    cx.run_until_parked();
    let open = form(&workspace, cx).expect("asks for the name");
    assert_eq!(
        open.read_with(cx, |form, cx| form.values(cx)),
        ["build", "sh"]
    );
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();

    let saved = fs
        .load(&paths::config_dir().join("fileTemplates").join("build.sh"))
        .await
        .expect("saved");
    let script = template_language::parse(&saved).expect("a usable template");
    assert!(script.variables().is_empty());
    assert_eq!(script.render(&BTreeMap::new()).text, content);

    cx.dispatch_action(SaveFileAsTemplate);
    cx.run_until_parked();
    submit(&workspace, &["build", "sh"], cx);
    let open = form(&workspace, cx).expect("the form stays open");
    let error = open.read_with(cx, |form, _| form.error.clone());
    assert!(error.is_some_and(|error| error.contains("already exists")));
}

#[gpui::test]
async fn test_tab_reaches_the_buttons_of_a_form(cx: &mut TestAppContext) {
    let (workspace, _, cx) = open_project(json!({}), cx).await;
    cx.update(|_, cx| {
        cx.bind_keys([
            KeyBinding::new("tab", menu::SelectNext, None),
            KeyBinding::new("enter", menu::Confirm, None),
        ]);
    });
    let submitted = Rc::new(Cell::new(0));
    let open_form = |cx: &mut VisualTestContext| {
        let submitted = submitted.clone();
        workspace.update_in(cx, |workspace, window, cx| {
            Form::open(
                workspace,
                FormOptions {
                    title: "Form".into(),
                    fields: vec![FormField {
                        label: "Name".into(),
                        value: String::new(),
                    }],
                    confirm_label: "OK".into(),
                    second_label: None,
                },
                move |_, _, _, _| {
                    submitted.set(submitted.get() + 1);
                    Task::ready(Ok(Box::new(|_: &mut Window, _: &mut App| {}) as AfterForm))
                },
                window,
                cx,
            );
        });
        cx.run_until_parked();
    };
    // A focused button is pressed when the key is let go.
    let press_enter = |cx: &mut VisualTestContext| {
        cx.simulate_keystrokes("enter");
        cx.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse("enter").expect("a keystroke"),
        });
        cx.run_until_parked();
    };

    open_form(cx);
    cx.simulate_keystrokes("tab");
    press_enter(cx);
    assert!(form(&workspace, cx).is_none());
    assert_eq!(submitted.get(), 0);

    open_form(cx);
    cx.simulate_keystrokes("tab tab");
    press_enter(cx);
    assert!(form(&workspace, cx).is_none());
    assert_eq!(submitted.get(), 1);
}
