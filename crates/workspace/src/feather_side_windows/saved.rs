//! Side windows come back with their project. Each has a row of its own in `workspaces`, without
//! paths and without a session, so nothing takes it for a project: it is no recent project, does not
//! replace the row of the main window, and the texts of both cannot overwrite each other. A table
//! says which row belongs to which main window.

use super::{
    SideWindows,
    closing::{context_of, write_text},
};
use crate::{
    ItemId, MultiWorkspace, PaneGroup, SerializableItemRegistry, SerializedWindowBounds, Workspace,
    WorkspaceDb, WorkspaceId, persistence::model::SerializedPaneGroup,
};
use anyhow::{Context as _, Result};
use collections::HashMap;
use db::{
    query,
    sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
    sqlez_macros::sql,
};
use gpui::{
    App, AsyncApp, Bounds, Context, Entity, Pixels, Task, TaskExt as _, Window, WindowBounds,
    WindowHandle, point, px, size,
};
use util::ResultExt as _;
use uuid::Uuid;

/// So much of a window has to be on a screen that the user can move it with the mouse.
const REACHABLE: Pixels = px(80.);

pub(super) struct SideWindowsDb(ThreadSafeConnection);

impl Domain for SideWindowsDb {
    const NAME: &str = stringify!(SideWindowsDb);
    // No foreign key for `main_id`: with one, the row in `workspaces` would stay behind unnoticed.
    const MIGRATIONS: &[&str] = &[sql!(
        CREATE TABLE feather_side_windows(
            side_id INTEGER PRIMARY KEY,
            main_id INTEGER NOT NULL,
            FOREIGN KEY(side_id) REFERENCES workspaces(workspace_id) ON DELETE CASCADE
        ) STRICT;
    )];
}

db::static_connection!(SideWindowsDb, [WorkspaceDb]);

impl SideWindowsDb {
    query! {
        fn side_windows_of(main: WorkspaceId) -> Result<Vec<WorkspaceId>> {
            SELECT side_id FROM feather_side_windows
            WHERE main_id = ?
            ORDER BY side_id
        }
    }

    query! {
        fn place_of(side: WorkspaceId) -> Result<Option<(Option<SerializedWindowBounds>, Option<Uuid>)>> {
            SELECT window_state, window_x, window_y, window_width, window_height, display
            FROM workspaces
            WHERE workspace_id = ?
        }
    }

    query! {
        async fn link(side: WorkspaceId, main: WorkspaceId) -> Result<()> {
            INSERT OR REPLACE INTO feather_side_windows(side_id, main_id) VALUES (?, ?)
        }
    }

    query! {
        pub(super) async fn delete(side: WorkspaceId) -> Result<()> {
            DELETE FROM workspaces WHERE workspace_id = ?
        }
    }

    query! {
        async fn delete_without_main_window() -> Result<()> {
            DELETE FROM workspaces
            WHERE workspace_id IN (
                SELECT side_id FROM feather_side_windows
                WHERE main_id NOT IN (SELECT workspace_id FROM workspaces)
            )
        }
    }

    async fn save_tabs(&self, side: WorkspaceId, tabs: SerializedPaneGroup) {
        self.write(move |connection| {
            connection
                .with_savepoint("save_side_window", || {
                    // The user can have closed the window in the meantime.
                    let exists = connection.select_row_bound::<_, i64>(sql!(
                        SELECT side_id FROM feather_side_windows WHERE side_id = ?
                    ))?(side)?
                    .is_some();
                    if !exists {
                        return Ok(());
                    }
                    connection.exec_bound(sql!(
                        DELETE FROM pane_groups WHERE workspace_id = ?1;
                        DELETE FROM panes WHERE workspace_id = ?1;
                    ))?(side)
                    .context("clearing the old tabs")?;
                    WorkspaceDb::save_pane_group(connection, side, &tabs, None)
                })
                .context("saving the tabs of a side window")
                .log_err();
        })
        .await;
    }
}

/// Gives a side window its place in the database. Without one for its main window, which could not
/// bring it back, it gets none.
pub(super) async fn add(side: &Entity<Workspace>, cx: &mut AsyncApp) -> Result<()> {
    let Some(main) = side.read_with(cx, |side, cx| side.main_workspace()?.read(cx).database_id())
    else {
        return Ok(());
    };
    let (workspaces, side_windows) =
        cx.update(|cx| (WorkspaceDb::global(cx), SideWindowsDb::global(cx)));
    let id = workspaces.next_id().await?;
    side_windows.link(id, main).await?;
    side.update(cx, |side, _| side.database_id = Some(id));
    Ok(())
}

