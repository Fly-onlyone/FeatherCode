use std::{path::Path, sync::Arc};

use editor::Editor;
use gpui::{Context, Task, Window};
use language::Point;
use workspace::Workspace;

/// Opens a file with the caret in a line, counted from zero.
pub fn open_source(
    workspace: &mut Workspace,
    path: Arc<Path>,
    row: u32,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<anyhow::Result<()>> {
    let worktree = workspace.project().update(cx, |project, cx| {
        project.find_or_create_worktree(path, false, cx)
    });
    cx.spawn_in(window, async move |workspace, cx| {
        let (worktree, relative_path) = worktree.await?;
        let worktree_id = worktree.read_with(cx, |worktree, _| worktree.id());
        let item = workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_path((worktree_id, relative_path), None, true, window, cx)
            })?
            .await?;
        if let Some(editor) = item.downcast::<Editor>() {
            editor.update_in(cx, |editor, window, cx| {
                editor.go_to_singleton_buffer_point(Point { row, column: 0 }, window, cx);
            })?;
        }
        Ok(())
    })
}
