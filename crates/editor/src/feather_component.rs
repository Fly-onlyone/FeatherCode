//! Feather: shows one component of `.idea/feather.xml` in an editor, where upstream opens a file of
//! the `.zed` folder.

use crate::Editor;
use anyhow::{Context as _, Result, anyhow};
use gpui::{AsyncApp, Context, Entity, Task, Window};
use language::Buffer;
use project::{
    Project, ProjectPath, Worktree, WorktreeId,
    feather_file::{self, FeatherComponent, FeatherFile},
};
use std::borrow::Cow;
use text::Bias;
use workspace::Workspace;

/// The JSON text that a component gets, and where the cursor goes in it.
pub struct ComponentEdit {
    pub json: String,
    pub cursor: usize,
}

impl ComponentEdit {
    pub fn keep_or_start_with(
        initial_json: Cow<'static, str>,
    ) -> impl 'static + FnOnce(Option<String>) -> Result<Self> {
        move |json| {
            Ok(Self {
                json: json.unwrap_or_else(|| initial_json.into_owned()),
                cursor: 0,
            })
        }
    }
}

/// `edit` gets the component's JSON text without the white space around it, or `None` when there is
/// none. A file that cannot be changed is opened too, so that the user can repair it, and the
/// reason is returned.
pub fn open_feather_component(
    workspace: &mut Workspace,
    worktree_id: WorktreeId,
    component: FeatherComponent,
    save: bool,
    edit: impl 'static + FnOnce(Option<String>) -> Result<ComponentEdit>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Result<Entity<Editor>>> {
    let project = workspace.project().clone();
    let Some(worktree) = project.read(cx).worktree_for_id(worktree_id, cx) else {
        return Task::ready(Err(anyhow!("The folder was closed")));
    };
    cx.spawn_in(window, async move |workspace, cx| {
        let path = feather_file::path();
        let is_missing =
            worktree.read_with(cx, |worktree, _| worktree.entry_for_path(&path).is_none());
        let changed = match change_component(&project, &worktree, component, save, edit, cx).await {
            Err(error) if is_missing => return Err(error),
            changed => changed,
        };

        let item = workspace
            .update_in(cx, |workspace, window, cx| {
                let project_path = ProjectPath { worktree_id, path };
                workspace.open_path(project_path, None, true, window, cx)
            })?
            .await;
        let (_buffer, position) = changed?;
        let editor = item?
            .downcast::<Editor>()
            .context("unexpected item type: expected editor item")?;
        editor.update_in(cx, |editor, window, cx| {
            let Some(buffer) = editor.buffer().read(cx).as_singleton() else {
                return;
            };
            let buffer = buffer.read(cx);
            let point = buffer.offset_to_point(buffer.clip_offset(position, Bias::Left));
            editor.go_to_singleton_buffer_point(point, window, cx);
        })?;
        Ok(editor)
    })
}

/// Opens a component to be edited by the user, who is told when the file could not be changed.
pub fn show_feather_component(
    workspace: &mut Workspace,
    worktree_id: WorktreeId,
    component: FeatherComponent,
    edit: impl 'static + FnOnce(Option<String>) -> Result<ComponentEdit>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Result<Entity<Editor>>> {
    let opened = open_feather_component(workspace, worktree_id, component, false, edit, window, cx);
    cx.spawn(async move |workspace, cx| {
        let opened = opened.await;
        if let Err(error) = &opened {
            let message = format!("{error:#}");
            workspace.update(cx, |workspace, cx| workspace.show_error(message, cx))?;
        }
        opened
    })
}

