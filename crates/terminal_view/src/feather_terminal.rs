//! What the terminal has beside the upstream one: the list of shells beside "+", the buttons of
//! its bar, moving a tab, and the shell of a tab after a restart.

use crate::{
    TerminalView,
    feather_shells::{PredefinedShell, installed},
    terminal_panel::TerminalPanel,
};
use db::{
    query,
    sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
    sqlez_macros::sql,
};
use gpui::{
    Action, Anchor, App, Entity, FocusHandle, InteractiveElement, SharedString, WeakEntity, Window,
    actions,
};
use task::Shell;
use terminal::{Clear, ScrollToBottom, Terminal};
use ui::{ContextMenu, PopoverMenu, PopoverMenuHandle, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    Item as _, ItemId, Pane, SplitDirection, SplitMode, Workspace, WorkspaceDb, WorkspaceId,
    move_item,
};

actions!(
    terminal,
    [
        /// Opens the list of the shells on this computer.
        NewPredefinedSession,
        /// Moves the terminal tab into a new group at the right.
        SplitAndMoveRight,
        /// Moves the terminal tab into a new group below.
        SplitAndMoveDown,
        /// Moves the terminal tab into the editor area.
        MoveTerminalToEditor,
        /// Moves the terminal tab from the editor area back into the Terminal window.
        MoveTerminalToToolWindow,
    ]
);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TabPlace {
    #[default]
    Editor,
    /// `has_siblings` says whether its group has another tab, without which a tab can't be split
    /// away.
    ToolWindow { has_siblings: bool },
}

/// The entries of a tab's menu beside "Rename".
pub(crate) fn tab_actions(place: TabPlace) -> Vec<(SharedString, Box<dyn Action>)> {
    let mut entries: Vec<(SharedString, Box<dyn Action>)> = Vec::new();
    match place {
        TabPlace::Editor => entries.push((
            "Return to Tool Window".into(),
            Box::new(MoveTerminalToToolWindow),
        )),
        TabPlace::ToolWindow { has_siblings } => {
            if has_siblings {
                entries.push(("Split and Move Right".into(), Box::new(SplitAndMoveRight)));
                entries.push(("Split and Move Down".into(), Box::new(SplitAndMoveDown)));
            }
            entries.push(("Open as Editor Tab".into(), Box::new(MoveTerminalToEditor)));
        }
    }
    entries
}

/// Tells the terminals of a pane of the Terminal window where they are. The pane must not be in
/// the middle of an update.
pub(crate) fn mark_tool_window_tabs(pane: &Entity<Pane>, cx: &mut App) {
    let views: Vec<_> = pane
        .read(cx)
        .items()
        .filter_map(|item| item.downcast::<TerminalView>())
        .collect();
    let has_siblings = pane.read(cx).items_len() > 1;
    for view in views {
        view.update(cx, |view, _| {
            view.tab_place = TabPlace::ToolWindow { has_siblings };
        });
    }
}

fn handler<A: Action>(
    view: &WeakEntity<TerminalView>,
    run: impl Fn(Entity<TerminalView>, &mut Window, &mut App) + Clone + 'static,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    let view = view.clone();
    move |_: &A, window: &mut Window, cx: &mut App| {
        if let Some(view) = view.upgrade() {
            let run = run.clone();
            // The view and its pane can be in the middle of an update here.
            window.defer(cx, move |window, cx| run(view, window, cx));
        }
    }
}

/// The actions of a tab, for the terminal itself and for its tab when another one is in front.
pub(crate) fn register<E: InteractiveElement>(element: E, view: &WeakEntity<TerminalView>) -> E {
    element
        .on_action(handler::<MoveTerminalToEditor>(view, move_to_editor))
        .on_action(handler::<MoveTerminalToToolWindow>(
            view,
            move_to_tool_window,
        ))
        .on_action(handler::<SplitAndMoveRight>(view, |view, window, cx| {
            split_and_move(view, SplitDirection::Right, window, cx)
        }))
        .on_action(handler::<SplitAndMoveDown>(view, |view, window, cx| {
            split_and_move(view, SplitDirection::Down, window, cx)
        }))
        .on_action(handler::<NewPredefinedSession>(view, open_shell_list))
}

