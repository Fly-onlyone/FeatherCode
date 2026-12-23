//! The IntelliJ editor actions that the editor Feather is built from lacks.

mod history;
mod popup;
mod statements;
mod super_method;
mod templates;

use editor::Editor;
use gpui::{Action, App, Context, Window, actions};
use statements::BlockEdge;
use util::ResultExt as _;
use workspace::Workspace;
use zed_actions::feather_clipboard::ClipboardObserver;

actions!(
    feather_editor,
    [
        /// Breaks the line at the cursor and leaves the cursor where it is.
        SplitLine,
        /// Closes the brackets of the statement, ends it and moves to a new line.
        CompleteStatement,
        /// Puts an `if`, a loop, brackets or quotes around the selection.
        SurroundWith,
        /// Picks a snippet of the current language and inserts it.
        InsertLiveTemplate,
        /// Picks one of the texts copied or cut in this session and pastes it.
        PasteFromHistory,
        /// Lists the places visited recently.
        ToggleRecentLocations,
        /// Goes to the method that the method at the cursor implements.
        GoToSuperMethod,
        /// Moves the cursor to the start of the code block around it.
        MoveToCodeBlockStart,
        /// Moves the cursor to the end of the code block around it.
        MoveToCodeBlockEnd,
        /// Selects up to the start of the code block around the cursor.
        SelectToCodeBlockStart,
        /// Selects up to the end of the code block around the cursor.
        SelectToCodeBlockEnd,
    ]
);

pub fn init(cx: &mut App) {
    cx.set_global(history::ClipboardHistory::default());
    cx.set_global(ClipboardObserver(history::record_copy));
    cx.observe_new(|editor: &mut Editor, _window, cx| {
        register::<SplitLine>(editor, statements::split_line, cx);
        register::<CompleteStatement>(editor, statements::complete_statement, cx);
        register::<SurroundWith>(editor, templates::surround_with, cx);
        register::<InsertLiveTemplate>(editor, templates::insert_live_template, cx);
        register::<PasteFromHistory>(editor, history::paste_from_history, cx);
        register::<GoToSuperMethod>(editor, super_method::go_to_super_method, cx);
        register::<MoveToCodeBlockStart>(
            editor,
            |editor, window, cx| {
                statements::go_to_code_block_edge(editor, BlockEdge::Start, false, window, cx)
            },
            cx,
        );
        register::<MoveToCodeBlockEnd>(
            editor,
            |editor, window, cx| {
                statements::go_to_code_block_edge(editor, BlockEdge::End, false, window, cx)
            },
            cx,
        );
        register::<SelectToCodeBlockStart>(
            editor,
            |editor, window, cx| {
                statements::go_to_code_block_edge(editor, BlockEdge::Start, true, window, cx)
            },
            cx,
        );
        register::<SelectToCodeBlockEnd>(
            editor,
            |editor, window, cx| {
                statements::go_to_code_block_edge(editor, BlockEdge::End, true, window, cx)
            },
            cx,
        );
    })
    .detach();
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace.register_action(|workspace, _: &ToggleRecentLocations, window, cx| {
            history::toggle_recent_locations(workspace, window, cx);
        });
    })
    .detach();
}