/// The returned buffer has to stay open until an editor shows it.
async fn change_component(
    project: &Entity<Project>,
    worktree: &Entity<Worktree>,
    component: FeatherComponent,
    save: bool,
    edit: impl FnOnce(Option<String>) -> Result<ComponentEdit>,
    cx: &mut AsyncApp,
) -> Result<(Entity<Buffer>, usize)> {
    let mut file = FeatherFile::open(project, worktree, cx).await?;
    let ComponentEdit { json, cursor } = edit(file.json(component)?)?;
    file.set_json(component, &json)?;
    let position = file.position(component, cursor)?;
    let buffer = file.buffer().clone();
    if file.is_changed() {
        if save {
            file.save(cx).await?;
        } else {
            file.edit_without_saving(cx).await?;
        }
    }
    Ok((buffer, position))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor_tests::init_test;
    use fs::{FakeFs, Fs as _};
    use gpui::{TestAppContext, VisualTestContext};
    use serde_json::{Value, json};
    use settings::ProjectFolder;
    use std::{path::Path, sync::Arc};
    use util::path;
    use workspace::MultiWorkspace;

    const INITIAL: &str = "// Tasks\n[]\n";

    async fn open(
        files: Value,
        save: bool,
        cx: &mut TestAppContext,
    ) -> (
        Arc<FakeFs>,
        Entity<Workspace>,
        Result<Entity<Editor>>,
        VisualTestContext,
    ) {
        init_test(cx, |_| {});
        cx.update(|cx| cx.set_global(ProjectFolder::Idea));
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/dir"), files).await;
        let project = Project::test(fs.clone(), [Path::new(path!("/dir"))], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        cx.run_until_parked();
        let worktree_id = project.read_with(cx, |project, cx| {
            project.worktrees(cx).next().unwrap().read(cx).id()
        });
        let editor = workspace
            .update_in(cx, |workspace, window, cx| {
                open_feather_component(
                    workspace,
                    worktree_id,
                    FeatherComponent::Tasks,
                    save,
                    ComponentEdit::keep_or_start_with(INITIAL.into()),
                    window,
                    cx,
                )
            })
            .await;
        cx.run_until_parked();
        (fs, workspace, editor, cx.clone())
    }

    fn text_after_cursor(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> String {
        editor.update(cx, |editor, cx| {
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            let offset = editor
                .selections
                .newest::<crate::MultiBufferOffset>(&editor.display_snapshot(cx))
                .head();
            snapshot.text().get(offset.0..).unwrap().to_string()
        })
    }

    #[gpui::test]
    async fn test_a_missing_component_is_added_but_not_saved(cx: &mut TestAppContext) {
        let (fs, _workspace, editor, mut cx) = open(json!({ "a.rs": "" }), false, cx).await;
        let editor = editor.unwrap();
        assert!(text_after_cursor(&editor, &mut cx).starts_with("// Tasks\n[]]]></component>"));
        assert!(editor.read_with(&cx, |editor, cx| {
            let buffer = editor.buffer().read(cx).as_singleton().unwrap();
            buffer.read(cx).is_dirty()
        }));
        assert_eq!(
            fs.load(path!("/dir/.idea/feather.xml").as_ref())
                .await
                .unwrap(),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<project version=\"4\" />"
        );
        assert!(
            fs.load(path!("/dir/.idea/.gitignore").as_ref())
                .await
                .unwrap()
                .contains("/workspace.xml\n")
        );
        assert!(!fs.is_dir(path!("/dir/.zed").as_ref()).await);
    }

    #[gpui::test]
    async fn test_an_existing_component_is_shown_as_it_is(cx: &mut TestAppContext) {
        let content = "<project version=\"4\">\r\n  <component name=\"Other\" />\r\n  \
                       <component name=\"FeatherTasks\"><![CDATA[[1]]]></component>\r\n</project>";
        let (fs, _workspace, editor, mut cx) =
            open(json!({ ".idea": { "feather.xml": content } }), true, cx).await;
        let text = text_after_cursor(&editor.unwrap(), &mut cx);
        assert_eq!(text, "[1]]]></component>\n</project>");
        assert_eq!(
            fs.load(path!("/dir/.idea/feather.xml").as_ref())
                .await
                .unwrap(),
            content
        );
        assert!(!fs.is_file(path!("/dir/.idea/.gitignore").as_ref()).await);
    }

    #[gpui::test]
    async fn test_a_broken_file_is_opened_and_not_changed(cx: &mut TestAppContext) {
        let content = "<project version=\"4\">\n<component";
        let (fs, workspace, editor, cx) =
            open(json!({ ".idea": { "feather.xml": content } }), true, cx).await;
        let message = format!("{:#}", editor.err().unwrap());
        assert!(message.contains("not well-formed"), "{message}");
        assert_eq!(
            fs.load(path!("/dir/.idea/feather.xml").as_ref())
                .await
                .unwrap(),
            content
        );
        let shown = workspace.read_with(&cx, |workspace, cx| {
            workspace
                .active_item_as::<Editor>(cx)
                .map(|editor| editor.read(cx).text(cx))
        });
        assert_eq!(shown.as_deref(), Some(content));
    }
}
