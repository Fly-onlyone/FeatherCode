use std::rc::Rc;

use feather_run::{ConfigurationList, RunStore};
use feather_run_window::RunPanel;
use gpui::{Action, Anchor, AnyView, Entity, Focusable as _, Global, Subscription, WeakEntity};
use project::Project;
use settings::{Settings as _, SettingsStore};
use terminal::{TaskStatus, Terminal};
use terminal_view::{TerminalView, terminal_panel::TerminalPanel};
use title_bar::{TitleBarRoom, platform_title_bar::TitleBarSettings};
use ui::{ContextMenu, Metrics, PopoverMenu, Tooltip, prelude::*, right_click_menu};
use util::{ResultExt as _, truncate_and_trailoff};
use workspace::Workspace;
use zed_actions::feather_sessions::NewSession;

use crate::customize_toolbar::{
    CustomizeToolbarDialog, MainToolbarSettings, NEW_SESSION, RUN_WIDGET, SEARCH_EVERYWHERE,
    SEPARATOR, SETTINGS, ToolbarPart, remove_item,
};

const MAX_RUN_TARGET_NAME_LENGTH: usize = 40;

/// One part of the main toolbar in the title bar: by default the run widget, Search Everywhere
/// and Settings at the right.
pub struct MainToolbar {
    part: ToolbarPart,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    run_store: Entity<RunStore>,
    _subscriptions: Vec<Subscription>,
}

/// Draws the button that starts an agent session. Set by the crate of the sessions, so that this
/// one knows nothing about agents.
pub struct NewSessionSlot(pub fn(WeakEntity<Workspace>, &mut Window, &mut App) -> AnyElement);

impl Global for NewSessionSlot {}

type ToolbarCallback = Rc<dyn Fn(&mut Window, &mut App)>;

type ActionBuilder = fn(&App) -> Option<Box<dyn Action>>;

/// What the run widget shows and does.
struct RunTarget {
    name: SharedString,
    run: ToolbarCallback,
    debug: ToolbarCallback,
    can_debug: bool,
    /// Run ends the running program first.
    is_running: bool,
    /// Present only while there is something to stop.
    stop: Option<ToolbarCallback>,
}

fn run_target_name(name: Option<&str>, fallback: &'static str) -> SharedString {
    match name {
        Some(name) => truncate_and_trailoff(name, MAX_RUN_TARGET_NAME_LENGTH).into(),
        None => fallback.into(),
    }
}

/// Whether the title bar has room for an item of the toolbar. The run widget is always there.
fn has_room(item: &str, room: TitleBarRoom) -> bool {
    match item {
        RUN_WIDGET => true,
        NEW_SESSION => room.shows_new_session,
        SEARCH_EVERYWHERE => room.shows_search,
        _ => room.shows_settings,
    }
}

/// What the items without room do, for the menu with three dots.
fn items_without_room(window: &Window, cx: &App) -> Vec<(SharedString, Box<dyn Action>)> {
    let room = TitleBarRoom::of(window);
    let settings = MainToolbarSettings::get_global(cx);
    ToolbarPart::ALL
        .into_iter()
        .flat_map(|part| settings.items(part))
        .filter(|item| !has_room(item, room))
        .filter_map(|item| {
            let (title, action): (SharedString, _) = match item.as_str() {
                NEW_SESSION => {
                    // The toolbar has no such button while the AI features are off.
                    if project::DisableAiSettings::get_global(cx).disable_ai {
                        return None;
                    }
                    cx.try_global::<NewSessionSlot>()?;
                    ("New Session".into(), Some(NewSession.boxed_clone()))
                }
                SEARCH_EVERYWHERE => ("Search Everywhere".into(), search_everywhere_action(cx)),
                SETTINGS => ("Settings…".into(), settings_action(cx)),
                SEPARATOR => return None,
                name => (
                    command_palette::action_title_and_group(name).0.into(),
                    cx.build_action(name, None).ok(),
                ),
            };
            Some((title, action?))
        })
        .collect()
}

fn shows_stop_button(has_running_task: bool, has_debug_session: bool) -> bool {
    has_running_task || has_debug_session
}

fn spawn_action(_: &App) -> Option<Box<dyn Action>> {
    Some(Box::new(zed_actions::Spawn::modal()))
}