fn workspace_of(view: &Entity<TerminalView>, cx: &App) -> Option<Entity<Workspace>> {
    view.read(cx).workspace.upgrade()
}

fn move_to_editor(view: Entity<TerminalView>, window: &mut Window, cx: &mut App) {
    let Some(workspace) = workspace_of(&view, cx) else {
        return;
    };
    workspace.update(cx, |workspace, cx| {
        let Some(source) = workspace.pane_for(&view) else {
            return;
        };
        let destination = workspace.active_pane().clone();
        if source == destination {
            return;
        }
        view.update(cx, |view, cx| view.mark_needs_serialize(cx));
        let index = destination.read(cx).items_len();
        move_item(
            &source,
            &destination,
            view.entity_id(),
            index,
            true,
            window,
            cx,
        );
    });
}

fn move_to_tool_window(view: Entity<TerminalView>, window: &mut Window, cx: &mut App) {
    let Some(workspace) = workspace_of(&view, cx) else {
        return;
    };
    workspace.update(cx, |workspace, cx| {
        let Some(panel) = workspace.panel_of_project::<TerminalPanel>(cx) else {
            return;
        };
        if workspace.is_side_window() {
            let Some(source) = workspace.pane_for(&view) else {
                return;
            };
            let source_window = window.window_handle();
            workspace.show_in_main_window(window, cx, move |workspace, window, cx| {
                let main = workspace.weak_handle();
                let database_id = workspace.database_id();
                let moved = view.update(cx, |view, cx| {
                    view.view_for_window(main, database_id, window, cx)
                });
                let Some(moved) = moved else {
                    return;
                };
                let destination = panel.read(cx).active_pane.clone();
                destination.update(cx, |pane, cx| {
                    pane.add_item(Box::new(moved), true, true, None, window, cx)
                });
                workspace.focus_panel::<TerminalPanel>(window, cx);
                source_window
                    .update(cx, |_, window, cx| {
                        source.update(cx, |pane, cx| {
                            pane.remove_item(view.entity_id(), false, true, window, cx)
                        });
                    })
                    .log_err();
            });
            return;
        }
        let destination = panel.read(cx).active_pane.clone();
        let Some(source) = workspace
            .pane_for(&view)
            .filter(|pane| *pane != destination)
        else {
            return;
        };
        view.update(cx, |view, cx| view.mark_needs_serialize(cx));
        let index = destination.read(cx).items_len();
        move_item(
            &source,
            &destination,
            view.entity_id(),
            index,
            true,
            window,
            cx,
        );
        workspace.focus_panel::<TerminalPanel>(window, cx);
    });
}

fn split_and_move(
    view: Entity<TerminalView>,
    direction: SplitDirection,
    window: &mut Window,
    cx: &mut App,
) {
    let pane = workspace_of(&view, cx).and_then(|workspace| workspace.read(cx).pane_for(&view));
    let Some(pane) = pane else {
        return;
    };
    pane.update(cx, |pane, cx| {
        if pane.items_len() > 1
            && let Some(index) = pane.index_for_item(&view)
        {
            pane.activate_item(index, true, true, window, cx);
            pane.split(direction, SplitMode::MovePane, window, cx);
        }
    });
}

fn open_shell_list(view: Entity<TerminalView>, window: &mut Window, cx: &mut App) {
    if view.read(cx).tab_place == TabPlace::Editor {
        return;
    }
    let pane = workspace_of(&view, cx).and_then(|workspace| workspace.read(cx).pane_for(&view));
    if let Some(pane) = pane {
        let handle = pane.read(cx).new_item_context_menu_handle.clone();
        handle.toggle(window, cx);
    }
}

