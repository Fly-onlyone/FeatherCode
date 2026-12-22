//! Feather: `.idea/feather.xml` holds the debug configurations as one component.

use anyhow::Result;
use editor::open_feather_component;
use gpui::{App, Task, WeakEntity, Window};
use project::{WorktreeId, feather_file::FeatherComponent};
use task::DebugScenario;
use workspace::Workspace;

pub(crate) fn save_scenario(
    workspace: &WeakEntity<Workspace>,
    scenario: &DebugScenario,
    worktree_id: WorktreeId,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<()>> {
    let scenario = match indented_json(scenario) {
        Ok(scenario) => scenario,
        Err(error) => return Task::ready(Err(error)),
    };
    let opened = workspace.update(cx, |workspace, cx| {
        open_feather_component(
            workspace,
            worktree_id,
            FeatherComponent::Debug,
            true,
            move |json| {
                let json = json
                    .unwrap_or_else(|| settings::initial_local_debug_tasks_content().into_owned());
                tasks_ui::insert_task_json(json, &scenario)
            },
            window,
            cx,
        )
    });
    match opened {
        Ok(opened) => cx.spawn(async move |_| {
            opened.await?;
            Ok(())
        }),
        Err(error) => Task::ready(Err(error)),
    }
}

fn indented_json(scenario: &DebugScenario) -> Result<String> {
    let scenario = serde_json::to_value(scenario)?;
    let lines = serde_json_lenient::to_string_pretty(&scenario)?
        .lines()
        .map(|line| format!("  {line}"))
        .collect::<Vec<_>>();
    Ok(lines.join("\n"))
}
