use std::rc::Rc;

use gpui::{Action, AnyView, Entity, Focusable as _, Subscription, WeakEntity};
use project::Project;
use settings::{Settings as _, SettingsStore};
use terminal::{TaskStatus, Terminal};
use terminal_view::{TerminalView, terminal_panel::TerminalPanel};
use title_bar::platform_title_bar::TitleBarSettings;
use ui::{Tooltip, prelude::*};
use util::{ResultExt as _, truncate_and_trailoff};
use workspace::Workspace;

const MAX_RUN_TARGET_NAME_LENGTH: usize = 40;

/// The buttons at the right of the title bar: the run widget, Search Everywhere and
/// Settings.
pub struct MainToolbar {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    _subscriptions: Vec<Subscription>,
}

type ToolbarCallback = Rc<dyn Fn(&mut Window, &mut App)>;

type ActionBuilder = fn(&App) -> Option<Box<dyn Action>>;

/// What the run widget shows and does.
struct RunTarget {
    name: SharedString,
    run: ToolbarCallback,
    debug: ToolbarCallback,
    /// Present only while there is something to stop.
    stop: Option<ToolbarCallback>,
}

fn run_target_name(last_task_label: Option<&str>) -> SharedString {
    match last_task_label {
        Some(label) => truncate_and_trailoff(label, MAX_RUN_TARGET_NAME_LENGTH).into(),
        None => "Select Task".into(),
    }
}

fn shows_stop_button(has_running_task: bool, has_debug_session: bool) -> bool {
    has_running_task || has_debug_session
}

fn spawn_action(_: &App) -> Option<Box<dyn Action>> {
    Some(Box::new(zed_actions::Spawn::modal()))
}

fn rerun_action(_: &App) -> Option<Box<dyn Action>> {
    Some(Box::new(zed_actions::Rerun::default()))
}

fn settings_action(_: &App) -> Option<Box<dyn Action>> {
    Some(Box::new(zed_actions::OpenSettings))
}

// By name, so that this crate does not depend on the debugger's UI.
fn debug_action(cx: &App) -> Option<Box<dyn Action>> {
    cx.build_action("debugger::Rerun", None).log_err()
}

// By name, so that this crate does not depend on the search's UI.
fn search_everywhere_action(cx: &App) -> Option<Box<dyn Action>> {
    cx.build_action("feather_search::ToggleSearchEverywhere", None)
        .or_else(|_| cx.build_action("command_palette::Toggle", None))
        .log_err()
}

fn action_tooltip(
    title: &'static str,
    action: ActionBuilder,
) -> impl Fn(&mut Window, &mut App) -> AnyView {
    move |_, cx| match action(cx) {
        Some(action) => Tooltip::for_action(title, &*action, cx),
        None => Tooltip::simple(title, cx),
    }
}

fn running_task_terminals(workspace: &Workspace, cx: &App) -> Vec<Entity<Terminal>> {
    let mut terminal_views = workspace
        .items_of_type::<TerminalView>(cx)
        .collect::<Vec<_>>();
    if let Some(terminal_panel) = workspace.panel::<TerminalPanel>(cx) {
        for pane in terminal_panel.read(cx).panes() {
            terminal_views.extend(pane.read(cx).items_of_type::<TerminalView>());
        }
    }
    terminal_views
        .iter()
        .map(|terminal_view| terminal_view.read(cx).terminal())
        .filter(|terminal| {
            terminal
                .read(cx)
                .task()
                .is_some_and(|task| task.status == TaskStatus::Running)
        })
        .cloned()
        .collect()
}

fn has_live_debug_session(project: &Entity<Project>, cx: &App) -> bool {
    let dap_store = project.read(cx).dap_store();
    dap_store
        .read(cx)
        .sessions()
        .any(|session| !session.read(cx).is_terminated())
}

fn stop_tasks_and_debug_sessions(
    workspace: &WeakEntity<Workspace>,
    project: &Entity<Project>,
    cx: &mut App,
) {
    if let Some(workspace) = workspace.upgrade() {
        let terminals = running_task_terminals(workspace.read(cx), cx);
        for terminal in terminals {
            terminal.update(cx, |terminal, _| terminal.kill_active_task());
        }
    }
    let dap_store = project.read(cx).dap_store();
    dap_store
        .update(cx, |dap_store, cx| dap_store.shutdown_sessions(cx))
        .detach();
}

impl MainToolbar {
    pub fn new(
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        cx: &mut Context<Self>,
    ) -> Self {
        let dap_store = project.read(cx).dap_store();
        let this = cx.weak_entity();
        let subscriptions = vec![
            cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
            cx.subscribe(&dap_store, |_, _, _, cx| cx.notify()),
            // A task can start in a terminal that nothing has drawn yet, such as one in a
            // closed dock, so nothing else would redraw the Stop button.
            cx.observe_new(move |_: &mut TerminalView, _, cx| {
                this.update(cx, |_, cx| cx.notify()).log_err();
            }),
        ];
        Self {
            workspace,
            project,
            _subscriptions: subscriptions,
        }
    }

    fn last_task_label(&self, cx: &App) -> Option<String> {
        self.project
            .read(cx)
            .task_store()
            .read(cx)
            .task_inventory()?
            .read(cx)
            .last_scheduled_task(None)
            .map(|(_, task)| task.resolved_label)
    }

