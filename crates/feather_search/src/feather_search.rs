//! The search surfaces Feather adds to the editor it is built from.

mod recent_files;
mod recent_locations;
mod search_everywhere;
mod sources;
mod switcher;

use gpui::{Action, App, actions};
use schemars::JsonSchema;
use serde::Deserialize;
use workspace::Workspace;

pub use recent_locations::toggle_recent_locations;

/// Opens the tool window that has this mnemonic in Recent Files or the Switcher.
#[derive(Clone, PartialEq, Debug, Deserialize, JsonSchema, Action)]
#[action(namespace = feather_search)]
pub struct PickToolWindow(pub String);

actions!(
    feather_search,
    [
        /// Searches classes, files, symbols, actions and text in one place.
        ToggleSearchEverywhere,
        /// Shows the recent files and the tool windows.
        ToggleRecentFiles,
        /// Switches between the open tabs and tool windows.
        ToggleSwitcher,
        /// Switches between the open tabs and tool windows in reverse order.
        ToggleSwitcherReverse,
        /// Shows the next Search Everywhere tab.
        SelectNextTab,
        /// Shows the previous Search Everywhere tab.
        SelectPreviousTab,
        /// Moves to the tool windows of Recent Files or the Switcher.
        SelectLeftColumn,
        /// Moves to the files of Recent Files or the Switcher.
        SelectRightColumn,
        /// Searches the files and libraries outside the project too, in Search Everywhere.
        ToggleNonProjectItems,
        /// Closes the selected tab or tool window, or takes the file out of Recent Files.
        RemoveRecentEntry,
    ]
);