/// The arrow beside "+": a tab with another shell, which stays the choice of that tab only.
pub(crate) fn new_session_menu(
    panel: WeakEntity<TerminalPanel>,
    pane: Entity<Pane>,
    handle: PopoverMenuHandle<ContextMenu>,
    focus_handle: FocusHandle,
) -> impl IntoElement {
    PopoverMenu::new("terminal-predefined-session")
        .trigger_with_tooltip(
            IconButton::new("terminal-shells", IconName::ChevronDown)
                .icon_size(IconSize::XSmall)
                .aria_label("New Predefined Session"),
            Tooltip::text("New Predefined Session"),
        )
        .anchor(Anchor::TopRight)
        .with_handle(handle)
        .menu(move |window, cx| {
            // The shell goes to this pane, also while another one had the focus last.
            panel
                .update(cx, |panel, _| panel.active_pane = pane.clone())
                .log_err();
            // A shell of this computer is no shell of a remote project.
            let is_local = panel.upgrade().is_some_and(|panel| {
                let workspace = panel.read(cx).workspace.upgrade();
                workspace.is_some_and(|workspace| workspace.read(cx).project().read(cx).is_local())
            });
            let shells = if is_local { installed() } else { Vec::new() };
            let panel = panel.clone();
            let focus_handle = focus_handle.clone();
            Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                menu = menu.context(focus_handle);
                for shell in shells {
                    let panel = panel.clone();
                    menu = menu.entry(shell.name.clone(), None, move |window, cx| {
                        panel
                            .update(cx, |panel, cx| {
                                panel.add_predefined_session(shell.clone(), window, cx)
                            })
                            .log_err();
                    });
                }
                menu.separator()
                    .action("Run Task…", zed_actions::Spawn::modal().boxed_clone())
                    .action(
                        "Settings",
                        zed_actions::OpenSettingsAt {
                            path: "terminal.shell".to_string(),
                            target: None,
                        }
                        .boxed_clone(),
                    )
            }))
        })
}

/// Find, Scroll to End and Clear Buffer, for the terminal in front.
pub(crate) fn tab_bar_buttons(focus_handle: &FocusHandle) -> impl IntoElement + use<> {
    let button = |id: &'static str,
                  icon: IconName,
                  label: &'static str,
                  action: Box<dyn Action>| {
        let focus_handle = focus_handle.clone();
        let shown = action.boxed_clone();
        let tooltip_focus = focus_handle.clone();
        IconButton::new(id, icon)
            .icon_size(IconSize::Small)
            .aria_label(label)
            .tooltip(move |_, cx| Tooltip::for_action_in(label, shown.as_ref(), &tooltip_focus, cx))
            .on_click(move |_, window, cx| {
                focus_handle.dispatch_action(action.as_ref(), window, cx)
            })
    };
    h_flex()
        .gap_0p5()
        .child(button(
            "terminal-find",
            IconName::MagnifyingGlass,
            "Find",
            zed_actions::buffer_search::Deploy::find().boxed_clone(),
        ))
        .child(button(
            "terminal-scroll-to-end",
            IconName::ArrowDown,
            "Scroll to End",
            ScrollToBottom.boxed_clone(),
        ))
        .child(button(
            "terminal-clear",
            IconName::Eraser,
            "Clear Buffer",
            Clear.boxed_clone(),
        ))
}

/// The name of the listed shell that a terminal runs.
pub(crate) fn predefined_name(shell: &Shell, known: &[PredefinedShell]) -> Option<String> {
    let Shell::WithArguments {
        program,
        title_override: Some(name),
        ..
    } = shell
    else {
        return None;
    };
    known
        .iter()
        .any(|known| known.name == *name && known.program.to_string_lossy() == program.as_str())
        .then(|| name.clone())
}