    fn dispatching(&self, action: ActionBuilder) -> ToolbarCallback {
        let workspace = self.workspace.clone();
        Rc::new(move |window: &mut Window, cx: &mut App| {
            let Some(action) = action(cx) else {
                return;
            };
            // With nothing focused, a dispatched action starts above the workspace's handlers.
            if window.focused(cx).is_none()
                && let Some(workspace) = workspace.upgrade()
            {
                let focus_handle = workspace.read(cx).focus_handle(cx);
                window.focus(&focus_handle, cx);
            }
            window.dispatch_action(action, cx);
        })
    }

    fn run_target(&self, cx: &App) -> RunTarget {
        let has_running_task = self
            .workspace
            .upgrade()
            .is_some_and(|workspace| !running_task_terminals(workspace.read(cx), cx).is_empty());
        let has_debug_session = has_live_debug_session(&self.project, cx);
        let stop = shows_stop_button(has_running_task, has_debug_session).then(|| {
            let workspace = self.workspace.clone();
            let project = self.project.clone();
            Rc::new(move |_: &mut Window, cx: &mut App| {
                stop_tasks_and_debug_sessions(&workspace, &project, cx)
            }) as ToolbarCallback
        });
        RunTarget {
            name: run_target_name(self.last_task_label(cx).as_deref()),
            run: self.dispatching(rerun_action),
            debug: self.dispatching(debug_action),
            stop,
        }
    }
}

impl Render for MainToolbar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !TitleBarSettings::get_global(cx).show_main_toolbar {
            return div();
        }

        let RunTarget {
            name,
            run,
            debug,
            stop,
        } = self.run_target(cx);
        let select = self.dispatching(spawn_action);
        let search = self.dispatching(search_everywhere_action);
        let open_settings = self.dispatching(settings_action);

        h_flex()
            .debug_selector(|| "main-toolbar".into())
            .gap_1()
            .child(
                Button::new("main-toolbar-run-target", name)
                    .label_size(LabelSize::Small)
                    .end_icon(
                        Icon::new(IconName::ChevronDown)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .tab_index(0isize)
                    .tooltip(action_tooltip("Select Task", spawn_action))
                    .on_click(move |_, window, cx| select(window, cx)),
            )
            .child(
                IconButton::new("main-toolbar-run", IconName::PlayOutlined)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Success)
                    .tab_index(0isize)
                    .aria_label("Run")
                    .tooltip(action_tooltip("Run", rerun_action))
                    .on_click(move |_, window, cx| run(window, cx)),
            )
            .child(
                IconButton::new("main-toolbar-debug", IconName::Debug)
                    .icon_size(IconSize::Small)
                    .tab_index(0isize)
                    .aria_label("Debug")
                    .tooltip(action_tooltip("Debug", debug_action))
                    .on_click(move |_, window, cx| debug(window, cx)),
            )
            .when_some(stop, |this, stop| {
                this.child(
                    IconButton::new("main-toolbar-stop", IconName::Stop)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Error)
                        .tab_index(0isize)
                        .aria_label("Stop")
                        .tooltip(Tooltip::text("Stop"))
                        .on_click(move |_, window, cx| stop(window, cx)),
                )
            })
            .child(
                IconButton::new("main-toolbar-search", IconName::MagnifyingGlass)
                    .icon_size(IconSize::Small)
                    .tab_index(0isize)
                    .aria_label("Search Everywhere")
                    .tooltip(action_tooltip(
                        "Search Everywhere",
                        search_everywhere_action,
                    ))
                    .on_click(move |_, window, cx| search(window, cx)),
            )
            .child(
                IconButton::new("main-toolbar-settings", IconName::Settings)
                    .icon_size(IconSize::Small)
                    .tab_index(0isize)
                    .aria_label("Settings")
                    .tooltip(action_tooltip("Settings", settings_action))
                    .on_click(move |_, window, cx| open_settings(window, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use workspace::MultiWorkspace;

    #[gpui::test]
    fn test_run_target_name(_cx: &mut TestAppContext) {
        assert_eq!(run_target_name(None), "Select Task");
        assert_eq!(run_target_name(Some("cargo test")), "cargo test");
    }

    #[gpui::test]
    fn test_stop_button_shows_only_while_something_runs(_cx: &mut TestAppContext) {
        assert!(!shows_stop_button(false, false));
        assert!(shows_stop_button(true, false));
        assert!(shows_stop_button(false, true));
        assert!(shows_stop_button(true, true));
    }

    #[gpui::test]
    async fn test_setting_hides_the_toolbar(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let fs = fs::FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        workspace.update_in(cx, |workspace, window, cx| {
            let weak_workspace = cx.weak_entity();
            let project = workspace.project().clone();
            let main_toolbar = cx.new(|cx| MainToolbar::new(weak_workspace, project, cx));
            workspace.set_titlebar_item(main_toolbar.into(), window, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("main-toolbar").is_some());

        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.title_bar.get_or_insert_default().show_main_toolbar = Some(false);
            });
        });
        cx.run_until_parked();

        assert!(cx.debug_bounds("main-toolbar").is_none());
    }
}
