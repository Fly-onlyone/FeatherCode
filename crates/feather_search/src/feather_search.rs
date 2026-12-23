//! The search surfaces Feather adds to the editor it is built from.

mod recent_files;
mod search_everywhere;
mod sources;
mod switcher;

use gpui::{App, actions};
use workspace::Workspace;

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
        /// Closes the tab of the file that is marked in the Switcher.
        CloseSelected,
        /// Shows the next Search Everywhere tab.
        SelectNextTab,
        /// Shows the previous Search Everywhere tab.
        SelectPreviousTab,
        /// Moves to the tool windows of Recent Files or the Switcher.
        SelectLeftColumn,
        /// Moves to the files of Recent Files or the Switcher.
        SelectRightColumn,
    ]
);

pub fn init(cx: &mut App) {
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
    use gpui::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext};
    use language::Point;
    use picker::Picker;
    use project::{Project, ProjectPath};
    use serde_json::json;
    use settings::{DEFAULT_KEYMAP_PATH, KeybindSource, KeymapFile};
    use terminal_view::terminal_panel::TerminalPanel;
    use util::{path, rel_path::rel_path};
    use workspace::{AppState, ModalView, MultiWorkspace, Workspace};

    use super::*;
    use crate::{
        recent_files::RecentFiles,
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
                .map(|command| command.action.name());
            assert_eq!(first, Some("feather_search::ToggleSwitcher"));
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
        cx.dispatch_action(CloseSelected);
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
            assert_eq!(tool_windows.visible_names(), ["Terminal"]);
        });

        cx.dispatch_action(ToggleSwitcher);
        cx.run_until_parked();
        active_modal::<Switcher>(&workspace, cx).read_with(cx, |switcher, _| {
            let tool_windows = &switcher.columns.tool_windows;
            assert_eq!(tool_windows.visible_names(), ["Terminal"]);
        });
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

        cx.simulate_keystrokes("shift-tab");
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
