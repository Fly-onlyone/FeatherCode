//! The IntelliJ editor actions and editor screens that the editor Feather is built from lacks.

mod code_vision;
mod context_menu;
mod documentation;
mod history;
mod inspections;
mod large_file;
mod popup;
mod quick_definition;
mod refactor;
mod rename;
mod statements;
mod super_method;
mod templates;

use editor::{
    Editor, FeatherContextMenu, FeatherDocumentation,
    actions::{AddSelectionAbove, AddSelectionBelow, Rename, SelectDown, SelectUp},
};
use gpui::{Action, App, Context, Window, actions};
use statements::BlockEdge;
use util::ResultExt as _;
use workspace::{Workspace, feather_tab_bar::TabBarEnd};
use zed_actions::feather_clipboard::ClipboardObserver;

use crate::refactor::Refactoring;

pub use code_vision::CodeVisionSettings;
pub use context_menu::{
    EditorMenuEntry, EditorMenuProvider, EditorMenuSection, add_editor_menu_entries,
};
pub use large_file::LargeFileNotice;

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
        /// Lists Rename and the refactorings that the language server offers for the selection.
        RefactorThis,
        /// Puts the selected expression into a variable.
        ExtractVariable,
        /// Puts the selected code into a method or a function.
        ExtractMethod,
        /// Puts the selected expression into a constant.
        ExtractConstant,
        /// Makes the selected expression a parameter.
        ExtractParameter,
        /// Puts the value or the body in place of the name at the cursor.
        Inline,
        /// Writes code that the language server can generate, such as constructors.
        Generate,
        /// Shows the source of the declaration of the symbol at the cursor in a popup.
        QuickDefinition,
        /// Moves the statement or method at the cursor up.
        MoveStatementUp,
        /// Moves the statement or method at the cursor down.
        MoveStatementDown,
        /// Turns selecting rectangles with the mouse and with Shift on or off.
        ToggleColumnMode,
        /// Renames in the project to the name typed in the code.
        ConfirmInPlaceRename,
        /// Gives the name that is being renamed its old text back.
        CancelInPlaceRename,
    ]
);

