//! The parts Feather adds to the window around the workspace's panes and docks.

mod customize_toolbar;
mod feather_read_only_indicator;
mod indent_indicator;
mod main_toolbar;
mod navigation_bar;
mod side_title_bar;
mod stop;
mod tool_window_stripe;
mod tool_window_tree;
mod zed_import;

use gpui::{App, AppContext as _, actions};
use title_bar::TitleBar;
use workspace::Workspace;

pub use customize_toolbar::ToolbarPart;
pub use feather_read_only_indicator::ReadOnlyIndicator;
pub use indent_indicator::IndentIndicator;
pub use main_toolbar::{MainToolbar, NewSessionSlot};
pub use navigation_bar::NavigationBar;
use side_title_bar::SideTitleBar;
pub use stop::Stop;
pub use tool_window_stripe::{StripeSide, ToolWindowStripe};
pub use tool_window_tree::{
    FileTree, FocusFilter, PreviewSelectedEntry, empty_state, file_label, file_row, filter_field,
    tree_row, tree_side_padding,
};

actions!(
    feather_shell,
    [
        /// Move the focus to the navigation bar, at the folder of the current file.
        FocusNavigationBar,
        /// Choose what the main toolbar holds.
        CustomizeToolbar
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        stop::register(workspace);
        customize_toolbar::register(workspace);
        workspace.register_action(|workspace, _: &FocusNavigationBar, window, cx| {
            if let Some(navigation_bar) = workspace
                .status_bar()
                .read(cx)
                .item_of_type::<NavigationBar>()
            {
                navigation_bar.update(cx, |navigation_bar, cx| {
                    navigation_bar.focus_folder(window, cx)
                });
            }
        });
        // The tool windows are in the main window, and so are the questions about the project.
        if workspace.is_side_window() {
            if let Some(window) = window {
                let this = cx.entity();
                let title_bar = cx.new(|cx| SideTitleBar::new(this, cx));
                workspace.set_titlebar_item(title_bar.into(), window, cx);
            }
            return;
        }
        let left_stripe = cx.new(|cx| ToolWindowStripe::new(StripeSide::Left, workspace, cx));
        let right_stripe = cx.new(|cx| ToolWindowStripe::new(StripeSide::Right, workspace, cx));
        workspace.set_left_stripe(left_stripe.into(), cx);
        workspace.set_right_stripe(right_stripe.into(), cx);
        zed_import::init(workspace, cx);
    })
    .detach();

    // A title bar is built anew each time it is shown again, so the toolbar follows the title
    // bar and not the workspace. It also makes the order of the two `init` calls irrelevant.
    cx.observe_new(|title_bar: &mut TitleBar, _window, cx| {
        let workspace = title_bar.workspace();
        let project = title_bar.project().clone();
        let [left, center, right] = ToolbarPart::ALL.map(|part| {
            let (workspace, project) = (workspace.clone(), project.clone());
            cx.new(|cx| MainToolbar::new(workspace, project, cx).in_part(part))
        });
        title_bar.set_main_toolbar_parts(left.into(), center.into(), cx);
        title_bar.set_main_toolbar(right.into(), cx);
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use fs::FakeFs;
    use gpui::{Focusable as _, KeyContext, Keystroke, TestAppContext};
    use project::Project;
    use serde_json::{Value, json};
    use settings::{KeybindSource, KeymapFile, SettingsStore};
    use util::path;
    use workspace::MultiWorkspace;

    #[gpui::test]
    fn ctrl_f2_stops_wherever_the_focus_is(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            // In the order in which the program loads them.
            for asset_path in [
                settings::DEFAULT_KEYMAP_PATH,
                "keymaps/linux/jetbrains.json",
                "keymaps/feather/jetbrains.json",
            ] {
                let bindings =
                    KeymapFile::load_asset_allow_partial_failure(asset_path, cx).unwrap();
                cx.bind_keys(bindings);
            }
            let keystroke = Keystroke::parse("ctrl-f2").unwrap();
            for focused in ["Editor mode=full", "Terminal", "ProjectPanel"] {
                let context_stack =
                    ["Workspace", focused].map(|context| KeyContext::parse(context).unwrap());
                let (bindings, _) = cx
                    .key_bindings()
                    .borrow()
                    .bindings_for_input(std::slice::from_ref(&keystroke), &context_stack);
                assert_eq!(
                    bindings.first().map(|binding| binding.action().name()),
                    Some("feather_shell::Stop"),
                    "{focused}"
                );
            }
        });
    }

    /// The keys of "Zoom IDE" and of the size of the code, where the focus usually is.
    #[gpui::test]
    fn the_zoom_keys_work_in_editors_and_tool_windows(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            // Every keymap of the program, in the order in which it loads them.
            for asset_path in [
                settings::DEFAULT_KEYMAP_PATH,
                "keymaps/linux/jetbrains.json",
                "keymaps/feather/default.json",
                "keymaps/feather/commit_window.json",
                "keymaps/feather/tool_windows.json",
                "keymaps/feather/templates.json",
                "keymaps/feather/database.json",
                "keymaps/feather/http_client.json",
                "keymaps/feather/editor.json",
                "keymaps/feather/git_history.json",
                "keymaps/feather/merge.json",
                "keymaps/feather/jetbrains.json",
                settings::VIM_KEYMAP_PATH,
                settings::SPECIFIC_OVERRIDES_KEYMAP_PATH,
            ] {
                // A keymap whose actions all belong to crates that are not linked here is an error.
                if let Ok(bindings) = KeymapFile::load_asset_allow_partial_failure(asset_path, cx) {
                    cx.bind_keys(bindings);
                }
            }
            for (keys, action_name) in [
                ("alt-shift-=", "zed::ZoomIdeIn"),
                ("alt-shift--", "zed::ZoomIdeOut"),
                ("alt-shift-0", "zed::ResetIdeZoom"),
                ("alt-shift-.", "zed::IncreaseBufferFontSize"),
                ("alt-shift-,", "zed::DecreaseBufferFontSize"),
            ] {
                let keystroke = Keystroke::parse(keys).unwrap();
                for focused in [
                    &["Workspace", "Pane", "Editor mode=full"][..],
                    &["Workspace", "Pane", "Editor mode=full extension=md"],
                    &["Workspace", "Dock", "Terminal"],
                    &["Workspace", "Dock", "ProjectPanel"],
                    &["Workspace", "Dock", "GitPanel", "Editor mode=auto_height"],
                    &["Workspace"],
                ] {
                    let context_stack = focused
                        .iter()
                        .map(|context| KeyContext::parse(context).unwrap())
                        .collect::<Vec<_>>();
                    let (bindings, _) = cx
                        .key_bindings()
                        .borrow()
                        .bindings_for_input(std::slice::from_ref(&keystroke), &context_stack);
                    assert_eq!(
                        bindings.first().map(|binding| binding.action().name()),
                        Some(action_name),
                        "{keys} with {focused:?}"
                    );
                }
            }
        });
    }

    /// What hints and tooltips say in an empty editor area, with the JetBrains keymap.
    #[gpui::test]
    async fn the_shown_shortcuts_are_the_expected_ones(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            // In the order in which the program loads them.
            for (asset_path, source) in [
                (settings::DEFAULT_KEYMAP_PATH, KeybindSource::Default),
                ("keymaps/linux/jetbrains.json", KeybindSource::Base),
                ("keymaps/feather/jetbrains.json", KeybindSource::Base),
            ] {
                let mut bindings =
                    KeymapFile::load_asset_allow_partial_failure(asset_path, cx).unwrap();
                for binding in &mut bindings {
                    binding.set_meta(source.meta());
                }
                cx.bind_keys(bindings);
            }
        });
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/project"), json!({})).await;
        let project = Project::test(fs, [path!("/project").as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let pane = multi_workspace.read_with(cx, |multi_workspace, cx| {
            multi_workspace.workspace().read(cx).active_pane().clone()
        });
        cx.run_until_parked();

        // F10 names the menu that it opens, which has to be the first one of the program.
        let menus = include_str!("../../zed/src/zed/app_menus.rs").replace("\r\n", "\n");
        let (first_menu, _) = menus
            .split_once("\n    let mut menus = vec![\n        Menu {\n            name: \"")
            .and_then(|(_, rest)| rest.split_once('"'))
            .unwrap();

        cx.update(|window, cx| {
            let focus_handle = pane.focus_handle(cx);
            let shown = |action_name: &str, data: Option<Value>| {
                let action = cx.build_action(action_name, data).unwrap();
                ui::KeyBinding::for_action_in(action.as_ref(), &focus_handle, cx)
                    .keyboard_shortcut_text(window, cx)
                    .map(|text| text.to_string())
            };
            assert_eq!(
                shown("file_finder::Toggle", None).as_deref(),
                Some("Ctrl+Shift+N")
            );
            assert_eq!(
                shown("app_menu::OpenApplicationMenu", Some(json!(first_menu))).as_deref(),
                Some("F10")
            );

            let go_to_file = cx.build_action("file_finder::Toggle", None).unwrap();
            let other_binding = [Keystroke::parse("ctrl-alt-n").unwrap()];
            assert!(
                window
                    .bindings_for_action_in(go_to_file.as_ref(), &focus_handle)
                    .iter()
                    .any(|binding| binding.match_keystrokes(&other_binding) == Some(false))
            );
        });
    }
}