pub fn init(cx: &mut App) {
    recent_locations::init(cx);
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        search_everywhere::register(workspace);
        recent_files::register(workspace);
        switcher::register(workspace);
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use editor::Editor;
    use gpui::{
        AppContext as _, Entity, Focusable as _, Modifiers, TestAppContext, UpdateGlobal as _,
        VisualTestContext,
    };
    use language::Point;
    use picker::Picker;
    use project::{Project, ProjectPath};
    use serde_json::json;
    use settings::{
        AutosaveSetting, DEFAULT_KEYMAP_PATH, KeybindSource, KeymapFile, SettingsStore,
    };
    use terminal_view::terminal_panel::{TerminalPanel, Toggle};
    use util::{path, rel_path::rel_path};
    use workspace::{AppState, ModalView, MultiWorkspace, Workspace};

    use super::*;
    use crate::{
        recent_files::{Entry, RecentFiles, Target, assign_mnemonics},
        recent_locations::RecentLocations,
        search_everywhere::{Row, SearchEverywhere, SearchEverywhereDelegate, Section, Tab},
        switcher::Switcher,
    };

    #[gpui::test]
    async fn test_search_everywhere_lists_files_and_actions(cx: &mut TestAppContext) {
        let (workspace, cx) =
            open_project(json!({ "toggle_notes.md": "", "other.txt": "" }), cx).await;
        open_file("other.txt", &workspace, cx).await;
        let picker = open_search_everywhere(&workspace, cx);

        set_query("toggle", &picker, cx);

        picker.read_with(cx, |picker, _| {
            let delegate = &picker.delegate;
            assert!(delegate.rows.contains(&Row::Header(Section::Files)));
            assert!(delegate.rows.contains(&Row::Header(Section::Actions)));
            assert_eq!(file_names(delegate), ["toggle_notes.md"]);
            assert!(!delegate.actions.items.is_empty());
            let shown_actions = delegate
                .rows
                .iter()
                .filter(|row| matches!(row, Row::Result(Section::Actions, _)))
                .count();
            assert!(shown_actions <= 8);
        });
    }

    #[gpui::test]
    async fn test_an_abbreviation_finds_its_action(cx: &mut TestAppContext) {
        let (workspace, cx) = open_project(json!({ "one.txt": "" }), cx).await;
        cx.update_global::<settings::SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.workspace.command_aliases.insert(
                    "zzq".to_string(),
                    settings::CommandAliasTarget::new("feather_search::ToggleSwitcher"),
                );
            });
        });
        let picker = open_search_everywhere(&workspace, cx);

        set_query("zzq", &picker, cx);

        picker.read_with(cx, |picker, _| {
            let delegate = &picker.delegate;
            let first = delegate
                .actions
                .items
                .first()
                .and_then(|found| delegate.commands.get(found.candidate_id))
                .and_then(|command| match &command.kind {
                    crate::sources::CommandKind::Action(action) => Some(action.name()),
                    crate::sources::CommandKind::Switch(_) => None,
                });
            assert_eq!(first, Some("feather_search::ToggleSwitcher"));
        });
    }

    #[gpui::test]
    async fn test_settings_are_listed_from_the_first_search_on(cx: &mut TestAppContext) {
        let (workspace, cx) = open_project(json!({ "other.txt": "" }), cx).await;
        cx.update(|_, cx| {
            cx.set_global(settings::SettingsDialogCatalog(|_| {
                settings::SettingsDialogContents {
                    pages: vec!["Keymap"],
                    switches: Vec::new(),
                }
            }));
        });
        let picker = open_search_everywhere(&workspace, cx);
        let settings_commands = |delegate: &SearchEverywhereDelegate| {
            delegate
                .commands
                .iter()
                .filter(|command| command.name.as_ref() == "Settings: Keymap")
                .count()
        };
        picker.read_with(cx, |picker, _| {
            assert_eq!(settings_commands(&picker.delegate), 0);
        });

        set_query("Settings: Keymap", &picker, cx);
        set_query("Keymap", &picker, cx);

        picker.read_with(cx, |picker, _| {
            assert_eq!(settings_commands(&picker.delegate), 1);
            assert!(!picker.delegate.actions.items.is_empty());
        });
    }

    #[gpui::test]
    async fn test_search_everywhere_tab_filters_sections(cx: &mut TestAppContext) {
        let (workspace, cx) =
            open_project(json!({ "toggle_notes.md": "", "other.txt": "" }), cx).await;
        open_file("other.txt", &workspace, cx).await;
        let picker = open_search_everywhere(&workspace, cx);
        set_query("toggle", &picker, cx);

        cx.simulate_keystrokes("tab tab");
        picker.read_with(cx, |picker, cx| {
            assert_eq!(picker.delegate.tab, Tab::Files);
            assert_eq!(picker.query(cx), "toggle");
            assert_eq!(picker.delegate.rows, [Row::Result(Section::Files, 0)]);
        });

        cx.simulate_keystrokes("tab tab");
        picker.read_with(cx, |picker, _| {
            assert_eq!(picker.delegate.tab, Tab::Actions);
            assert!(!picker.delegate.rows.is_empty());
            assert!(
                picker
                    .delegate
                    .rows
                    .iter()
                    .all(|row| matches!(row, Row::Result(Section::Actions, _)))
            );
        });
    }

    #[gpui::test]
    async fn test_search_everywhere_keeps_its_size(cx: &mut TestAppContext) {
        let (workspace, cx) = open_project(json!({ "other.txt": "" }), cx).await;
        let picker = open_search_everywhere(&workspace, cx);
        set_query("other", &picker, cx);
        let with_results = cx.debug_bounds("search-everywhere").expect("the popup");

        set_query("zzzzzzzz", &picker, cx);
        picker.read_with(cx, |picker, _| assert!(picker.delegate.rows.is_empty()));

        let without_results = cx.debug_bounds("search-everywhere").expect("the popup");
        assert_eq!(without_results.size, with_results.size);
    }

    #[gpui::test]
    async fn test_search_everywhere_stays_inside_a_small_zoomed_window(cx: &mut TestAppContext) {
        let (workspace, cx) = open_project(json!({ "one.txt": "" }), cx).await;
        cx.simulate_resize(gpui::size(gpui::px(1920.), gpui::px(1080.)));
        open_search_everywhere(&workspace, cx);
        let rem_size = cx.update(|window, _| window.rem_size());
        let usual = cx.debug_bounds("search-everywhere").expect("the popup");
        assert_eq!(usual.size.width, rem_size * 44.);

        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| settings.theme.ide_zoom = Some(200));
        });
        cx.simulate_resize(gpui::size(gpui::px(1024.), gpui::px(768.)));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let is_inside = |cx: &mut VisualTestContext| {
            let bounds = cx.debug_bounds("search-everywhere").expect("the popup");
            assert!(bounds.left() >= gpui::px(0.), "{bounds:?}");
            assert!(bounds.right() <= gpui::px(1024.), "{bounds:?}");
            assert!(bounds.bottom() <= gpui::px(768.), "{bounds:?}");
        };
        is_inside(cx);

        // With the preview under the results.
        let preview = cx.debug_bounds("ICON-Eye").expect("the preview button");
        cx.simulate_click(preview.center(), Modifiers::none());
        cx.run_until_parked();
        is_inside(cx);
    }

    #[gpui::test]
    async fn test_newer_query_replaces_older_results(cx: &mut TestAppContext) {
        let (workspace, cx) = open_project(
            json!({ "alpha.txt": "", "beta.txt": "", "other.md": "" }),
            cx,
        )
        .await;
        open_file("other.md", &workspace, cx).await;
        let picker = open_search_everywhere(&workspace, cx);

        picker.update_in(cx, |picker, window, cx| {
            picker.update_matches("alpha".to_string(), window, cx);
            picker.update_matches("beta".to_string(), window, cx);
        });
        cx.run_until_parked();

        picker.read_with(cx, |picker, _| {
            assert_eq!(file_names(&picker.delegate), ["beta.txt"]);
        });
    }

    #[gpui::test]
    async fn test_recent_files_order_and_filter(cx: &mut TestAppContext) {
        let (workspace, cx) =
            open_project(json!({ "one.txt": "", "two.txt": "", "six.txt": "" }), cx).await;
        open_file("one.txt", &workspace, cx).await;
        open_file("two.txt", &workspace, cx).await;
        open_file("six.txt", &workspace, cx).await;

        cx.dispatch_action(ToggleRecentFiles);
        cx.run_until_parked();
        let recent_files = active_modal::<RecentFiles>(&workspace, cx);
        recent_files.read_with(cx, |recent_files, _| {
            let files = &recent_files.columns.files;
            assert_eq!(files.visible_names(), ["two.txt", "one.txt", "six.txt"]);
            assert_eq!(files.selected, 0);
        });

        cx.simulate_keystrokes("down");
        recent_files.read_with(cx, |recent_files, _| {
            assert_eq!(recent_files.columns.files.selected, 1);
        });

        cx.simulate_input("one");
        recent_files.read_with(cx, |recent_files, _| {
            assert_eq!(recent_files.columns.files.visible_names(), ["one.txt"]);
        });
    }

    #[gpui::test]
    async fn test_delete_in_the_switcher_closes_the_tab(cx: &mut TestAppContext) {
        let (workspace, cx) =
            open_project(json!({ "1.txt": "", "2.txt": "", "3.txt": "" }), cx).await;
        for file in ["1.txt", "2.txt", "3.txt"] {
            open_file(file, &workspace, cx).await;
        }

        cx.simulate_modifiers_change(Modifiers::control());
        cx.dispatch_action(ToggleSwitcher);
        cx.run_until_parked();
        cx.dispatch_action(RemoveRecentEntry);
        cx.run_until_parked();

        // The Switcher stays, without the closed file.
        let switcher = active_modal::<Switcher>(&workspace, cx);
        switcher.read_with(cx, |switcher, _| {
            assert_eq!(switcher.columns.files.visible_names(), ["1.txt", "3.txt"]);
        });
        workspace.read_with(cx, |workspace, cx| {
            assert_eq!(workspace.items(cx).count(), 2);
        });
    }

    #[gpui::test]
    async fn test_switcher_opens_selection_on_release(cx: &mut TestAppContext) {
        let (workspace, cx) = open_project(
            json!({ "1.txt": "", "2.txt": "", "3.txt": "", "4.txt": "" }),
            cx,
        )
        .await;
        for file in ["1.txt", "2.txt", "3.txt", "4.txt"] {
            open_file(file, &workspace, cx).await;
        }

        cx.simulate_modifiers_change(Modifiers::control());
        cx.dispatch_action(ToggleSwitcher);
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-tab");
        let switcher = active_modal::<Switcher>(&workspace, cx);
        switcher.read_with(cx, |switcher, _| {
            let files = &switcher.columns.files;
            assert_eq!(files.visible_names(), ["3.txt", "2.txt", "1.txt", "4.txt"]);
            assert_eq!(files.selected, 1);
        });

        cx.simulate_modifiers_change(Modifiers::none());
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, cx| {
            assert!(workspace.active_modal::<Switcher>(cx).is_none());
            let editor = workspace.active_item_as::<Editor>(cx);
            assert_eq!(
                editor.map(|editor| editor.read(cx).title(cx).to_string()),
                Some("2.txt".to_string())
            );
        });
    }

    #[test]
    fn test_only_an_alt_shortcut_gives_a_tool_window_a_number() {
        let entry = |name: &'static str, mnemonic| Entry {
            name: name.into(),
            detail: Default::default(),
            icon: None,
            mnemonic,
            target: Target::RecentLocations,
        };
        let mut entries = [
            entry("Database", None),
            entry("Debug", Some('5')),
            entry("Dependencies", None),
        ];

        assign_mnemonics(&mut entries);

        let mnemonics = entries.map(|entry| entry.mnemonic);
        assert_eq!(mnemonics, [Some('D'), Some('5'), Some('A')]);
    }

    #[gpui::test]
    async fn test_a_tool_window_keeps_its_number_wherever_the_focus_is(cx: &mut TestAppContext) {
        let (workspace, cx) = open_project(json!({ "one.txt": "" }), cx).await;
        cx.update(|_, cx| {
            terminal_view::init(cx);
            cx.bind_keys([gpui::KeyBinding::new(
                "alt-7",
                Toggle,
                Some("SomewhereElse"),
            )]);
        });
        open_file("one.txt", &workspace, cx).await;
        workspace.update_in(cx, |workspace, window, cx| {
            let terminal_panel = cx.new(|cx| TerminalPanel::new(workspace, window, cx));
            workspace.add_panel(terminal_panel, window, cx);
        });

        cx.dispatch_action(ToggleSwitcher);
        cx.run_until_parked();

        active_modal::<Switcher>(&workspace, cx).read_with(cx, |switcher, _| {
            assert!(switcher.columns.tool_windows.by_mnemonic('7').is_some());
        });
    }

    #[gpui::test]
    async fn test_popups_list_a_panel_that_reads_the_workspace(cx: &mut TestAppContext) {
        let (workspace, cx) = open_project(json!({ "one.txt": "", "two.txt": "" }), cx).await;
        cx.update(|_, cx| terminal_view::init(cx));
        open_file("one.txt", &workspace, cx).await;
        open_file("two.txt", &workspace, cx).await;
        workspace.update_in(cx, |workspace, window, cx| {
            let terminal_panel = cx.new(|cx| TerminalPanel::new(workspace, window, cx));
            workspace.add_panel(terminal_panel, window, cx);
        });

        cx.dispatch_action(ToggleRecentFiles);
        cx.run_until_parked();
        active_modal::<RecentFiles>(&workspace, cx).read_with(cx, |recent_files, _| {
            let tool_windows = &recent_files.columns.tool_windows;
            assert_eq!(
                tool_windows.visible_names(),
                ["Terminal", "Recent Locations"]
            );
        });

        cx.dispatch_action(ToggleSwitcher);
        cx.run_until_parked();
        active_modal::<Switcher>(&workspace, cx).read_with(cx, |switcher, _| {
            let tool_windows = &switcher.columns.tool_windows;
            assert_eq!(tool_windows.visible_names(), ["Terminal"]);
        });
    }

    #[gpui::test]
    async fn test_popups_of_a_side_window_list_the_tool_windows_of_the_project(
        cx: &mut TestAppContext,
    ) {
        let (workspace, cx) = open_project(json!({ "one.txt": "" }), cx).await;
        cx.update(|_, cx| terminal_view::init(cx));
        let is_shown = std::rc::Rc::new(std::cell::Cell::new(false));
        workspace.update_in(cx, |workspace, window, cx| {
            let terminal_panel = cx.new(|cx| TerminalPanel::new(workspace, window, cx));
            workspace.add_panel(terminal_panel, window, cx);
            let is_shown = is_shown.clone();
            workspace.register_action(move |_, _: &Toggle, _, _| is_shown.set(true));
        });
        let main_window = cx
            .update(|window, _| window.window_handle())
            .downcast::<MultiWorkspace>()
            .expect("the root is a MultiWorkspace");
        let (side_window, side) = workspace::feather_side_windows::open_for_test(main_window, cx);
        let mut side_cx = VisualTestContext::from_window(side_window.into(), cx);
        side_cx.dispatch_action(ToggleSwitcher);
        side_cx.run_until_parked();
        active_modal::<Switcher>(&side, &mut side_cx).read_with(&side_cx, |switcher, _| {
            let tool_windows = &switcher.columns.tool_windows;
            assert_eq!(tool_windows.visible_names(), ["Terminal"]);
        });
        side_cx.dispatch_action(ToggleRecentFiles);
        side_cx.run_until_parked();
        let recent_files = active_modal::<RecentFiles>(&side, &mut side_cx);
        recent_files.read_with(&side_cx, |recent_files, _| {
            let tool_windows = &recent_files.columns.tool_windows;
            assert_eq!(
                tool_windows.visible_names(),
                ["Terminal", "Recent Locations"]
            );
        });
        side_cx.dispatch_action(SelectLeftColumn);
        recent_files.read_with(&side_cx, |recent_files, _| {
            assert!(matches!(
                recent_files.columns.selected_target(),
                Some(recent_files::Target::ToolWindow { .. })
            ));
        });
        for window in cx.windows() {
            window
                .update(cx, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        }
        side_cx.dispatch_action(menu::Confirm);
        side_cx.run_until_parked();
        cx.update(|_, cx| assert_eq!(cx.active_window(), Some(main_window.into())));
        assert!(is_shown.get(), "the main window did not get the action");
    }

    #[gpui::test]
    async fn test_text_tab_opens_match_at_its_row(cx: &mut TestAppContext) {
        let (workspace, cx) = open_project(
            json!({ "notes.txt": "first\nsecond\nthe needle\n", "other.txt": "" }),
            cx,
        )
        .await;
        open_file("other.txt", &workspace, cx).await;
        let picker = open_search_everywhere(&workspace, cx);

        // Text is the last but one tab, before Git.
        cx.simulate_keystrokes("shift-tab shift-tab");
        set_query("needle", &picker, cx);
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();

        picker.read_with(cx, |picker, _| {
            assert_eq!(picker.delegate.tab, Tab::Text);
            assert_eq!(picker.delegate.rows, [Row::Result(Section::Text, 0)]);
            let line_numbers = picker
                .delegate
                .text
                .items
                .iter()
                .map(|text_match| text_match.line_number)
                .collect::<Vec<_>>();
            assert_eq!(line_numbers, [3]);
        });

        cx.simulate_keystrokes("enter");

        let editor = workspace.read_with(cx, |workspace, cx| {
            assert!(workspace.active_modal::<SearchEverywhere>(cx).is_none());
            workspace
                .active_item_as::<Editor>(cx)
                .expect("an editor is active")
        });
        editor.update(cx, |editor, cx| {
            assert_eq!(editor.title(cx), "notes.txt");
            let cursor = editor
                .selections
                .newest::<Point>(&editor.display_snapshot(cx))
                .head();
            assert_eq!(cursor.row, 2);
        });
    }

    #[gpui::test]
    async fn test_all_tab_caps_each_section(cx: &mut TestAppContext) {
        let mut tree = serde_json::Map::new();
        for index in 0..12 {
            tree.insert(format!("match_{index:02}.txt"), json!(""));
        }
        tree.insert("other.md".to_string(), json!(""));
        let (workspace, cx) = open_project(serde_json::Value::Object(tree), cx).await;
        open_file("other.md", &workspace, cx).await;
        let picker = open_search_everywhere(&workspace, cx);

        set_query("match", &picker, cx);

        let shown_files = |delegate: &SearchEverywhereDelegate| {
            delegate
                .rows
                .iter()
                .filter(|row| matches!(row, Row::Result(Section::Files, _)))
                .count()
        };
        picker.read_with(cx, |picker, _| {
            assert_eq!(picker.delegate.files.items.len(), 12);
            assert_eq!(shown_files(&picker.delegate), 8);
        });

        cx.simulate_keystrokes("tab tab");
        picker.read_with(cx, |picker, _| {
            assert_eq!(picker.delegate.tab, Tab::Files);
            assert_eq!(shown_files(&picker.delegate), 12);
        });
    }

    #[gpui::test]
    async fn test_non_project_items_need_to_be_asked_for(cx: &mut TestAppContext) {
        let (workspace, cx) = open_project(
            json!({
                ".git": {},
                ".gitignore": "*.log\n",
                "build.log": "",
                "other.txt": "",
            }),
            cx,
        )
        .await;
        open_file("other.txt", &workspace, cx).await;
        let picker = open_search_everywhere(&workspace, cx);
        set_query("build", &picker, cx);
        picker.read_with(cx, |picker, _| {
            assert!(file_names(&picker.delegate).is_empty());
        });

        // Shift Shift a second time.
        cx.dispatch_action(ToggleSearchEverywhere);
        cx.run_until_parked();

        picker.read_with(cx, |picker, _| {
            assert!(picker.delegate.include_non_project);
            assert_eq!(file_names(&picker.delegate), ["build.log"]);
        });
        cx.simulate_keystrokes("alt-n");
        picker.read_with(cx, |picker, _| {
            assert!(!picker.delegate.include_non_project);
        });
    }

    #[gpui::test]
    async fn test_delete_takes_a_file_out_of_recent_files(cx: &mut TestAppContext) {
        let (workspace, cx) =
            open_project(json!({ "one.txt": "", "two.txt": "", "six.txt": "" }), cx).await;
        open_file("one.txt", &workspace, cx).await;
        open_file("two.txt", &workspace, cx).await;
        open_file("six.txt", &workspace, cx).await;
        cx.dispatch_action(ToggleRecentFiles);
        cx.run_until_parked();

        cx.simulate_keystrokes("delete");
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, cx| {
            assert_eq!(workspace.items(cx).count(), 2);
        });
        active_modal::<RecentFiles>(&workspace, cx).read_with(cx, |recent_files, _| {
            assert_eq!(
                recent_files.columns.files.visible_names(),
                ["one.txt", "six.txt"]
            );
        });
        cx.simulate_keystrokes("escape");
        cx.dispatch_action(ToggleRecentFiles);
        cx.run_until_parked();
        active_modal::<RecentFiles>(&workspace, cx).read_with(cx, |recent_files, _| {
            assert_eq!(
                recent_files.columns.files.visible_names(),
                ["one.txt", "six.txt"]
            );
        });
    }

    #[gpui::test]
    async fn test_delete_in_recent_files_asks_about_unsaved_changes(cx: &mut TestAppContext) {
        let (workspace, cx) = open_project(json!({ "one.txt": "", "two.txt": "" }), cx).await;
        // With the shipped autosave the file would be saved on closing, without a question.
        cx.update(|_, cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.workspace.autosave = Some(AutosaveSetting::Off);
                });
            });
        });
        open_file("one.txt", &workspace, cx).await;
        let editor = workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item_as::<Editor>(cx)
                .expect("an editor is active")
        });
        editor.update_in(cx, |editor, window, cx| {
            editor.insert("unsaved", window, cx);
        });
        open_file("two.txt", &workspace, cx).await;
        cx.dispatch_action(ToggleRecentFiles);
        cx.run_until_parked();

        cx.simulate_keystrokes("delete");
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, cx| {
            assert_eq!(workspace.items(cx).count(), 2);
        });
        editor.read_with(cx, |editor, cx| assert_eq!(editor.text(cx), "unsaved"));
        // The popup is as before, and has the keyboard again.
        active_modal::<RecentFiles>(&workspace, cx).update_in(cx, |recent_files, window, cx| {
            assert_eq!(
                recent_files.columns.files.visible_names(),
                ["one.txt", "two.txt"]
            );
            assert!(recent_files.focus_handle(cx).is_focused(window));
        });
    }

    #[gpui::test]
    async fn test_edited_files_and_places(cx: &mut TestAppContext) {
        let text = (1..=60)
            .map(|line| format!("line {line}\n"))
            .collect::<String>();
        let (workspace, cx) = open_project(json!({ "notes.txt": text, "other.txt": "" }), cx).await;
        open_file("notes.txt", &workspace, cx).await;
        let editor = workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item_as::<Editor>(cx)
                .expect("an editor is active")
        });
        editor.update_in(cx, |editor, window, cx| {
            editor.go_to_singleton_buffer_point(Point::new(30, 0), window, cx);
            editor.insert("edited ", window, cx);
        });
        open_file("other.txt", &workspace, cx).await;

        cx.dispatch_action(ToggleRecentFiles);
        cx.run_until_parked();
        cx.dispatch_action(ToggleRecentFiles);
        cx.run_until_parked();
        active_modal::<RecentFiles>(&workspace, cx).read_with(cx, |recent_files, _| {
            assert!(recent_files.edited_only);
            assert_eq!(recent_files.columns.files.visible_names(), ["notes.txt"]);
        });
        cx.simulate_keystrokes("escape");

        // The choice is kept for the next popup, as for the one after a restart.
        cx.run_until_parked();
        cx.dispatch_action(ToggleRecentFiles);
        cx.run_until_parked();
        active_modal::<RecentFiles>(&workspace, cx).read_with(cx, |recent_files, _| {
            assert!(recent_files.edited_only);
            assert_eq!(recent_files.columns.files.visible_names(), ["notes.txt"]);
        });
        cx.simulate_keystrokes("escape");

        workspace.update_in(cx, |workspace, window, cx| {
            toggle_recent_locations(workspace, window, cx);
        });
        cx.run_until_parked();
        workspace.update_in(cx, |workspace, window, cx| {
            toggle_recent_locations(workspace, window, cx);
        });
        cx.run_until_parked();
        let popup = active_modal::<RecentLocations>(&workspace, cx);
        popup.read_with(cx, |popup, cx| {
            let delegate = &popup.picker.read(cx).delegate;
            assert!(delegate.edited_only);
            let shown = delegate.shown();
            assert_eq!(shown.len(), 1);
            let (title, code) = &shown[0];
            assert_eq!(title, "notes.txt:31");
            assert_eq!(code, "line 29\nline 30\nedited line 31\nline 32\nline 33");
        });
    }

    #[gpui::test]
    async fn test_recent_locations_goes_back_to_a_line(cx: &mut TestAppContext) {
        let text = (1..=60)
            .map(|line| format!("line {line}\n"))
            .collect::<String>();
        let (workspace, cx) = open_project(json!({ "notes.txt": text, "other.txt": "" }), cx).await;
        open_file("notes.txt", &workspace, cx).await;
        let editor = workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item_as::<Editor>(cx)
                .expect("an editor is active")
        });
        editor.update_in(cx, |editor, window, cx| {
            editor.go_to_singleton_buffer_point(Point::new(30, 0), window, cx);
        });
        open_file("other.txt", &workspace, cx).await;

        workspace.update_in(cx, |workspace, window, cx| {
            toggle_recent_locations(workspace, window, cx);
        });
        cx.run_until_parked();
        active_modal::<RecentLocations>(&workspace, cx).read_with(cx, |popup, cx| {
            let shown = popup.picker.read(cx).delegate.shown();
            assert_eq!(
                shown.first().map(|(title, _)| title.as_str()),
                Some("notes.txt:31")
            );
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        let editor = workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item_as::<Editor>(cx)
                .expect("an editor is active")
        });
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
    async fn test_delete_closes_a_tab_in_the_switcher(cx: &mut TestAppContext) {
        let (workspace, cx) =
            open_project(json!({ "1.txt": "", "2.txt": "", "3.txt": "" }), cx).await;
        for file in ["1.txt", "2.txt", "3.txt"] {
            open_file(file, &workspace, cx).await;
        }
        cx.simulate_modifiers_change(Modifiers::control());
        cx.dispatch_action(ToggleSwitcher);
        cx.run_until_parked();

        cx.simulate_keystrokes("ctrl-delete");
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, cx| {
            let titles = workspace
                .items(cx)
                .map(|item| item.tab_content_text(0, cx).to_string())
                .collect::<Vec<_>>();
            assert_eq!(titles, ["1.txt", "3.txt"]);
        });
    }

    #[test]
    fn test_switches_are_told_apart_by_their_sections() {
        let switch = |title, page, section| settings::SettingSwitch {
            title,
            page,
            section,
            pick: |_| None,
            write: |_, _, _| {},
        };
        let names = crate::sources::switch_names(&[
            switch("Show Line Numbers", "Editor Appearance", "Gutter"),
            switch("Enabled", "Version Control", "Git Gutter"),
            switch("File Icons", "Tool Windows", "Project Panel"),
            switch("File Icons", "Tool Windows", "Structure"),
            switch("Starts Open", "Tool Windows", "Database"),
            switch("Starts Open", "Terminal", "Database"),
        ]);
        let names = names.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                "Show Line Numbers",
                "Git Gutter: Enabled",
                "Project Panel: File Icons",
                "Structure: File Icons",
                "Tool Windows, Database: Starts Open",
                "Terminal, Database: Starts Open",
            ]
        );
    }

    fn bind_keymaps(cx: &mut App) {
        let mut key_bindings =
            KeymapFile::load_asset_allow_partial_failure(DEFAULT_KEYMAP_PATH, cx)
                .expect("the default keymap loads");
        for key_binding in &mut key_bindings {
            key_binding.set_meta(KeybindSource::Default.meta());
        }
        cx.bind_keys(key_bindings);
        cx.bind_keys(
            KeymapFile::load_asset(
                "keymaps/feather/default.json",
                Some(KeybindSource::Default),
                cx,
            )
            .expect("every binding of the popup keymap loads"),
        );
    }

    async fn open_project(
        tree: serde_json::Value,
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, &mut VisualTestContext) {
        let app_state: Arc<AppState> = cx.update(|cx| {
            let app_state = AppState::test(cx);
            // Every test has its own, as the popups keep their choices there.
            cx.set_global(db::AppDatabase::test_new());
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
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        (workspace, cx)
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

    fn active_modal<V: ModalView>(
        workspace: &Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) -> Entity<V> {
        workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<V>(cx).expect("the popup is open")
        })
    }

    fn open_search_everywhere(
        workspace: &Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) -> Entity<Picker<SearchEverywhereDelegate>> {
        cx.dispatch_action(ToggleSearchEverywhere);
        cx.run_until_parked();
        active_modal::<SearchEverywhere>(workspace, cx)
            .read_with(cx, |search_everywhere, _| search_everywhere.picker.clone())
    }

    fn set_query(
        query: &str,
        picker: &Entity<Picker<SearchEverywhereDelegate>>,
        cx: &mut VisualTestContext,
    ) {
        picker.update_in(cx, |picker, window, cx| {
            picker.set_query(query, window, cx);
        });
        cx.run_until_parked();
    }

    fn file_names(delegate: &SearchEverywhereDelegate) -> Vec<String> {
        delegate
            .files
            .items
            .iter()
            .map(|file| file.name.to_string())
            .collect()
    }
}
