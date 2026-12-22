//! Feather: `.idea/feather.xml` holds the tasks as a component, where upstream has a file.

use anyhow::Result;
use editor::{ComponentEdit, Editor, show_feather_component};
use gpui::{Context, Entity, Task, Window};
use project::feather_file::FeatherComponent;
use settings::ProjectFolder;
use workspace::Workspace;

/// Opens the tasks with `example` added, unless they mention the hook already. `None` when there is
/// no folder open, or when the tasks are in `.zed`.
pub fn open_worktree_setup_tasks(
    workspace: &mut Workspace,
    example: &'static str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<Task<Result<Entity<Editor>>>> {
    if ProjectFolder::get(cx) != ProjectFolder::Idea {
        return None;
    }
    let worktree_id = workspace
        .project()
        .read(cx)
        .visible_worktrees(cx)
        .find_map(|worktree| {
            let worktree = worktree.read(cx);
            worktree.root_entry()?.is_dir().then(|| worktree.id())
        })?;
    let edit = move |json: Option<String>| {
        let json =
            json.unwrap_or_else(|| settings::initial_worktree_setup_tasks_content().into_owned());
        if json.contains("create_worktree") || json.contains("create_git_worktree") {
            return Ok(ComponentEdit { json, cursor: 0 });
        }
        tasks_ui::insert_task_json(json, example)
    };
    Some(show_feather_component(
        workspace,
        worktree_id,
        FeatherComponent::Tasks,
        edit,
        window,
        cx,
    ))
}