/// The window closed for good, so the next start does not bring it back.
pub(super) fn remove(side: &Entity<Workspace>, cx: &mut App) {
    // Nothing writes to it from now on.
    let Some(id) = side.update(cx, |side, _| side.database_id.take()) else {
        return;
    };
    let side_windows = SideWindowsDb::global(cx);
    cx.background_executor()
        .spawn(async move { side_windows.delete(id).await })
        .detach_and_log_err(cx);
}

pub(crate) fn save_tabs(side: WorkspaceId, tabs: SerializedPaneGroup, cx: &App) -> Task<()> {
    let side_windows = SideWindowsDb::global(cx);
    cx.background_executor()
        .spawn(async move { side_windows.save_tabs(side, tabs).await })
}

/// Removes the side windows of projects that are not in the database any more.
pub fn collect_garbage(cx: &mut App) -> Task<Result<()>> {
    let side_windows = SideWindowsDb::global(cx);
    cx.background_executor()
        .spawn(async move { side_windows.delete_without_main_window().await })
}

/// Moves a window that no screen shows any more into the first one.
pub(super) fn into_view(place: WindowBounds, screens: &[Bounds<Pixels>]) -> WindowBounds {
    let bounds = place.get_bounds();
    let is_reachable = screens.iter().any(|screen| {
        let visible = screen.intersect(&bounds);
        // The title bar is at the top.
        visible.size.width >= REACHABLE
            && bounds.origin.y >= screen.origin.y
            && bounds.origin.y + px(20.) <= screen.origin.y + screen.size.height
    });
    let Some(screen) = screens.first().filter(|_| !is_reachable) else {
        return place;
    };
    let size = size(
        bounds.size.width.min(screen.size.width),
        bounds.size.height.min(screen.size.height),
    );
    let bounds = Bounds {
        origin: point(
            screen.origin.x + (screen.size.width - size.width) / 2.,
            screen.origin.y + (screen.size.height - size.height) / 2.,
        ),
        size,
    };
    match place {
        WindowBounds::Windowed(_) => WindowBounds::Windowed(bounds),
        WindowBounds::Maximized(_) => WindowBounds::Maximized(bounds),
        WindowBounds::Fullscreen(_) => WindowBounds::Fullscreen(bounds),
    }
}

impl Workspace {
    /// Opens the side windows that were open with this project, one after the other, behind the
    /// main window.
    pub(crate) fn restore_side_windows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(main_id) = self.database_id else {
            return;
        };
        let this = cx.entity();
        let Some(main_window) = window.window_handle().downcast::<MultiWorkspace>() else {
            return;
        };
        // The window of a tool window can be there already: the docks come back before the tabs.
        let are_restored = SideWindows::windows(cx).iter().any(|side_window| {
            side_window.main.entity_id() == this.entity_id() && side_window.tool_window.is_none()
        });
        if self.is_side_window() || are_restored {
            return;
        }
        let side_windows = SideWindowsDb::global(cx)
            .side_windows_of(main_id)
            .log_err()
            .unwrap_or_default();
        if side_windows.is_empty() {
            return;
        }
        cx.spawn(async move |_, cx| {
            for id in side_windows {
                restore(id, &this, main_window, cx)
                    .await
                    .context("restoring a side window")
                    .log_err();
            }
        })
        .detach();
    }
}

