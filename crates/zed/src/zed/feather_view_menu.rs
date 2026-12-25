//! Feather: the entries of View that switch what the window shows and what the editor shows, as
//! JetBrains IDEs have them under Appearance and Active Editor.

use feather_shell::NavigationBar;
use gpui::{App, MenuItem, ReadGlobal as _, actions};
use settings::{
    SettingsContent, SettingsStore, ShowWhitespaceSetting, UiDensity, update_settings_file,
};
use workspace::AppState;

use super::{ToggleFullScreen, reload_menus};

actions!(
    feather_view,
    [
        /// Makes rows, tabs and toolbars smaller, or gives them their usual size.
        ToggleCompactMode,
        /// Shows the main menu in the title bar, or puts it behind its button.
        ToggleMainMenu,
        /// Shows or hides the main toolbar.
        ToggleToolbar,
        /// Shows or hides the navigation bar.
        ToggleNavigationBar,
        /// Shows the tool window buttons at the sides of the window, or in the status bar.
        ToggleToolWindowBars,
        /// Shows or hides the status bar.
        ToggleStatusBar,
        /// Shows all spaces and tabs in the editors, or only those in a selection.
        ToggleWhitespaces,
    ]
);

/// What the window shows of the parts that can be switched.
#[derive(Clone, Copy, PartialEq)]
struct Shown {
    compact_mode: bool,
    main_menu: bool,
    toolbar: bool,
    navigation_bar: bool,
    tool_window_bars: bool,
    status_bar: bool,
}

fn shown(cx: &App) -> Shown {
    let settings = SettingsStore::global(cx).merged_settings();
    let title_bar = settings.title_bar.as_ref();
    let status_bar = settings
        .status_bar
        .as_ref()
        .and_then(|status_bar| status_bar.show)
        != Some(false);
    Shown {
        compact_mode: settings.theme.ui_density == Some(UiDensity::Compact),
        main_menu: title_bar.and_then(|title_bar| title_bar.show_menus) == Some(true),
        toolbar: title_bar.and_then(|title_bar| title_bar.show_main_toolbar) != Some(false),
        // It is a part of the status bar.
        navigation_bar: status_bar && !workspace::is_status_widget_hidden::<NavigationBar>(cx),
        tool_window_bars: settings.workspace.tool_window_stripes != Some(false),
        status_bar,
    }
}

/// The entries of View, Appearance that are marked while their part is shown.
pub(super) fn appearance_items(cx: &App) -> Vec<MenuItem> {
    let shown = shown(cx);
    vec![
        MenuItem::action("Full Screen", ToggleFullScreen),
        MenuItem::action("Compact Mode", ToggleCompactMode).checked(shown.compact_mode),
        MenuItem::separator(),
        MenuItem::action("Main Menu", ToggleMainMenu).checked(shown.main_menu),
        MenuItem::action("Toolbar", ToggleToolbar).checked(shown.toolbar),
        MenuItem::action("Navigation Bar", ToggleNavigationBar).checked(shown.navigation_bar),
        MenuItem::action("Tool Window Bars", ToggleToolWindowBars).checked(shown.tool_window_bars),
        MenuItem::action("Status Bar", ToggleStatusBar).checked(shown.status_bar),
    ]
}

/// The entries of View, Active Editor. Most of them hold for one editor, which the menus do not
/// know when they are made, so none is marked.
pub(super) fn active_editor_items() -> Vec<MenuItem> {
    vec![
        MenuItem::action("Soft-Wrap", editor::actions::ToggleSoftWrap),
        MenuItem::action("Show Line Numbers", editor::actions::ToggleLineNumbers),
        MenuItem::action("Show Whitespaces", ToggleWhitespaces),
        MenuItem::action("Show Indent Guides", editor::actions::ToggleIndentGuides),
        MenuItem::action("Show Inlay Hints", editor::actions::ToggleInlayHints),
    ]
}

fn write(cx: &App, change: impl 'static + Send + FnOnce(&mut SettingsContent)) {
    let fs = AppState::global(cx).fs.clone();
    update_settings_file(fs, cx, move |settings, _| change(settings));
}

/// The actions are global, so that Find Action has them whatever is hidden.
pub(super) fn init(cx: &mut App) {
    cx.on_action(|_: &ToggleCompactMode, cx| {
        let density = if shown(cx).compact_mode {
            UiDensity::Default
        } else {
            UiDensity::Compact
        };
        write(cx, move |settings| {
            settings.theme.ui_density = Some(density);
        });
    });
    cx.on_action(|_: &ToggleMainMenu, cx| {
        let show = !shown(cx).main_menu;
        write(cx, move |settings| {
            settings.title_bar.get_or_insert_default().show_menus = Some(show);
        });
    });
    cx.on_action(|_: &ToggleToolbar, cx| {
        let show = !shown(cx).toolbar;
        write(cx, move |settings| {
            settings.title_bar.get_or_insert_default().show_main_toolbar = Some(show);
        });
    });
    cx.on_action(|_: &ToggleNavigationBar, cx| {
        let Shown {
            navigation_bar,
            status_bar,
            ..
        } = shown(cx);
        workspace::set_status_widget_hidden::<NavigationBar>(navigation_bar, cx);
        if !navigation_bar && !status_bar {
            write(cx, |settings| {
                settings.status_bar.get_or_insert_default().show = Some(true);
            });
        }
    });
    cx.on_action(|_: &ToggleToolWindowBars, cx| {
        let show = !shown(cx).tool_window_bars;
        write(cx, move |settings| {
            settings.workspace.tool_window_stripes = Some(show);
        });
    });
    cx.on_action(|_: &ToggleStatusBar, cx| {
        let show = !shown(cx).status_bar;
        write(cx, move |settings| {
            settings.status_bar.get_or_insert_default().show = Some(show);
        });
    });
    cx.on_action(|_: &ToggleWhitespaces, cx| {
        let shows_all = SettingsStore::global(cx)
            .merged_settings()
            .project
            .all_languages
            .defaults
            .show_whitespaces
            == Some(ShowWhitespaceSetting::All);
        let whitespaces = if shows_all {
            ShowWhitespaceSetting::Selection
        } else {
            ShowWhitespaceSetting::All
        };
        write(cx, move |settings| {
            settings.project.all_languages.defaults.show_whitespaces = Some(whitespaces);
        });
    });

    // The marks in the menus follow the settings, also when they are changed elsewhere.
    let mut marked = shown(cx);
    cx.observe_global::<SettingsStore>(move |cx| {
        let now = shown(cx);
        if now != marked {
            marked = now;
            reload_menus(cx);
        }
    })
    .detach();
    workspace::observe_status_widgets(cx, reload_menus).detach();
}