pub fn init(cx: &mut App) {
    cx.set_global(history::ClipboardHistory::default());
    cx.set_global(ClipboardObserver(history::record_copy));
    cx.set_global(FeatherContextMenu(context_menu::build));
    cx.set_global(FeatherDocumentation {
        keep: documentation::keep,
    });
    cx.set_global(TabBarEnd(inspections::tab_bar_end));
    add_editor_menu_entries(context_menu::run_entries, cx);
    // Code Vision says how often a declaration is used.
    editor::hide_usage_count_lenses(cx);
    cx.observe_new(|editor: &mut Editor, window, cx| {
        if let Some(window) = window {
            inspections::attach(editor, window, cx);
            code_vision::attach(editor, window, cx);
        }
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
        register::<RefactorThis>(editor, refactor::refactor_this, cx);
        register::<ExtractVariable>(
            editor,
            |editor, window, cx| refactor::refactor(editor, Refactoring::Variable, window, cx),
            cx,
        );
        register::<ExtractMethod>(
            editor,
            |editor, window, cx| refactor::refactor(editor, Refactoring::Method, window, cx),
            cx,
        );
        register::<ExtractConstant>(
            editor,
            |editor, window, cx| refactor::refactor(editor, Refactoring::Constant, window, cx),
            cx,
        );
        register::<ExtractParameter>(
            editor,
            |editor, window, cx| refactor::refactor(editor, Refactoring::Parameter, window, cx),
            cx,
        );
        register::<Inline>(
            editor,
            |editor, window, cx| refactor::refactor(editor, Refactoring::Inline, window, cx),
            cx,
        );
        register::<Generate>(
            editor,
            |editor, window, cx| refactor::refactor(editor, Refactoring::Generate, window, cx),
            cx,
        );
        register::<QuickDefinition>(editor, quick_definition::quick_definition, cx);
        register::<MoveStatementUp>(
            editor,
            |editor, window, cx| statements::move_statement(editor, true, window, cx),
            cx,
        );
        register::<MoveStatementDown>(
            editor,
            |editor, window, cx| statements::move_statement(editor, false, window, cx),
            cx,
        );
        register::<ToggleColumnMode>(
            editor,
            |editor, _, cx| editor.set_feather_column_mode(!editor.feather_column_mode(), cx),
            cx,
        );
        register::<ConfirmInPlaceRename>(editor, rename::confirm, cx);
        register::<CancelInPlaceRename>(editor, rename::cancel, cx);
        // These take over an action of the editor, and hand it back where they do not apply.
        register_instead::<Rename>(
            editor,
            |editor, window, cx| {
                let here = rename::can_rename_in_place(editor, cx);
                if here {
                    rename::start(editor, window, cx);
                }
                here
            },
            cx,
        );
        register_instead::<SelectUp>(
            editor,
            |editor, window, cx| {
                let columns = editor.feather_column_mode();
                if columns {
                    let action = AddSelectionAbove {
                        skip_soft_wrap: true,
                    };
                    editor.add_selection_above(&action, window, cx);
                }
                columns
            },
            cx,
        );
        register_instead::<SelectDown>(
            editor,
            |editor, window, cx| {
                let columns = editor.feather_column_mode();
                if columns {
                    let action = AddSelectionBelow {
                        skip_soft_wrap: true,
                    };
                    editor.add_selection_below(&action, window, cx);
                }
                columns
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

/// A toast over the window of the editor.
pub(crate) fn notice(
    editor: &Editor,
    message: impl Into<std::borrow::Cow<'static, str>>,
    window: &mut Window,
    cx: &mut App,
) {
    let workspace = editor.workspace().map(|workspace| workspace.downgrade());
    super_method::show_notice(workspace, message, window, cx);
}

/// Like [`register`], for an action that the editor also handles: `handler` says whether it did.
fn register_instead<A: Action>(
    editor: &mut Editor,
    handler: fn(&mut Editor, &mut Window, &mut Context<Editor>) -> bool,
    cx: &mut Context<Editor>,
) {
    let this = cx.entity().downgrade();
    editor
        .register_action(move |_: &A, window, cx| {
            let handled = this
                .update(cx, |editor, cx| handler(editor, window, cx))
                .log_err()
                .unwrap_or(false);
            if !handled {
                cx.propagate();
            }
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
    use std::{
        path::PathBuf,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use editor::{
        Editor,
        actions::{Copy, Cut, CutToEndOfLine},
        test::{
            editor_lsp_test_context::EditorLspTestContext, editor_test_context::EditorTestContext,
        },
    };
    use gpui::{
        AppContext as _, BorrowAppContext as _, ClipboardItem, Entity, KeyContext, Keystroke,
        TestAppContext, VisualTestContext,
    };
    use language::{Language, LanguageConfig, LanguageMatcher, Point};
    use markdown::Markdown;
    use project::{
        Project, ProjectPath, project_settings::DiagnosticSeverity, search::SearchQuery,
    };
    use serde_json::json;
    use settings::{DEFAULT_KEYMAP_PATH, KeybindSource, KeymapFile, SettingsStore};
    use terminal::{
        MouseInputMode, TerminalBuilder,
        terminal_settings::{AlternateScroll, CursorShape},
    };
    use util::{path, paths::PathStyle, rel_path::rel_path};
    use workspace::{
        AppState, MultiWorkspace, SaveIntent, ToolbarItemLocation, ToolbarItemView as _, Workspace,
        notifications::NotificationId,
    };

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

        for chord in ["ctrl-alt-t", "ctrl-j", "ctrl-shift-v"] {
            cx.simulate_keystrokes(chord);
            cx.run_until_parked();
            active_popup(&workspace, &mut cx.cx);
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        }

        // Recent Locations is one of the search popups, not a `ChoicePopup`.
        cx.simulate_keystrokes("ctrl-shift-e");
        cx.run_until_parked();
        cx.cx.update(|window, cx| {
            workspace.update(cx, |workspace, cx| {
                assert!(workspace.has_active_modal(window, cx));
                assert!(workspace.active_modal::<ChoicePopup>(cx).is_none());
            });
        });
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
                ("ctrl-alt--", "editor::Fold"),
                ("ctrl-alt-=", "editor::UnfoldLines"),
                ("ctrl-shift--", "editor::FoldAll"),
                ("ctrl-alt-shift--", "editor::FoldAll"),
                ("ctrl-alt-shift-=", "editor::UnfoldAll"),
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

    fn name_range(line: u32, column: u32) -> lsp::Range {
        lsp::Range::new(
            lsp::Position::new(line, column),
            lsp::Position::new(line, column + 5),
        )
    }

    fn uses_of_value() -> [(u32, u32); 3] {
        [(1, 8), (2, 4), (2, 12)]
    }

    /// An editor with a rename of `value` under way.
    async fn renaming(cx: &mut TestAppContext) -> EditorLspTestContext {
        cx.update(init);
        let mut cx = EditorLspTestContext::new_rust(
            lsp::ServerCapabilities {
                rename_provider: Some(lsp::OneOf::Right(lsp::RenameOptions {
                    prepare_provider: Some(true),
                    work_done_progress_options: Default::default(),
                })),
                document_highlight_provider: Some(lsp::OneOf::Left(true)),
                ..Default::default()
            },
            cx,
        )
        .await;
        cx.set_state("fn main() {\n    let vaˇlue = 1;\n    value + value;\n}\n");
        cx.set_request_handler::<lsp::request::PrepareRenameRequest, _, _>(|_, _, _| async move {
            Ok(Some(lsp::PrepareRenameResponse::Range(name_range(1, 8))))
        });
        cx.set_request_handler::<lsp::request::DocumentHighlightRequest, _, _>(
            |_, _, _| async move {
                Ok(Some(
                    uses_of_value()
                        .map(|(line, column)| lsp::DocumentHighlight {
                            range: name_range(line, column),
                            kind: None,
                        })
                        .to_vec(),
                ))
            },
        );
        cx.dispatch_action(Rename);
        cx.run_until_parked();
        cx.assert_editor_state("fn main() {\n    let «valueˇ» = 1;\n    value + value;\n}\n");
        cx.simulate_input("total");
        cx.run_until_parked();
        cx.assert_editor_state("fn main() {\n    let totalˇ = 1;\n    total + total;\n}\n");
        cx
    }

    #[gpui::test]
    async fn test_a_cancelled_rename_leaves_no_trace(cx: &mut TestAppContext) {
        let mut cx = renaming(cx).await;

        cx.dispatch_action(CancelInPlaceRename);
        cx.run_until_parked();
        cx.assert_editor_state("fn main() {\n    let valueˇ = 1;\n    value + value;\n}\n");

        // Undo goes to what was before the rename, not through the letters typed in it.
        cx.dispatch_action(editor::actions::Undo);
        cx.run_until_parked();
        assert_eq!(cx.buffer_text(), "");
    }

    #[gpui::test]
    async fn test_a_confirmed_rename_asks_the_server_for_the_old_name(cx: &mut TestAppContext) {
        let mut cx = renaming(cx).await;
        cx.set_request_handler::<lsp::request::Rename, _, _>(|url, params, _| async move {
            assert_eq!(params.new_name, "total");
            assert_eq!(
                params.text_document_position.position,
                lsp::Position::new(1, 8)
            );
            let edits = uses_of_value()
                .map(|(line, column)| {
                    lsp::TextEdit::new(name_range(line, column), "total".to_string())
                })
                .to_vec();
            Ok(Some(lsp::WorkspaceEdit::new(
                [(url, edits)].into_iter().collect(),
            )))
        });

        cx.dispatch_action(ConfirmInPlaceRename);
        cx.run_until_parked();
        // Only the server's answer changes the text once the old name is back.
        assert_eq!(
            cx.buffer_text(),
            "fn main() {\n    let total = 1;\n    total + total;\n}\n"
        );
    }

    #[gpui::test]
    async fn test_extract_applies_the_offer_of_the_server(cx: &mut TestAppContext) {
        cx.update(init);
        let mut cx = EditorLspTestContext::new_rust(
            lsp::ServerCapabilities {
                code_action_provider: Some(lsp::CodeActionProviderCapability::Simple(true)),
                ..Default::default()
            },
            cx,
        )
        .await;
        cx.set_request_handler::<lsp::request::CodeActionRequest, _, _>(|url, _, _| async move {
            let range = lsp::Range::new(lsp::Position::new(1, 12), lsp::Position::new(1, 17));
            let edit = lsp::TextEdit::new(range, "value".to_string());
            Ok(Some(vec![lsp::CodeActionOrCommand::CodeAction(
                lsp::CodeAction {
                    title: "Extract into variable".into(),
                    kind: Some(lsp::CodeActionKind::REFACTOR_EXTRACT),
                    edit: Some(lsp::WorkspaceEdit::new(
                        [(url, vec![edit])].into_iter().collect(),
                    )),
                    ..Default::default()
                },
            )]))
        });
        cx.set_state("fn main() {\n    let a = «1 + 2ˇ»;\n}\n");
        cx.run_until_parked();

        // There is nothing to extract into a method, which is said.
        cx.dispatch_action(ExtractMethod);
        cx.run_until_parked();
        let workspace = cx.workspace.clone();
        workspace.read_with(&cx.cx.cx, |workspace, _| {
            assert_eq!(
                workspace.notification_ids(),
                [NotificationId::unique::<SuperMethodNotice>()]
            );
        });
        assert_eq!(cx.buffer_text(), "fn main() {\n    let a = 1 + 2;\n}\n");

        cx.dispatch_action(ExtractVariable);
        cx.run_until_parked();
        assert_eq!(cx.buffer_text(), "fn main() {\n    let a = value;\n}\n");
    }

    #[gpui::test]
    async fn test_quick_definition_shows_the_declaration(cx: &mut TestAppContext) {
        cx.update(init);
        let mut cx = EditorLspTestContext::new_rust(
            lsp::ServerCapabilities {
                definition_provider: Some(lsp::OneOf::Left(true)),
                ..Default::default()
            },
            cx,
        )
        .await;
        cx.set_state("fn target() {\n    let a = 1;\n}\nfn main() {\n    tarˇget();\n}\n");
        cx.set_request_handler::<lsp::request::GotoDefinition, _, _>(|url, _, _| async move {
            Ok(Some(lsp::GotoDefinitionResponse::Scalar(lsp::Location {
                uri: url,
                range: lsp::Range::new(lsp::Position::new(0, 3), lsp::Position::new(0, 9)),
            })))
        });

        cx.dispatch_action(QuickDefinition);
        cx.run_until_parked();
        let workspace = cx.workspace.clone();
        let source = workspace.read_with(&cx.cx.cx, |workspace, cx| {
            workspace
                .active_modal::<quick_definition::QuickDefinition>(cx)
                .map(|popup| popup.read(cx).source.to_string())
        });
        assert_eq!(source.as_deref(), Some("fn target() {\n    let a = 1;\n}"));

        cx.dispatch_action(menu::Confirm);
        cx.run_until_parked();
        let row = cx.update_editor(|editor, _, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor.selections.newest::<Point>(&snapshot).head().row
        });
        assert_eq!(row, 0);
    }

    #[gpui::test]
    async fn test_inspections_count_the_problems_of_the_file(cx: &mut TestAppContext) {
        cx.update(init);
        let mut cx = EditorLspTestContext::new_rust(Default::default(), cx).await;
        cx.set_state("fn main() {\n    let aˇ = b;\n}\n");
        cx.run_until_parked();
        let problem = |column: u32, severity: lsp::DiagnosticSeverity| lsp::Diagnostic {
            range: lsp::Range::new(
                lsp::Position::new(1, column),
                lsp::Position::new(1, column + 1),
            ),
            severity: Some(severity),
            message: lsp::DiagnosticMessage::String("a problem".to_string()),
            ..Default::default()
        };
        cx.notify::<lsp::notification::PublishDiagnostics>(lsp::PublishDiagnosticsParams {
            uri: cx.buffer_lsp_url.clone(),
            version: None,
            diagnostics: vec![
                problem(8, lsp::DiagnosticSeverity::WARNING),
                problem(12, lsp::DiagnosticSeverity::ERROR),
            ],
        });
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(Duration::from_millis(200));
        cx.run_until_parked();

        let counts = cx.update_editor(|editor, _, cx| inspections::counts_in(editor, cx));
        assert_eq!(
            counts,
            Some(inspections::Counts {
                errors: 1,
                warnings: 1,
                weak_warnings: 0
            })
        );
        assert!(cx.cx.cx.debug_bounds("inspections").is_some());

        cx.update_editor(|editor, _, cx| {
            inspections::choose_level(editor, inspections::HighlightLevel::None, cx)
        });
        cx.run_until_parked();
        cx.update_editor(|editor, _, _| {
            assert_eq!(editor.diagnostics_max_severity, DiagnosticSeverity::Off)
        });
        cx.update_editor(|editor, _, cx| {
            inspections::choose_level(editor, inspections::HighlightLevel::All, cx)
        });
        cx.run_until_parked();
        cx.update_editor(|editor, _, _| {
            assert_ne!(editor.diagnostics_max_severity, DiagnosticSeverity::Off)
        });
    }

    #[gpui::test]
    async fn test_code_vision_counts_the_usages_on_screen(cx: &mut TestAppContext) {
        cx.update(init);
        let mut cx = EditorLspTestContext::new_rust(
            lsp::ServerCapabilities {
                document_symbol_provider: Some(lsp::OneOf::Left(true)),
                references_provider: Some(lsp::OneOf::Left(true)),
                ..Default::default()
            },
            cx,
        )
        .await;
        cx.set_request_handler::<lsp::request::DocumentSymbolRequest, _, _>(|_, _, _| async move {
            #[allow(deprecated)]
            let symbol = lsp::DocumentSymbol {
                name: "used".to_string(),
                detail: None,
                kind: lsp::SymbolKind::FUNCTION,
                tags: None,
                deprecated: None,
                range: lsp::Range::new(lsp::Position::new(0, 0), lsp::Position::new(0, 12)),
                selection_range: lsp::Range::new(
                    lsp::Position::new(0, 3),
                    lsp::Position::new(0, 7),
                ),
                children: None,
            };
            // A function without a name, as TypeScript lists the callback of a call.
            #[allow(deprecated)]
            let callback = lsp::DocumentSymbol {
                name: "items.map() callback".to_string(),
                range: lsp::Range::new(lsp::Position::new(2, 4), lsp::Position::new(2, 10)),
                selection_range: lsp::Range::new(
                    lsp::Position::new(2, 4),
                    lsp::Position::new(2, 10),
                ),
                ..symbol.clone()
            };
            Ok(Some(lsp::DocumentSymbolResponse::Nested(vec![
                symbol, callback,
            ])))
        });
        let requests = Arc::new(AtomicUsize::new(0));
        cx.set_request_handler::<lsp::request::References, _, _>({
            let requests = requests.clone();
            move |url, _, _| {
                requests.fetch_add(1, Ordering::SeqCst);
                async move {
                    let location = |line, column| lsp::Location {
                        uri: url.clone(),
                        range: lsp::Range::new(
                            lsp::Position::new(line, column),
                            lsp::Position::new(line, column + 4),
                        ),
                    };
                    Ok(Some(vec![location(0, 3), location(2, 4)]))
                }
            }
        });
        cx.set_state("fn used() {}\nfn other() {\n    used();ˇ\n}\n");
        let scroll_position = |cx: &mut EditorLspTestContext| {
            cx.update_editor(|editor, window, cx| editor.snapshot(window, cx).scroll_position())
        };
        let before = scroll_position(&mut cx);
        wait_for_code_vision(&mut cx);

        let usages = cx.update_editor(|editor, _, cx| code_vision::usages_in(editor, cx));
        // The declaration itself is not a usage.
        assert_eq!(usages, [Some(1)]);
        // The line above the declaration leaves the caret and the view where they were.
        cx.assert_editor_state("fn used() {}\nfn other() {\n    used();ˇ\n}\n");
        assert_eq!(scroll_position(&mut cx), before);

        let counted = requests.load(Ordering::SeqCst);
        for row in [1., 0., 1., 0.] {
            cx.update_editor(|editor, window, cx| {
                editor.set_scroll_position(gpui::point(0., row), window, cx)
            });
            wait_for_code_vision(&mut cx);
        }
        assert_eq!(requests.load(Ordering::SeqCst), counted);

        cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.code_vision.get_or_insert_default().usages = Some(false);
                });
            });
        });
        wait_for_code_vision(&mut cx);
        cx.set_state("fn used() {}\nfn another() {\n    used();ˇ\n}\n");
        wait_for_code_vision(&mut cx);
        assert_eq!(requests.load(Ordering::SeqCst), counted);
        let usages = cx.update_editor(|editor, _, cx| code_vision::usages_in(editor, cx));
        assert!(usages.iter().all(Option::is_none), "{usages:?}");
    }

    #[gpui::test]
    async fn test_code_vision_starts_at_the_indentation_of_its_declaration(
        cx: &mut TestAppContext,
    ) {
        cx.update(init);
        let mut cx = EditorLspTestContext::new_rust(
            lsp::ServerCapabilities {
                document_symbol_provider: Some(lsp::OneOf::Left(true)),
                references_provider: Some(lsp::OneOf::Left(true)),
                ..Default::default()
            },
            cx,
        )
        .await;
        cx.set_request_handler::<lsp::request::DocumentSymbolRequest, _, _>(|_, _, _| async move {
            #[allow(deprecated)]
            let symbol = lsp::DocumentSymbol {
                name: "used".to_string(),
                detail: None,
                kind: lsp::SymbolKind::FUNCTION,
                tags: None,
                deprecated: None,
                range: lsp::Range::new(lsp::Position::new(1, 4), lsp::Position::new(1, 16)),
                selection_range: lsp::Range::new(
                    lsp::Position::new(1, 7),
                    lsp::Position::new(1, 11),
                ),
                children: None,
            };
            Ok(Some(lsp::DocumentSymbolResponse::Nested(vec![symbol])))
        });
        cx.set_request_handler::<lsp::request::References, _, _>(|url, _, _| async move {
            let range = lsp::Range::new(lsp::Position::new(1, 7), lsp::Position::new(1, 11));
            Ok(Some(vec![lsp::Location { uri: url, range }]))
        });
        cx.set_state("mod shop {\n    ˇfn used() {}\n}\n");
        wait_for_code_vision(&mut cx);

        // The position is the middle of a cursor on that character, without the margin that
        // stands between the gutter and the text.
        let first = cx.pixel_position("mod shop {\n    ˇfn used() {}\n}\n").x;
        let second = cx.pixel_position("mod shop {\n    fˇn used() {}\n}\n").x;
        let margin = cx.update_editor(|editor, window, cx| {
            let snapshot = editor.snapshot(window, cx);
            let style = editor.style(cx).clone();
            let font = window.text_system().resolve_font(&style.text.font());
            let font_size = style.text.font_size.to_pixels(window.rem_size());
            snapshot
                .gutter_dimensions(font, font_size, &style, window, cx)
                .margin
        });
        let declaration = first - (second - first) / 2. + margin;
        let line = cx
            .cx
            .cx
            .debug_bounds("code_vision_usages")
            .expect("the line above the declaration");
        assert!(
            (line.left() - declaration).abs() < gpui::px(1.),
            "the line starts at {:?}, the declaration at {declaration:?}",
            line.left()
        );
    }

    /// Lets the declarations be found and then those on screen be counted.
    fn wait_for_code_vision(cx: &mut EditorLspTestContext) {
        for delay in [800, 300] {
            cx.run_until_parked();
            cx.background_executor
                .advance_clock(Duration::from_millis(delay));
        }
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn test_move_statement_keeps_the_code_whole(cx: &mut TestAppContext) {
        let (_, mut cx) = open_editor("main.rs", cx).await;

        let start = "fn main() {\n    let a = 1;\n    // about b\n    let b = ˇ2;\n}\n";
        cx.set_state(start);
        cx.run_until_parked();
        cx.dispatch_action(MoveStatementUp);
        cx.assert_editor_state("fn main() {\n    // about b\n    let b = ˇ2;\n    let a = 1;\n}\n");
        cx.run_until_parked();
        cx.dispatch_action(MoveStatementDown);
        cx.assert_editor_state(start);
        cx.run_until_parked();
        // Nothing stands below the last statement of a block.
        cx.dispatch_action(MoveStatementDown);
        cx.assert_editor_state(start);

        cx.set_state(
            "struct S;\nimpl S {\n    fn a(&self) {}\n\n    fn bˇ(&self) {\n        1;\n    }\n}\n",
        );
        cx.run_until_parked();
        cx.dispatch_action(MoveStatementUp);
        cx.assert_editor_state(
            "struct S;\nimpl S {\n    fn bˇ(&self) {\n        1;\n    }\n\n    fn a(&self) {}\n}\n",
        );

        // The comma stays between the arguments.
        cx.set_state("fn main() {\n    call(\n        one,\n        twoˇ\n    );\n}\n");
        cx.run_until_parked();
        cx.dispatch_action(MoveStatementUp);
        cx.assert_editor_state("fn main() {\n    call(\n        twoˇ,\n        one\n    );\n}\n");
    }

    #[gpui::test]
    async fn test_move_statement_moves_the_line_of_plain_text(cx: &mut TestAppContext) {
        let (_, mut cx) = open_editor("notes.txt", cx).await;

        cx.set_state("one\ntwoˇ\n");
        cx.run_until_parked();
        cx.dispatch_action(MoveStatementUp);
        cx.assert_editor_state("twoˇ\none\n");
    }

    #[gpui::test]
    async fn test_column_mode_selects_columns_with_shift(cx: &mut TestAppContext) {
        let (_, mut cx) = open_editor("notes.txt", cx).await;

        cx.set_state("aˇbc\ndef\n");
        cx.dispatch_action(ToggleColumnMode);
        cx.dispatch_action(SelectDown);
        cx.assert_editor_state("aˇbc\ndˇef\n");

        cx.dispatch_action(ToggleColumnMode);
        cx.set_state("aˇbc\ndef\n");
        cx.dispatch_action(SelectDown);
        cx.assert_editor_state("a«bc\ndˇ»ef\n");
    }

    #[gpui::test]
    async fn test_the_menu_of_a_file_is_in_order(cx: &mut TestAppContext) {
        let (_, mut cx) = open_editor("main.rs", cx).await;

        cx.set_state("fn maˇin() {}\n");
        cx.dispatch_action(editor::actions::OpenContextMenu);
        cx.run_until_parked();
        let tops = [
            "MENU_ITEM-Show Context Actions",
            "MENU_ITEM-Cut",
            "MENU_ITEM-Column Selection Mode",
            "MENU_ITEM-Find Usages",
            "MENU_ITEM-Rename\u{2026}",
            "MENU_ITEM-Compare with Clipboard",
        ]
        .map(|selector| cx.cx.debug_bounds(selector).expect(selector).origin.y);
        assert!(tops.is_sorted(), "{tops:?}");
        assert!(cx.cx.debug_bounds("MENU_ITEM-Go to Definition").is_none());
    }

    #[gpui::test]
    async fn test_a_very_large_file_is_left_as_text(cx: &mut TestAppContext) {
        let large = "// a line of a large file\n".repeat(110_000);
        let (workspace, cx) = open_project(
            json!({ "large.rs": large, "small.rs": "fn main() {}\n" }),
            cx,
        )
        .await;
        let language =
            |editor: &Entity<Editor>, cx: &mut VisualTestContext| {
                editor.read_with(cx, |editor, cx| {
                    editor.buffer().read(cx).as_singleton().and_then(|buffer| {
                        buffer.read(cx).language().map(|language| language.name())
                    })
                })
            };

        open_file("small.rs", &workspace, cx).await;
        let small = active_editor(&workspace, cx);
        assert!(language(&small, cx).is_some());

        open_file("large.rs", &workspace, cx).await;
        let large = active_editor(&workspace, cx);
        assert!(language(&large, cx).is_none());

        // Saving and searching do not need a language.
        large.update_in(cx, |editor, window, cx| {
            editor.insert("needle\n", window, cx)
        });
        workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.save_active_item(SaveIntent::Save, window, cx)
            })
            .await
            .expect("the large file is saved");
        let fs = workspace.read_with(cx, |workspace, cx| {
            workspace.project().read(cx).fs().clone()
        });
        let saved = fs
            .load(path!("/root/large.rs").as_ref())
            .await
            .expect("the large file is read");
        assert!(saved.starts_with("needle\n// a line of a large file\n"));
        let snapshot = large.read_with(cx, |editor, cx| {
            editor
                .buffer()
                .read(cx)
                .as_singleton()
                .map(|buffer| buffer.read(cx).snapshot())
        });
        let query = SearchQuery::text(
            "needle",
            false,
            true,
            false,
            Default::default(),
            Default::default(),
            false,
            None,
        )
        .expect("the query is valid");
        let found = query
            .search(&snapshot.expect("the file has one buffer"), None)
            .await;
        assert_eq!(found, std::slice::from_ref(&(0..6)));

        let notice = cx.new(|_| LargeFileNotice::default());
        let location = notice.update_in(cx, |notice, window, cx| {
            notice.set_active_pane_item(Some(&large), window, cx)
        });
        assert_eq!(location, ToolbarItemLocation::Secondary);
        let location = notice.update_in(cx, |notice, window, cx| {
            notice.set_active_pane_item(Some(&small), window, cx)
        });
        assert_eq!(location, ToolbarItemLocation::Hidden);
    }

    #[gpui::test]
    async fn test_kept_documentation_opens_beside_the_code(cx: &mut TestAppContext) {
        let (workspace, mut cx) = open_editor("notes.txt", cx).await;

        for text in ["first", "second"] {
            cx.update_editor(|editor, window, cx| {
                let markdown = cx.new(|cx| Markdown::new(text.into(), None, None, cx));
                documentation::keep(markdown, editor, window, cx);
            });
            cx.run_until_parked();
        }

        let kept = workspace.read_with(&cx.cx, |workspace, cx| {
            workspace
                .items_of_type::<documentation::DocumentationTab>(cx)
                .map(|tab| tab.read(cx).markdown.read(cx).source().to_string())
                .collect::<Vec<_>>()
        });
        assert_eq!(kept, ["second"]);
        cx.update_editor(|editor, window, _| assert!(editor.is_focused(window)));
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