fn list_action(_: &App) -> Option<Box<dyn Action>> {
    Some(Box::new(feather_run::ToggleConfigurationList))
}

fn stop_action(_: &App) -> Option<Box<dyn Action>> {
    Some(Box::new(crate::stop::Stop))
}

fn run_action(_: &App) -> Option<Box<dyn Action>> {
    Some(Box::new(feather_run::RunSelected))
}

fn debug_action(_: &App) -> Option<Box<dyn Action>> {
    Some(Box::new(feather_run::DebugSelected))
}

fn settings_action(_: &App) -> Option<Box<dyn Action>> {
    Some(Box::new(zed_actions::OpenSettings))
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

/// The tasks of a main window: a side window has no tool windows.
pub(crate) fn running_task_terminals(workspace: &Workspace, cx: &App) -> Vec<Entity<Terminal>> {
    let mut terminal_views = workspace
        .items_of_type::<TerminalView>(cx)
        .collect::<Vec<_>>();
    if let Some(terminal_panel) = workspace.panel::<TerminalPanel>(cx) {
        for pane in terminal_panel.read(cx).panes() {
            terminal_views.extend(pane.read(cx).items_of_type::<TerminalView>());
        }
    }
    if let Some(run_panel) = workspace.panel::<RunPanel>(cx) {
        terminal_views.extend(run_panel.read(cx).terminals(cx));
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

impl MainToolbar {
    pub fn new(
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        cx: &mut Context<Self>,
    ) -> Self {
        let dap_store = project.read(cx).dap_store();
        let this = cx.weak_entity();
        let run_store = RunStore::of_project(&project, cx);
        let subscriptions = vec![
            cx.observe(&run_store, |_, _, cx| cx.notify()),
            cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
            cx.subscribe(&dap_store, |_, _, _, cx| cx.notify()),
            // A task can start in a terminal that nothing has drawn yet, such as one in a
            // closed dock, so nothing else would redraw the Stop button.
            cx.observe_new(move |_: &mut TerminalView, _, cx| {
                this.update(cx, |_, cx| cx.notify()).log_err();
            }),
        ];
        Self {
            part: ToolbarPart::Right,
            workspace,
            project,
            run_store,
            _subscriptions: subscriptions,
        }
    }

    /// The same toolbar for another part of the title bar.
    pub fn in_part(mut self, part: ToolbarPart) -> Self {
        self.part = part;
        self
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
        let stop = shows_stop_button(has_running_task, has_debug_session)
            .then(|| self.dispatching(stop_action));
        let run_store = self.run_store.read(cx);
        let rerun = self.rerun_selected(cx);
        let (name, can_debug) = if run_store.is_supported(cx) {
            let selected = run_store.selected();
            let fallback = if run_store.uses_current_file() {
                "Current File"
            } else {
                "Add Configuration…"
            };
            (
                run_target_name(
                    selected.map(|entry| run_store.label(entry)).as_deref(),
                    fallback,
                ),
                selected.is_none() || feather_run::can_debug_selected(run_store),
            )
        } else {
            (
                run_target_name(self.last_task_label(cx).as_deref(), "Select Task"),
                true,
            )
        };
        RunTarget {
            name,
            is_running: rerun.is_some(),
            run: rerun.unwrap_or_else(|| self.dispatching(run_action)),
            debug: self.dispatching(debug_action),
            can_debug,
            stop,
        }
    }

    /// Ends the chosen configuration and starts it anew. `None` while it does not run.
    fn rerun_selected(&self, cx: &App) -> Option<ToolbarCallback> {
        let run_panel = self.workspace.upgrade()?.read(cx).panel::<RunPanel>(cx)?;
        let run_store = self.run_store.read(cx);
        let selected = run_store.selected()?;
        if !run_panel
            .read(cx)
            .is_running(&run_store.label(selected), cx)
        {
            return None;
        }
        let id = selected.id.clone();
        Some(Rc::new(move |window: &mut Window, cx: &mut App| {
            run_panel.update(cx, |run_panel, cx| {
                run_panel.stop_and_run(id.clone(), window, cx)
            });
        }))
    }

    /// The button with three dots: what else can be done with the chosen configuration.
    fn render_more(&self, cx: &App) -> Option<impl IntoElement> {
        if !self.run_store.read(cx).is_supported(cx) {
            return None;
        }
        let run_store = self.run_store.clone();
        let workspace = self.workspace.clone();
        Some(
            PopoverMenu::new("main-toolbar-more")
                .trigger_with_tooltip(
                    IconButton::new("main-toolbar-more-button", IconName::Ellipsis)
                        .for_main_toolbar(cx)
                        .tab_index(0isize)
                        .aria_label("More Actions"),
                    Tooltip::text("More Actions"),
                )
                .anchor(Anchor::TopRight)
                .menu(move |window, cx| Some(more_menu(&run_store, &workspace, window, cx))),
        )
    }

    /// The button with the name of what runs. It opens the list of run configurations, or that of
    /// the tasks for a project on another machine, where Feather reads no run configurations.
    fn render_run_target(&self, name: SharedString, cx: &App) -> AnyElement {
        let button = Button::new("main-toolbar-run-target", name)
            .for_main_toolbar(cx)
            .end_icon(
                Icon::new(IconName::ChevronDown)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .tab_index(0isize);
        if !self.run_store.read(cx).is_supported(cx) {
            let select = self.dispatching(spawn_action);
            return button
                .tooltip(action_tooltip("Select Task", spawn_action))
                .on_click(move |_, window, cx| select(window, cx))
                .into_any_element();
        }
        let run_store = self.run_store.clone();
        let workspace = self.workspace.clone();
        PopoverMenu::new("main-toolbar-run-configurations")
            .trigger_with_tooltip(
                button,
                action_tooltip("Select Run Configuration", list_action),
            )
            .anchor(Anchor::TopRight)
            .menu(move |window, cx| {
                Some(ConfigurationList::build(
                    run_store.clone(),
                    workspace.clone(),
                    window,
                    cx,
                ))
            })
            .into_any_element()
    }
}

fn more_menu(
    run_store: &Entity<RunStore>,
    workspace: &WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    let selected = {
        let run_store = run_store.read(cx);
        run_store.selected().map(|entry| {
            (
                entry.id.clone(),
                run_store.label(entry),
                entry.is_temporary(),
            )
        })
    };
    let focus_handle = workspace
        .upgrade()
        .map(|workspace| workspace.read(cx).focus_handle(cx));
    let run_store = run_store.clone();
    let workspace = workspace.clone();
    let without_room = items_without_room(window, cx);
    ContextMenu::build(window, cx, move |mut menu, _, _| {
        if let Some(focus_handle) = focus_handle {
            menu = menu.context(focus_handle);
        }
        if let Some((id, label, is_temporary)) = selected {
            let name = run_target_name(Some(&label), "");
            menu = menu.action(
                format!("Edit '{name}'…"),
                Box::new(feather_run::EditConfigurations),
            );
            if is_temporary {
                menu = menu.entry(
                    format!("Save '{name}' Configuration"),
                    None,
                    move |window, cx| {
                        feather_run::save_temporary(&run_store, &id, workspace.clone(), window, cx);
                    },
                );
            }
            menu = menu.separator();
        }
        menu = menu
            .action(
                "Modify Run Configuration…",
                Box::new(feather_run::ModifyContext),
            )
            .action("Run Task…", Box::new(zed_actions::Spawn::modal()));
        if !without_room.is_empty() {
            menu = menu.separator();
        }
        for (title, action) in without_room {
            menu = menu.action(title, action);
        }
        menu
    })
}

impl MainToolbar {
    /// The buttons of the run widget. The name of what runs has at most `name_length` characters.
    fn render_run_widget(&self, name_length: usize, cx: &App) -> AnyElement {
        let RunTarget {
            name,
            run,
            debug,
            can_debug,
            is_running,
            stop,
        } = self.run_target(cx);
        let name: SharedString = truncate_and_trailoff(&name, name_length).into();
        let run_label = if is_running { "Rerun" } else { "Run" };

        h_flex()
            .gap(Metrics::get(cx).toolbar_gap.rems())
            .child(self.render_run_target(name, cx))
            .child(
                IconButton::new(
                    "main-toolbar-run",
                    if is_running {
                        IconName::Rerun
                    } else {
                        IconName::PlayOutlined
                    },
                )
                .for_main_toolbar(cx)
                .icon_color(Color::Success)
                .tab_index(0isize)
                .aria_label(run_label)
                .tooltip(action_tooltip(run_label, run_action))
                .on_click(move |_, window, cx| run(window, cx)),
            )
            .child(
                IconButton::new("main-toolbar-debug", IconName::Debug)
                    .for_main_toolbar(cx)
                    .tab_index(0isize)
                    .aria_label("Debug")
                    .disabled(!can_debug)
                    .tooltip(action_tooltip("Debug", debug_action))
                    .on_click(move |_, window, cx| debug(window, cx)),
            )
            .when_some(stop, |this, stop| {
                this.child(
                    IconButton::new("main-toolbar-stop", IconName::Stop)
                        .for_main_toolbar(cx)
                        .icon_color(Color::Error)
                        .tab_index(0isize)
                        .aria_label("Stop")
                        .tooltip(action_tooltip("Stop", stop_action))
                        .on_click(move |_, window, cx| stop(window, cx)),
                )
            })
            .children(self.render_more(cx))
            .into_any_element()
    }

    /// One item of the settings. `None` for what cannot be shown now, such as an action that
    /// this version does not have.
    fn render_item(
        &self,
        position: usize,
        item: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // Without a project there is nothing to run and nowhere for a session to work.
        if matches!(item, RUN_WIDGET | NEW_SESSION)
            && self
                .workspace
                .upgrade()
                .is_some_and(|workspace| workspace.read(cx).shows_welcome_screen(cx))
        {
            return None;
        }
        Some(match item {
            RUN_WIDGET => self.render_run_widget(TitleBarRoom::of(window).name_length, cx),
            NEW_SESSION => {
                let draw = cx.try_global::<NewSessionSlot>().map(|slot| slot.0)?;
                draw(self.workspace.clone(), window, cx)
            }
            SEARCH_EVERYWHERE => {
                let search = self.dispatching(search_everywhere_action);
                IconButton::new("main-toolbar-search", IconName::MagnifyingGlass)
                    .for_main_toolbar(cx)
                    .tab_index(0isize)
                    .aria_label("Search Everywhere")
                    .tooltip(action_tooltip(
                        "Search Everywhere",
                        search_everywhere_action,
                    ))
                    .on_click(move |_, window, cx| search(window, cx))
                    .into_any_element()
            }
            SETTINGS => {
                let open_settings = self.dispatching(settings_action);
                IconButton::new("main-toolbar-settings", IconName::Settings)
                    .for_main_toolbar(cx)
                    .tab_index(0isize)
                    .aria_label("Settings")
                    .tooltip(action_tooltip("Settings", settings_action))
                    .on_click(move |_, window, cx| open_settings(window, cx))
                    .into_any_element()
            }
            SEPARATOR => div()
                .w_px()
                .h_4()
                .bg(cx.theme().colors().border)
                .into_any_element(),
            name => {
                // Not logged: a name of a setting that no action has would fill the log with
                // every frame.
                let action = cx.build_action(name, None).ok()?;
                let title: SharedString = command_palette::action_title_and_group(name).0.into();
                let shown = action.boxed_clone();
                let workspace = self.workspace.clone();
                IconButton::new(("main-toolbar-action", position), IconName::BoltOutlined)
                    .for_main_toolbar(cx)
                    .tab_index(0isize)
                    .aria_label(title.clone())
                    .tooltip(move |_, cx| Tooltip::for_action(title.clone(), &*shown, cx))
                    .on_click(move |_, window, cx| {
                        // With nothing focused, a dispatched action starts above the
                        // workspace's handlers.
                        if window.focused(cx).is_none()
                            && let Some(workspace) = workspace.upgrade()
                        {
                            let focus_handle = workspace.read(cx).focus_handle(cx);
                            window.focus(&focus_handle, cx);
                        }
                        window.dispatch_action(action.boxed_clone(), cx);
                    })
                    .into_any_element()
            }
        })
    }

    /// The item with the menu that a right click on it opens.
    fn with_menu(&self, position: usize, item: AnyElement) -> AnyElement {
        let workspace = self.workspace.clone();
        let part = self.part;
        right_click_menu(("main-toolbar-item-menu", position))
            .trigger(move |_, _, _| item)
            .menu(move |window, cx| {
                let workspace = workspace.clone();
                ContextMenu::build(window, cx, move |menu, _, _| {
                    let remove = workspace.clone();
                    let add = workspace.clone();
                    let customize = workspace.clone();
                    menu.entry("Remove from Toolbar", None, move |_, cx| {
                        let Some(workspace) = remove.upgrade() else {
                            return;
                        };
                        let fs = workspace.read(cx).app_state().fs.clone();
                        remove_item(fs, part, position, cx);
                    })
                    .separator()
                    .entry("Add Action to Main Toolbar…", None, move |window, cx| {
                        add.update(cx, |workspace, cx| {
                            CustomizeToolbarDialog::open(workspace, true, window, cx);
                        })
                        .log_err();
                    })
                    .entry("Customize Toolbar…", None, move |window, cx| {
                        customize
                            .update(cx, |workspace, cx| {
                                CustomizeToolbarDialog::open(workspace, false, window, cx);
                            })
                            .log_err();
                    })
                })
            })
            .into_any_element()
    }
}

impl Render for MainToolbar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !TitleBarSettings::get_global(cx).show_main_toolbar {
            return div();
        }
        let items = MainToolbarSettings::get_global(cx)
            .items(self.part)
            .to_vec();
        // An empty part takes no room, so that the rest of the title bar is as without it.
        if items.is_empty() && self.part != ToolbarPart::Right {
            return div();
        }
        let room = TitleBarRoom::of(window);
        let mut rendered = Vec::new();
        for (position, item) in items.iter().enumerate() {
            // The position is that in the settings, also after an item that has no room.
            if has_room(item, room)
                && let Some(element) = self.render_item(position, item, window, cx)
            {
                rendered.push(self.with_menu(position, element));
            }
        }

        let selector = match self.part {
            ToolbarPart::Left => "main-toolbar-left",
            ToolbarPart::Center => "main-toolbar-center",
            ToolbarPart::Right => "main-toolbar",
        };
        h_flex()
            .debug_selector(move || selector.into())
            .gap(Metrics::get(cx).toolbar_gap.rems())
            .when(self.part == ToolbarPart::Center, |this| {
                this.flex_1().justify_center()
            })
            .children(rendered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, point};
    use util::path;
    use workspace::MultiWorkspace;

    #[gpui::test]
    fn test_run_target_name(_cx: &mut TestAppContext) {
        assert_eq!(run_target_name(None, "Select Task"), "Select Task");
        assert_eq!(run_target_name(Some("serve"), "Select Task"), "serve");
    }

    #[gpui::test]
    fn test_stop_button_shows_only_while_something_runs(_cx: &mut TestAppContext) {
        assert!(!shows_stop_button(false, false));
        assert!(shows_stop_button(true, false));
        assert!(shows_stop_button(false, true));
        assert!(shows_stop_button(true, true));
    }

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
    }

    #[gpui::test]
    async fn test_the_widget_shows_the_selected_configuration(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = fs::FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/project"),
            serde_json::json!({ ".run": {
                "b.run.xml": configuration("build", "CargoCommandRunConfiguration"),
                "s.run.xml": configuration("script", "ShConfigurationType"),
            } }),
        )
        .await;
        let project = Project::test(fs, [path!("/project").as_ref()], cx).await;
        let run_store = cx.update(|cx| RunStore::of_project(&project, cx));
        let main_toolbar =
            cx.new(|cx| MainToolbar::new(WeakEntity::new_invalid(), project.clone(), cx));
        let target = |cx: &mut TestAppContext| {
            main_toolbar.read_with(cx, |main_toolbar, cx| {
                let target = main_toolbar.run_target(cx);
                (target.name, target.can_debug, target.stop.is_some())
            })
        };
        assert_eq!(target(cx), ("Add Configuration…".into(), true, false));

        cx.run_until_parked();
        run_store.update(cx, |run_store, cx| run_store.select_current_file(cx));
        assert_eq!(target(cx), ("Current File".into(), true, false));
        run_store.update(cx, |run_store, cx| {
            let build = run_store
                .entries()
                .find(|entry| entry.configuration.name == "build")
                .map(|entry| entry.id.clone())
                .expect("the build is listed");
            run_store.select(&build, cx);
        });
        assert_eq!(target(cx), ("build".into(), true, false));

        run_store.update(cx, |run_store, cx| {
            let script = run_store
                .entries()
                .find(|entry| entry.configuration.name == "script")
                .map(|entry| entry.id.clone())
                .expect("the script is listed");
            run_store.select(&script, cx);
        });
        assert_eq!(target(cx), ("script".into(), false, false));
    }

    fn configuration(name: &str, type_id: &str) -> String {
        format!(
            "<component name=\"ProjectRunConfigurationManager\">\
             <configuration name=\"{name}\" type=\"{type_id}\" /></component>"
        )
    }

    #[gpui::test]
    async fn test_a_click_on_the_title_bar_keeps_the_focus(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = fs::FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        workspace.update_in(cx, |workspace, window, cx| {
            let title_bar = cx.new(|cx| title_bar::PlatformTitleBar::new("title-bar", cx));
            workspace.set_titlebar_item(title_bar.into(), window, cx);
        });
        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
        pane.update_in(cx, |pane, window, cx| {
            window.focus(&pane.focus_handle(cx), cx);
        });
        cx.run_until_parked();

        cx.simulate_click(point(px(400.), px(8.)), Modifiers::none());
        cx.run_until_parked();
        pane.update_in(cx, |pane, window, cx| {
            assert!(pane.focus_handle(cx).contains_focused(window, cx));
        });
    }

    #[gpui::test]
    async fn test_the_toolbar_has_the_button_for_a_session(cx: &mut TestAppContext) {
        init_test(cx);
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
        assert!(cx.debug_bounds("new-session").is_none());

        cx.update(|window, cx| {
            cx.set_global(NewSessionSlot(|_, _, _| {
                div()
                    .debug_selector(|| "new-session".into())
                    .size_4()
                    .into_any_element()
            }));
            window.refresh();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("new-session").is_some());
    }

    #[gpui::test]
    async fn test_setting_hides_the_toolbar(cx: &mut TestAppContext) {
        init_test(cx);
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

    #[gpui::test]
    async fn test_the_toolbar_fits_a_small_window_zoomed_to_200_percent(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = fs::FakeFs::new(cx.executor());
        fs.insert_tree(path!("/project"), serde_json::json!({}))
            .await;
        let project = Project::test(fs, [path!("/project").as_ref()], cx).await;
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
        cx.simulate_resize(gpui::size(px(1920.), px(1080.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("ICON-MagnifyingGlass").is_some());
        assert!(cx.debug_bounds("ICON-Settings").is_some());

        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| settings.theme.ide_zoom = Some(200));
        });
        cx.simulate_resize(gpui::size(px(1024.), px(768.)));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let toolbar = cx.debug_bounds("main-toolbar").expect("the toolbar");
        assert!(toolbar.size.width < px(1024.), "{toolbar:?}");
        assert!(cx.debug_bounds("ICON-MagnifyingGlass").is_none());
        assert!(cx.debug_bounds("ICON-Settings").is_none());

        let more = cx.debug_bounds("ICON-Ellipsis").expect("the More button");
        cx.simulate_click(more.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("MENU_ITEM-Settings…").is_some());
        assert!(cx.debug_bounds("MENU_ITEM-Search Everywhere").is_some());
    }

    #[gpui::test]
    async fn test_the_parts_follow_the_setting(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = fs::FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        workspace.update_in(cx, |workspace, window, cx| {
            let weak_workspace = cx.weak_entity();
            let project = workspace.project().clone();
            let center = cx.new(|cx| {
                MainToolbar::new(weak_workspace, project, cx).in_part(ToolbarPart::Center)
            });
            workspace.set_titlebar_item(center.into(), window, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("main-toolbar-center").is_none());

        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings
                    .title_bar
                    .get_or_insert_default()
                    .main_toolbar
                    .get_or_insert_default()
                    .center = Some(vec![SETTINGS.to_string(), "no::SuchAction".to_string()]);
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("main-toolbar-center").is_some());
    }
}