#[cfg(test)]
mod tests {
    use gpui::{Action, OwnedMenu, OwnedMenuItem, TestAppContext};

    use super::*;
    use crate::zed::{app_menus, tests::init_test};

    /// Whether the entry of this name is marked, in whatever menu it stands.
    fn is_marked(name: &str, cx: &mut TestAppContext) -> bool {
        fn find(menus: &[OwnedMenu], name: &str) -> Option<bool> {
            menus.iter().find_map(|menu| {
                menu.items.iter().find_map(|item| match item {
                    OwnedMenuItem::Action {
                        name: entry,
                        checked,
                        ..
                    } if entry == name => Some(*checked),
                    OwnedMenuItem::Submenu(submenu) => find(std::slice::from_ref(submenu), name),
                    _ => None,
                })
            })
        }
        let menus = cx.update(|cx| cx.get_menus()).unwrap_or_default();
        find(&menus, name).unwrap_or_else(|| panic!("no entry {name}"))
    }

    fn switches() -> Vec<(&'static str, Box<dyn Action>)> {
        vec![
            ("Compact Mode", ToggleCompactMode.boxed_clone()),
            ("Main Menu", ToggleMainMenu.boxed_clone()),
            ("Toolbar", ToggleToolbar.boxed_clone()),
            ("Navigation Bar", ToggleNavigationBar.boxed_clone()),
            ("Tool Window Bars", ToggleToolWindowBars.boxed_clone()),
            ("Status Bar", ToggleStatusBar.boxed_clone()),
        ]
    }

    fn run(action: &dyn Action, cx: &mut TestAppContext) {
        cx.update(|cx| cx.dispatch_action(action));
        cx.run_until_parked();
    }

    async fn init_menus(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        app_state
            .fs
            .create_dir(paths::config_dir())
            .await
            .expect("the folder of the settings");
        cx.update(|cx| {
            let menus = app_menus(cx);
            cx.set_menus(menus);
        });
    }

    #[gpui::test]
    async fn each_entry_switches_its_part_and_shows_its_state(cx: &mut TestAppContext) {
        init_menus(cx).await;
        for (name, action) in switches() {
            let before = is_marked(name, cx);
            run(action.as_ref(), cx);
            assert_eq!(is_marked(name, cx), !before, "{name}");
            run(action.as_ref(), cx);
            assert_eq!(is_marked(name, cx), before, "{name}");
        }
    }

    #[gpui::test]
    async fn everything_hidden_can_be_shown_again(cx: &mut TestAppContext) {
        init_menus(cx).await;
        for (name, action) in switches() {
            if name != "Compact Mode" && is_marked(name, cx) {
                run(action.as_ref(), cx);
            }
        }
        let window = cx.add_empty_window();
        let available = window.update(|window, cx| window.available_actions(cx));
        for (name, action) in switches() {
            assert!(
                available
                    .iter()
                    .any(|available| available.partial_eq(action.as_ref())),
                "Find Action has no {name}"
            );
        }
        for (name, action) in switches() {
            if name != "Compact Mode" && !is_marked(name, cx) {
                run(action.as_ref(), cx);
            }
            assert!(name == "Compact Mode" || is_marked(name, cx), "{name}");
        }
    }

    #[gpui::test]
    async fn the_navigation_bar_brings_the_status_bar_with_it(cx: &mut TestAppContext) {
        init_menus(cx).await;
        run(&ToggleStatusBar, cx);
        assert!(!is_marked("Navigation Bar", cx));
        run(&ToggleNavigationBar, cx);
        assert!(is_marked("Status Bar", cx));
        assert!(is_marked("Navigation Bar", cx));
    }

    #[gpui::test]
    async fn show_whitespaces_switches_between_all_and_the_selection(cx: &mut TestAppContext) {
        init_menus(cx).await;
        let whitespaces = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                SettingsStore::global(cx)
                    .merged_settings()
                    .project
                    .all_languages
                    .defaults
                    .show_whitespaces
            })
        };
        run(&ToggleWhitespaces, cx);
        assert_eq!(whitespaces(cx), Some(ShowWhitespaceSetting::All));
        run(&ToggleWhitespaces, cx);
        assert_eq!(whitespaces(cx), Some(ShowWhitespaceSetting::Selection));
    }
}