/// Keeps which shell a tab runs, or that it runs the one of the settings.
pub(crate) fn remember_shell(
    terminal: &Entity<Terminal>,
    item_id: ItemId,
    workspace_id: WorkspaceId,
    cx: &mut App,
) {
    let terminal = terminal.read(cx);
    if terminal.task().is_some() {
        return;
    }
    let shell = terminal.shell();
    // Looking for the shells is only worth it for one with a name of its own.
    let name = match shell {
        Shell::WithArguments {
            title_override: Some(_),
            ..
        } => predefined_name(shell, &installed()),
        _ => None,
    };
    let database = FeatherTerminalDb::global(cx);
    cx.background_spawn(async move {
        match name {
            Some(name) => database.save_shell(item_id, workspace_id, name).await,
            None => database.forget_shell(item_id, workspace_id).await,
        }
    })
    .detach_and_log_err(cx);
}

/// The listed shell of a tab of the last time, when it is still installed.
pub(crate) fn remembered_shell(
    item_id: ItemId,
    workspace_id: WorkspaceId,
    cx: &App,
) -> Option<PredefinedShell> {
    let name = FeatherTerminalDb::global(cx)
        .shell_name(item_id, workspace_id)
        .log_err()
        .flatten()?;
    installed().into_iter().find(|shell| shell.name == name)
}

pub(crate) struct FeatherTerminalDb(ThreadSafeConnection);

impl Domain for FeatherTerminalDb {
    const NAME: &str = stringify!(FeatherTerminalDb);

    const MIGRATIONS: &[&str] = &[sql!(
        CREATE TABLE feather_terminal_shells (
            workspace_id INTEGER,
            item_id INTEGER,
            shell TEXT NOT NULL,
            PRIMARY KEY(workspace_id, item_id),
            FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
            ON DELETE CASCADE
        ) STRICT;
    )];
}

db::static_connection!(FeatherTerminalDb, [WorkspaceDb]);

impl FeatherTerminalDb {
    query! {
        pub async fn save_shell(item_id: ItemId, workspace_id: WorkspaceId, shell: String) -> Result<()> {
            INSERT OR REPLACE INTO feather_terminal_shells(item_id, workspace_id, shell)
            VALUES (?, ?, ?)
        }
    }

    query! {
        pub async fn forget_shell(item_id: ItemId, workspace_id: WorkspaceId) -> Result<()> {
            DELETE FROM feather_terminal_shells WHERE item_id = ? AND workspace_id = ?
        }
    }

    query! {
        pub fn shell_name(item_id: ItemId, workspace_id: WorkspaceId) -> Result<Option<String>> {
            SELECT shell FROM feather_terminal_shells WHERE item_id = ? AND workspace_id = ?
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn only_a_listed_shell_is_remembered() {
        let known = [PredefinedShell {
            name: "Command Prompt".to_string(),
            program: PathBuf::from("cmd.exe"),
            arguments: Vec::new(),
            variables: Vec::new(),
        }];
        let shell = known[0].shell();
        assert_eq!(
            predefined_name(&shell, &known).as_deref(),
            Some("Command Prompt")
        );
        for other in [
            Shell::System,
            Shell::Program("cmd.exe".to_string()),
            Shell::WithArguments {
                program: "other.exe".to_string(),
                args: Vec::new(),
                title_override: Some("Command Prompt".to_string()),
            },
        ] {
            assert_eq!(predefined_name(&other, &known), None, "{other:?}");
        }
    }

    #[test]
    fn a_tab_is_split_away_only_beside_another() {
        let labels = |place| {
            tab_actions(place)
                .into_iter()
                .map(|(label, _)| label.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(TabPlace::Editor), ["Return to Tool Window"]);
        assert_eq!(
            labels(TabPlace::ToolWindow {
                has_siblings: false
            }),
            ["Open as Editor Tab"]
        );
        assert_eq!(
            labels(TabPlace::ToolWindow { has_siblings: true }),
            [
                "Split and Move Right",
                "Split and Move Down",
                "Open as Editor Tab"
            ]
        );
    }
}