async fn restore(
    id: WorkspaceId,
    main: &Entity<Workspace>,
    main_window: WindowHandle<MultiWorkspace>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let (tabs, options) = cx.update(|cx| {
        let tabs = WorkspaceDb::global(cx).get_center_pane_group(id)?;
        let (place, display) = SideWindowsDb::global(cx).place_of(id)?.unwrap_or_default();
        let build_window_options = main.read(cx).app_state.build_window_options;
        let mut options = build_window_options(display, cx);
        if let Some(place) = place {
            let mut screens = cx.displays();
            let first = cx.primary_display().map(|display| display.id());
            screens.sort_by_key(|screen| Some(screen.id()) != first);
            let screens = screens
                .iter()
                .map(|screen| screen.bounds())
                .collect::<Vec<_>>();
            options.window_bounds = Some(into_view(place.0, &screens));
        }
        anyhow::Ok((tabs, options))
    })?;
    // The user goes on in the main window.
    let side_window = super::open_side_window(main, main_window, None, options, false, cx).await?;
    let side = side_window.read_with(cx, |side_window, _| side_window.workspace().clone())?;
    let restored = restore_tabs(id, tabs, side_window, &side, cx).await;
    let has_tabs = side.read_with(cx, |side, cx| side.items(cx).next().is_some());
    if !has_tabs {
        cx.update(|cx| {
            SideWindows::forget(side_window.window_id(), cx);
            side_window.update(cx, |_, window, _| window.remove_window())
        })
        .log_err();
        // An error can be over at the next start, so its texts stay in the database.
        if restored.is_ok() {
            let side_windows = cx.update(|cx| SideWindowsDb::global(cx));
            side_windows.delete(id).await?;
        }
    }
    restored
}

/// The window writes to the database only when all of its tabs are read, because the tabs get new
/// ids, and one could be that of a tab that is not read yet.
async fn restore_tabs(
    id: WorkspaceId,
    tabs: SerializedPaneGroup,
    side_window: WindowHandle<MultiWorkspace>,
    side: &Entity<Workspace>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let project = side.read_with(cx, |side, _| side.project.clone());
    let mut window_cx = context_of(side_window.into(), cx)?;
    let Some((center, active_pane, items)) = tabs
        .deserialize(&project, id, side.downgrade(), &mut window_cx)
        .await
    else {
        return Ok(());
    };
    window_cx.update(|window, cx| {
        side.update(cx, |side, cx| {
            side.remove_panes(side.center.root.clone(), window, cx);
            side.center = PaneGroup::with_root(center);
            let active_pane = active_pane.unwrap_or_else(|| side.center.first_pane());
            side.set_active_pane(&active_pane, window, cx);
            side.database_id = Some(id);
            side.update_window_edited(window, cx);
        });
    })?;

    let mut ids_by_kind = HashMap::<&'static str, Vec<ItemId>>::default();
    for item in items.into_iter().flatten() {
        let kind = window_cx
            .update(|_, cx| Some(item.to_serializable_item_handle(cx)?.serialized_item_kind()))?;
        if let Some(kind) = kind {
            ids_by_kind
                .entry(kind)
                .or_default()
                .push(item.item_id().as_u64());
            // Before the old rows go.
            write_text(side, item.as_ref(), &mut window_cx).await;
        }
    }
    window_cx
        .update(|window, cx| side.update(cx, |side, cx| side.flush_serialization(window, cx)))?
        .await;
    for (kind, ids) in ids_by_kind {
        window_cx
            .update(|window, cx| SerializableItemRegistry::cleanup(kind, id, ids, window, cx))?
            .await
            .log_err();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_on_a_screen_that_is_gone_moves_into_view() {
        let bounds = |x: f32, y: f32, width: f32, height: f32| Bounds {
            origin: point(px(x), px(y)),
            size: size(px(width), px(height)),
        };
        let screens = [bounds(0., 0., 1920., 1080.), bounds(1920., 0., 1280., 720.)];
        for place in [
            bounds(100., 100., 800., 600.),
            bounds(2000., 50., 800., 600.),
            // Partly outside is where the user put it.
            bounds(1000., 900., 800., 600.),
        ] {
            let place = WindowBounds::Windowed(place);
            assert_eq!(into_view(place, &screens), place);
        }
        for (place, moved) in [
            (
                bounds(4000., 100., 800., 600.),
                bounds(560., 240., 800., 600.),
            ),
            (
                bounds(100., -500., 800., 600.),
                bounds(560., 240., 800., 600.),
            ),
            (
                bounds(-3000., 0., 3000., 2000.),
                bounds(0., 0., 1920., 1080.),
            ),
        ] {
            assert_eq!(
                into_view(WindowBounds::Maximized(place), &screens),
                WindowBounds::Maximized(moved)
            );
        }
        let place = WindowBounds::Windowed(bounds(4000., 100., 800., 600.));
        assert_eq!(into_view(place, &[]), place);
    }
}