fn register<A: Action>(
    editor: &mut Editor,
    handler: fn(&mut Editor, &mut Window, &mut Context<Editor>),
    cx: &mut Context<Editor>,
) {
    let this = cx.entity().downgrade();
    editor
        .register_action(move |_: &A, window, cx| {
            this.update(cx, |editor, cx| handler(editor, window, cx))
                .log_err();
        })
        .detach();
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, sync::Arc};

    use editor::{
        Editor,
        actions::{Copy, Cut, CutToEndOfLine},
        test::{
            editor_lsp_test_context::EditorLspTestContext, editor_test_context::EditorTestContext,
        },
    };
    use gpui::{
        AppContext as _, ClipboardItem, Entity, KeyContext, Keystroke, TestAppContext,
        VisualTestContext,
    };
    use language::{Language, LanguageConfig, LanguageMatcher, Point};
    use project::{Project, ProjectPath};
    use serde_json::json;
    use settings::{DEFAULT_KEYMAP_PATH, KeybindSource, KeymapFile, SettingsStore};
    use terminal::{
        MouseInputMode, TerminalBuilder,
        terminal_settings::{AlternateScroll, CursorShape},
    };
    use util::{path, paths::PathStyle, rel_path::rel_path};
    use workspace::{AppState, MultiWorkspace, Workspace, notifications::NotificationId};

    use super::*;
    use crate::{history::ClipboardHistory, popup::ChoicePopup, super_method::SuperMethodNotice};

    #[gpui::test]
    async fn test_split_line_leaves_the_cursor(cx: &mut TestAppContext) {
        let (_, mut cx) = open_editor("notes.txt", cx).await;

        cx.set_state("    foo(a,ˇb)\n");
        cx.dispatch_action(SplitLine);
        cx.assert_editor_state("    foo(a,ˇ\n    b)\n");

        cx.set_state("    ˇfoo\n");
        cx.dispatch_action(SplitLine);
        cx.assert_editor_state("    ˇ\n    foo\n");
    }

    #[gpui::test]
    async fn test_complete_statement_closes_brackets(cx: &mut TestAppContext) {
        let (_, mut cx) = open_editor("main.rs", cx).await;

        cx.set_state("fn main() {\n    let a = foo(bar[1ˇ\n}\n");
        cx.dispatch_action(CompleteStatement);
        cx.assert_editor_state("fn main() {\n    let a = foo(bar[1]);\n    ˇ\n}\n");

        cx.set_state("fn main() {\n    foo(\")\"ˇ // (\n}\n");
        cx.dispatch_action(CompleteStatement);
        cx.assert_editor_state("fn main() {\n    foo(\")\"); // (\n    ˇ\n}\n");

        cx.set_state("fn main() {\n    if a {ˇ}\n}\n");
        cx.dispatch_action(CompleteStatement);
        cx.assert_editor_state("fn main() {\n    if a {\n        ˇ\n    }\n}\n");
    }

    #[gpui::test]
    async fn test_code_block_start_and_end(cx: &mut TestAppContext) {
        let (_, mut cx) = open_editor("main.rs", cx).await;

        cx.set_state("fn a() {\n    if b {\n        cˇ;\n    }\n}\n");
        cx.dispatch_action(MoveToCodeBlockStart);
        cx.assert_editor_state("fn a() {\n    if b {ˇ\n        c;\n    }\n}\n");
        // Again goes to the block outside.
        cx.dispatch_action(MoveToCodeBlockStart);
        cx.assert_editor_state("fn a() {ˇ\n    if b {\n        c;\n    }\n}\n");
        cx.dispatch_action(SelectToCodeBlockEnd);
        cx.assert_editor_state("fn a() {«\n    if b {\n        c;\n    }\nˇ»}\n");

        cx.set_state("no blockˇ here\n");
        cx.dispatch_action(MoveToCodeBlockEnd);
        cx.assert_editor_state("no blockˇ here\n");
    }

    #[gpui::test]
    async fn test_complete_statement_without_a_terminator(cx: &mut TestAppContext) {
        let (_, mut cx) = open_editor("notes.py", cx).await;

        cx.set_state("foo(a, [1ˇ");
        cx.dispatch_action(CompleteStatement);
        cx.assert_editor_state("foo(a, [1])\nˇ");
    }

    #[gpui::test]
    async fn test_surround_lines_with_if(cx: &mut TestAppContext) {
        let (workspace, mut cx) = open_editor("main.rs", cx).await;

        cx.set_state("fn main() {\n«    a();\n    b();ˇ»\n}\n");
        cx.dispatch_action(SurroundWith);
        cx.run_until_parked();
        assert_eq!(
            popup_labels(&workspace, &mut cx.cx)
                .first()
                .map(String::as_str),
            Some("if")
        );
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        cx.assert_editor_state(
            "fn main() {\n    if «conditionˇ» {\n        a();\n        b();\n    }\n}\n",
        );
    }

    #[gpui::test]
    async fn test_surround_python_lines_with_if(cx: &mut TestAppContext) {
        let (_, mut cx) = open_editor("notes.py", cx).await;

        cx.set_state("def f():\n«    a()ˇ»\n");
        cx.dispatch_action(SurroundWith);
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        cx.assert_editor_state("def f():\n    if «conditionˇ»:\n        a()\n");
    }

    #[gpui::test]
    async fn test_masked_editor_is_left_out_of_the_history(cx: &mut TestAppContext) {
        let (_, mut cx) = open_editor("notes.txt", cx).await;
        cx.update_editor(|editor, _, cx| editor.set_masked(true, cx));

        cx.set_state("«secretˇ»");
        cx.dispatch_action(Copy);
        cx.dispatch_action(Cut);
        cx.set_state("ˇsecret");
        cx.dispatch_action(CutToEndOfLine::default());

        cx.cx.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().and_then(|item| item.text()),
                Some("secret".to_string())
            );
            assert!(cx.global::<ClipboardHistory>().texts().is_empty());
        });
    }

    #[gpui::test]
    async fn test_terminal_copy_lands_in_the_history(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            init(cx);
        });
        let cx = cx.add_empty_window();
        let terminal = cx.new(|cx| {
            TerminalBuilder::new_display_only(
                CursorShape::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .subscribe(cx)
        });

        terminal.update_in(cx, |terminal, window, cx| {
            terminal.write_output(b"from the terminal", cx);
            terminal.select_all();
            terminal.copy(None);
            terminal.sync(MouseInputMode::LocalSelection, window, cx);
        });

        cx.update(|_, cx| {
            let texts = cx.global::<ClipboardHistory>().texts();
            assert_eq!(
                texts.iter().map(|text| text.trim()).collect::<Vec<_>>(),
                ["from the terminal"]
            );
        });
    }

    #[gpui::test]
    async fn test_surround_selection_with_brackets(cx: &mut TestAppContext) {
        let (workspace, mut cx) = open_editor("notes.txt", cx).await;

        cx.set_state("let a = «b + cˇ»;");
        cx.dispatch_action(SurroundWith);
        cx.run_until_parked();
        assert_eq!(
            popup_labels(&workspace, &mut cx.cx)
                .first()
                .map(String::as_str),
            Some("( )")
        );
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        cx.assert_editor_state("let a = («b + cˇ»);");
    }

    #[gpui::test]
    async fn test_insert_live_template(cx: &mut TestAppContext) {
        let (workspace, mut cx) = open_editor("main.rs", cx).await;
        let project = workspace.read_with(&cx.cx, |workspace, _| workspace.project().clone());
        let snippets = project.read_with(&cx.cx, |project, _| project.snippets().clone());
        snippets.update(&mut cx.cx, |snippets, _| {
            snippets.add_snippet_for_test(
                Some("rust".to_string()),
                PathBuf::from("rust.json"),
                vec![Arc::new(snippet_provider::Snippet {
                    prefix: vec!["pl".to_string()],
                    body: "println!(\"$1\");$0".to_string(),
                    description: None,
                    name: "Print line".to_string(),
                })],
            );
        });

        cx.set_state("fn main() {\n    ˇ\n}\n");
        cx.dispatch_action(InsertLiveTemplate);
        cx.run_until_parked();
        assert_eq!(popup_labels(&workspace, &mut cx.cx), ["pl"]);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        cx.assert_editor_state("fn main() {\n    println!(\"ˇ\");\n}\n");
    }

    #[gpui::test]
    async fn test_paste_from_history(cx: &mut TestAppContext) {
        let (workspace, mut cx) = open_editor("notes.txt", cx).await;

        cx.set_state("«oneˇ» two");
        cx.dispatch_action(Copy);
        cx.set_state("one «twoˇ»");
        cx.dispatch_action(Cut);
        cx.set_state("ˇ");
        cx.dispatch_action(PasteFromHistory);
        cx.run_until_parked();
        assert_eq!(popup_labels(&workspace, &mut cx.cx), ["two", "one"]);
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();

        cx.assert_editor_state("oneˇ");
    }

    #[gpui::test]
    fn test_clipboard_history_keeps_the_newest_of_each_text(cx: &mut TestAppContext) {
        cx.update(|cx| {
            init(cx);
            for index in 0..60 {
                history::record_copy(&ClipboardItem::new_string(index.to_string()), cx);
            }
            history::record_copy(&ClipboardItem::new_string("20".to_string()), cx);

            let texts = cx.global::<ClipboardHistory>().texts();
            assert_eq!(texts.len(), 50);
            assert_eq!(texts.first().map(String::as_str), Some("20"));
            assert_eq!(texts.iter().filter(|text| *text == "20").count(), 1);
            assert_eq!(texts.last().map(String::as_str), Some("10"));
        });
    }

    #[gpui::test]
    async fn test_recent_locations_goes_back_to_a_line(cx: &mut TestAppContext) {
        let text = (1..=60)
            .map(|line| format!("line {line}\n"))
            .collect::<String>();
        let (workspace, cx) = open_project(json!({ "notes.txt": text, "other.txt": "" }), cx).await;
        open_file("notes.txt", &workspace, cx).await;
        let editor = active_editor(&workspace, cx);
        editor.update_in(cx, |editor, window, cx| {
            editor.go_to_singleton_buffer_point(Point::new(30, 0), window, cx);
        });
        open_file("other.txt", &workspace, cx).await;

        cx.dispatch_action(ToggleRecentLocations);
        cx.run_until_parked();
        let popup = active_popup(&workspace, cx);
        popup.read_with(cx, |popup, cx| {
            let delegate = &popup.picker.read(cx).delegate;
            assert_eq!(
                delegate.visible_labels().first().map(String::as_str),
                Some("notes.txt:31")
            );
            assert_eq!(
                delegate
                    .choices
                    .first()
                    .map(|choice| choice.detail.to_string()),
                Some("line 31".to_string())
            );
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        let editor = active_editor(&workspace, cx);
        editor.update(cx, |editor, cx| {
            assert_eq!(editor.title(cx), "notes.txt");
            let cursor = editor
                .selections
                .newest::<Point>(&editor.display_snapshot(cx))
                .head();
            assert_eq!(cursor.row, 30);
        });
    }

    #[gpui::test]
    async fn test_go_to_super_method(cx: &mut TestAppContext) {
        cx.update(init);
        let mut cx = EditorLspTestContext::new_rust(
            lsp::ServerCapabilities {
                declaration_provider: Some(lsp::DeclarationCapability::Simple(true)),
                ..Default::default()
            },
            cx,
        )
        .await;
        cx.set_state(
            "trait T {\n    fn run(&self);\n}\nimpl T for () {\n    fn run(&self) {\n        ˇ\n    }\n}\n",
        );
        cx.set_request_handler::<lsp::request::GotoDeclaration, _, _>(
            |url, params, _| async move {
                // The method's name, not the cursor, is what is asked about.
                assert_eq!(
                    params.text_document_position_params.position,
                    lsp::Position::new(4, 7)
                );
                Ok(Some(lsp::request::GotoDeclarationResponse::Scalar(
                    lsp::Location {
                        uri: url,
                        range: lsp::Range::new(lsp::Position::new(1, 7), lsp::Position::new(1, 10)),
                    },
                )))
            },
        );

        cx.dispatch_action(GoToSuperMethod);
        cx.run_until_parked();

        cx.assert_editor_state(
            "trait T {\n    fn «runˇ»(&self);\n}\nimpl T for () {\n    fn run(&self) {\n        \n    }\n}\n",
        );
    }

    #[gpui::test]
    async fn test_go_to_super_method_without_a_parent(cx: &mut TestAppContext) {
        cx.update(init);
        let mut cx = EditorLspTestContext::new_rust(
            lsp::ServerCapabilities {
                declaration_provider: Some(lsp::DeclarationCapability::Simple(true)),
                ..Default::default()
            },
            cx,
        )
        .await;
        cx.set_state("fn run() {\n    ˇ\n}\n");
        cx.set_request_handler::<lsp::request::GotoDeclaration, _, _>(|url, _, _| async move {
            Ok(Some(lsp::request::GotoDeclarationResponse::Scalar(
                lsp::Location {
                    uri: url,
                    range: lsp::Range::new(lsp::Position::new(0, 3), lsp::Position::new(0, 6)),
                },
            )))
        });

        cx.dispatch_action(GoToSuperMethod);
        cx.run_until_parked();

        cx.assert_editor_state("fn run() {\n    ˇ\n}\n");
        let workspace = cx.workspace.clone();
        workspace.read_with(&cx.cx.cx, |workspace, _| {
            assert_eq!(
                workspace.notification_ids(),
                [NotificationId::unique::<SuperMethodNotice>()]
            );
        });
    }

    #[gpui::test]
    async fn test_jetbrains_chords(cx: &mut TestAppContext) {
        let (workspace, mut cx) = open_editor("notes.txt", cx).await;
        cx.cx.update(|_, cx| bind_jetbrains_keymaps(cx));

        cx.set_state("oneˇtwo");
        cx.simulate_keystrokes("ctrl-enter");
        cx.assert_editor_state("oneˇ\ntwo");

        cx.set_state("(oneˇ");
        cx.simulate_keystrokes("ctrl-shift-enter");
        cx.assert_editor_state("(one)\nˇ");

        for chord in ["ctrl-alt-t", "ctrl-j", "ctrl-shift-v", "ctrl-shift-e"] {
            cx.simulate_keystrokes(chord);
            cx.run_until_parked();
            active_popup(&workspace, &mut cx.cx);
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    async fn test_enter_chords_are_left_to_the_places_that_send_or_commit(cx: &mut TestAppContext) {
        let (_, mut cx) = open_editor("notes.txt", cx).await;
        cx.cx.update(|_, cx| {
            bind_jetbrains_keymaps(cx);
            let resolved = |chord: &'static str, parent: &str| {
                let keystroke = Keystroke::parse(chord).expect("the chord parses");
                let context_stack = [
                    KeyContext::parse("Workspace").expect("the context parses"),
                    KeyContext::parse(parent).expect("the context parses"),
                    KeyContext::parse("Editor mode=full jupyter").expect("the context parses"),
                ];
                let (bindings, _) = cx
                    .key_bindings()
                    .borrow()
                    .bindings_for_input(&[keystroke], &context_stack);
                bindings
                    .first()
                    .map(|binding| binding.action().name().to_string())
            };

            assert_eq!(
                resolved("ctrl-enter", "Pane"),
                Some("feather_editor::SplitLine".to_string())
            );
            assert_eq!(
                resolved("ctrl-shift-enter", "Pane"),
                Some("feather_editor::CompleteStatement".to_string())
            );
            for parent in [
                "AcpThread",
                "GitPanel CommitEditor",
                "GitCommit",
                "GitDiff",
                "NotebookEditor",
                "SkillCreator",
            ] {
                for chord in ["ctrl-enter", "ctrl-shift-enter", "ctrl-shift-v"] {
                    let action = resolved(chord, parent);
                    assert!(
                        !action
                            .as_deref()
                            .is_some_and(|action| action.starts_with("feather_editor::")),
                        "{chord} in {parent} resolves to {action:?}"
                    );
                }
            }
        });
    }

    #[gpui::test]
    async fn test_jetbrains_editor_chords_resolve(cx: &mut TestAppContext) {
        let (_, mut cx) = open_editor("notes.txt", cx).await;
        cx.cx.update(|_, cx| {
            bind_jetbrains_keymaps(cx);
            let resolved = |chord: &'static str, editor: &str| {
                let keystroke = Keystroke::parse(chord).expect("the chord parses");
                let context_stack = [
                    KeyContext::parse("Workspace").expect("the context parses"),
                    KeyContext::parse("Pane").expect("the context parses"),
                    KeyContext::parse(editor).expect("the context parses"),
                ];
                let (bindings, _) = cx
                    .key_bindings()
                    .borrow()
                    .bindings_for_input(&[keystroke], &context_stack);
                bindings
                    .first()
                    .map(|binding| binding.action().name().to_string())
            };

            for (chord, action) in [
                ("alt-up", "editor::GoToPreviousSymbol"),
                ("alt-down", "editor::GoToNextSymbol"),
                ("ctrl--", "editor::Fold"),
                ("ctrl-=", "editor::UnfoldLines"),
                ("ctrl-shift--", "editor::FoldAll"),
                ("ctrl-[", "feather_editor::MoveToCodeBlockStart"),
                ("ctrl-shift-]", "feather_editor::SelectToCodeBlockEnd"),
                ("ctrl-alt-shift-j", "editor::SelectAllMatches"),
            ] {
                assert_eq!(
                    resolved(chord, "Editor mode=full"),
                    Some(action.to_string()),
                    "{chord}"
                );
            }
            assert_eq!(
                resolved("enter", "Editor mode=full showing_completions"),
                Some("editor::ConfirmCompletionInsert".to_string())
            );
            assert_eq!(
                resolved("tab", "Editor mode=full showing_completions"),
                Some("editor::ConfirmCompletionReplace".to_string())
            );
        });
    }

    fn bind_jetbrains_keymaps(cx: &mut App) {
        for path in [
            "keymaps/linux/jetbrains.json",
            "keymaps/feather/jetbrains.json",
        ] {
            let key_bindings =
                KeymapFile::load_asset_allow_partial_failure(path, cx).expect("the keymap loads");
            cx.bind_keys(key_bindings);
        }
    }

    fn bind_keymaps(cx: &mut App) {
        let mut key_bindings =
            KeymapFile::load_asset_allow_partial_failure(DEFAULT_KEYMAP_PATH, cx)
                .expect("the default keymap loads");
        for key_binding in &mut key_bindings {
            key_binding.set_meta(KeybindSource::Default.meta());
        }
        cx.bind_keys(key_bindings);
    }

    async fn open_project(
        tree: serde_json::Value,
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, &mut VisualTestContext) {
        let app_state: Arc<AppState> = cx.update(|cx| {
            let app_state = AppState::test(cx);
            init(cx);
            editor::init(cx);
            bind_keymaps(cx);
            app_state
        });
        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/root"), tree)
            .await;
        let project = Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
        project.read_with(cx, |project, _| {
            project.languages().add(language::rust_lang());
            project.languages().add(Arc::new(Language::new(
                LanguageConfig {
                    name: "Python".into(),
                    matcher: LanguageMatcher {
                        path_suffixes: vec!["py".into()],
                        ..Default::default()
                    }
                    .into(),
                    ..Default::default()
                },
                None,
            )));
        });
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        (workspace, cx)
    }

    /// Opens an empty file in a workspace and focuses its editor.
    async fn open_editor(
        name: &str,
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, EditorTestContext) {
        let (workspace, cx) = open_project(json!({ name: "" }), cx).await;
        open_file(name, &workspace, cx).await;
        let editor = active_editor(&workspace, cx);
        let editor_context = EditorTestContext::for_editor_in(editor, cx).await;
        (workspace, editor_context)
    }

    async fn open_file(name: &str, workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
        let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
        let worktree_id = project.read_with(cx, |project, cx| {
            project
                .worktrees(cx)
                .next()
                .map(|worktree| worktree.read(cx).id())
        });
        let project_path = ProjectPath {
            worktree_id: worktree_id.expect("the project has a worktree"),
            path: rel_path(name).into(),
        };
        workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_path(project_path, None, true, window, cx)
            })
            .await
            .expect("the file opens");
        cx.run_until_parked();
    }

    fn active_editor(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<Editor> {
        workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item_as::<Editor>(cx)
                .expect("an editor is active")
        })
    }

    fn active_popup(
        workspace: &Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) -> Entity<ChoicePopup> {
        workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_modal::<ChoicePopup>(cx)
                .expect("the popup is open")
        })
    }

    fn popup_labels(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
        active_popup(workspace, cx).read_with(cx, |popup, cx| {
            popup.picker.read(cx).delegate.visible_labels()
        })
    }
}
