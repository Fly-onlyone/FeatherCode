//! Feather: a project's settings are the component `FeatherSettings` of `.idea/feather.xml`.

use anyhow::{Context as _, Result};
use editor::{ComponentEdit, show_feather_component};
use gpui::{App, AsyncApp, Entity, TaskExt as _, WindowHandle};
use project::{
    ProjectPath, WorktreeId,
    feather_file::{self, FeatherComponent, FeatherFile},
};
use settings::{ProjectFolder, SettingsStore, initial_project_settings_content};
use ui::SharedString;
use util::ResultExt as _;
use workspace::{MultiWorkspace, Workspace};

use crate::{
    ProjectSettingsUpdateEntry, SettingsUiFile, SettingsWindow, settings_dialog::ProjectWrite,
};

pub(crate) async fn process_entry(
    entry: ProjectSettingsUpdateEntry,
    cx: &mut AsyncApp,
) -> Result<()> {
    let settings_window = entry.settings_window.clone();
    let written = write_setting(entry, cx).await;
    if let Some(settings_window) = settings_window.upgrade() {
        let notice = written
            .as_ref()
            .err()
            .map(|error| SharedString::from(format!("The setting was not saved: {error:#}")));
        settings_window.update(cx, |settings_window, cx| {
            settings_window.dialog.set_notice(notice);
            cx.notify();
        });
    }
    written
}

async fn write_setting(entry: ProjectSettingsUpdateEntry, cx: &mut AsyncApp) -> Result<()> {
    let ProjectSettingsUpdateEntry {
        worktree_id,
        rel_path: _,
        settings_window,
        project,
        worktree,
        update,
    } = entry;
    let open_project = project.upgrade().context("the project was closed")?;
    let open_worktree = worktree.upgrade().context("the folder was closed")?;

    let mut file = FeatherFile::open(&open_project, &open_worktree, cx).await?;
    let current = file.json(FeatherComponent::Settings)?.unwrap_or_default();
    let updated = cx
        .update(|cx| {
            cx.global::<SettingsStore>()
                .new_text_for_update(current, |settings| update(settings, cx))
        })
        .with_context(|| {
            format!(
                "{} in {}",
                FeatherComponent::Settings.name(),
                feather_file::path().as_unix_str()
            )
        })?;
    file.set_json(FeatherComponent::Settings, &updated)?;
    if !file.is_changed() {
        return Ok(());
    }

    let buffer = file.buffer().clone();
    let saved = file.save(cx).await?;
    if let Some(settings_window) = settings_window.upgrade() {
        let project_path = ProjectPath {
            worktree_id,
            path: feather_file::path(),
        };
        settings_window.update(cx, |settings_window, cx| {
            // The history of a buffer ends with its last handle.
            settings_window
                .project_setting_file_buffers
                .insert(project_path.clone(), buffer);
            settings_window.dialog.writes.record_project(ProjectWrite {
                project_path,
                previous_text: saved.previous_text.as_deref(),
                new_text: &saved.text,
                created_directory: saved.created_directory,
                project,
                worktree,
            });
            cx.notify();
        });
    }
    Ok(())
}

pub(crate) fn open_in_workspace(
    window: WindowHandle<MultiWorkspace>,
    workspace: &Entity<Workspace>,
    worktree_id: WorktreeId,
    cx: &mut App,
) {
    window
        .update(cx, |_, window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    show_feather_component(
                        workspace,
                        worktree_id,
                        FeatherComponent::Settings,
                        ComponentEdit::keep_or_start_with(initial_project_settings_content()),
                        window,
                        cx,
                    )
                })
                .detach_and_log_err(cx);
            window.activate_window();
        })
        .log_err();
}

impl SettingsWindow {
    /// The name of the file that holds the settings on the page, for labels.
    pub(crate) fn settings_file_name(&self, cx: &App) -> &'static str {
        match (&self.current_file, ProjectFolder::get(cx)) {
            (SettingsUiFile::Project(_), ProjectFolder::Idea) => "feather.xml",
            _ => "settings.json",
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{num::NonZeroU32, path::Path, sync::Arc};

    use fs::{FakeFs, Fs};
    use gpui::{TestAppContext, VisualTestContext};
    use project::Project;
    use serde_json::{Value, json};
    use util::path;

    use super::*;
    use crate::{
        ProjectSettingsUpdateQueue, feather_pages::reset_project_component,
        settings_dialog::after_project_writes, test::register_settings,
    };

    const CONTENT: &str = "<project version=\"4\">\r\n  <!-- keep -->\r\n  \
        <component name=\"FeatherSettings\"><![CDATA[{ \"tab_size\": 2 }]]></component>\r\n  \
        <component name=\"Other\"  value='1'/>\r\n</project>\r\n";

    struct Setup {
        fs: Arc<FakeFs>,
        project: Entity<Project>,
        settings_window: Entity<SettingsWindow>,
        cx: VisualTestContext,
    }

    impl Setup {
        async fn new(files: Value, cx: &mut TestAppContext) -> Self {
            let fs = FakeFs::new(cx.executor());
            fs.insert_tree(path!("/project"), files).await;
            cx.update(|cx| {
                <dyn Fs>::set_global(fs.clone(), cx);
                register_settings(cx);
                cx.set_global(ProjectFolder::Idea);
                let queue = ProjectSettingsUpdateQueue::new(cx);
                cx.set_global(queue);
            });
            let project = Project::test(fs.clone(), [Path::new(path!("/project"))], cx).await;
            let (settings_window, cx) =
                cx.add_window_view(|window, cx| SettingsWindow::test(window, cx));
            cx.run_until_parked();
            Self {
                fs,
                project,
                settings_window,
                cx: cx.clone(),
            }
        }

        fn set_tab_size(&mut self, tab_size: u32) {
            let (worktree_id, worktree) = self.project.read_with(&self.cx, |project, cx| {
                let worktree = project.worktrees(cx).next().expect("one worktree");
                (worktree.read(cx).id(), worktree.downgrade())
            });
            let entry = ProjectSettingsUpdateEntry {
                worktree_id,
                rel_path: feather_file::path(),
                settings_window: self.settings_window.downgrade(),
                project: self.project.downgrade(),
                worktree,
                update: Box::new(move |content, _| {
                    content.project.all_languages.defaults.tab_size = NonZeroU32::new(tab_size);
                }),
            };
            self.cx
                .update(|_, cx| ProjectSettingsUpdateQueue::enqueue(cx, entry));
            self.cx.run_until_parked();
        }

        fn cancel(&mut self) {
            self.settings_window
                .update_in(&mut self.cx, |settings_window, window, cx| {
                    settings_window.cancel_dialog(window, cx);
                });
            self.cx.run_until_parked();
        }

        async fn content(&self) -> Option<String> {
            self.fs
                .load(path!("/project/.idea/feather.xml").as_ref())
                .await
                .ok()
        }

        async fn folder_exists(&self) -> bool {
            self.fs.is_dir(path!("/project/.idea").as_ref()).await
        }

        fn is_window_open(&mut self) -> bool {
            self.cx.read(|cx| !cx.windows().is_empty())
        }
    }

    #[gpui::test]
    async fn settings_change_only_their_component(cx: &mut TestAppContext) {
        let mut setup = Setup::new(json!({ ".idea": { "feather.xml": CONTENT } }), cx).await;
        for tab_size in [4, 8] {
            setup.set_tab_size(tab_size);
            assert_eq!(
                setup.content().await,
                Some(CONTENT.replace("\"tab_size\": 2", &format!("\"tab_size\": {tab_size}")))
            );
        }
        assert!(!setup.fs.is_dir(path!("/project/.zed").as_ref()).await);

        setup.cancel();
        assert_eq!(setup.content().await.as_deref(), Some(CONTENT));
        assert!(!setup.is_window_open());
    }

    #[gpui::test]
    async fn reset_takes_back_the_component_of_a_project(cx: &mut TestAppContext) {
        let mut setup = Setup::new(json!({ ".idea": { "feather.xml": CONTENT } }), cx).await;
        setup.set_tab_size(8);
        let writes = setup
            .settings_window
            .read_with(&setup.cx, |this, _| this.dialog.writes.clone());
        let worktree_id = setup.project.read_with(&setup.cx, |project, cx| {
            let worktree = project.worktrees(cx).next().expect("one worktree");
            worktree.read(cx).id()
        });
        let project_path = ProjectPath {
            worktree_id,
            path: feather_file::path(),
        };

        let reset = setup.cx.update(|_, cx| {
            after_project_writes(cx, move |mut cx| {
                Box::pin(async move {
                    reset_project_component(writes, project_path, vec!["tab_size"], &mut cx).await
                })
            })
        });
        setup.cx.run_until_parked();

        let kept = reset.await.expect("run").expect("reset");
        assert_eq!(kept, None);
        assert_eq!(setup.content().await.as_deref(), Some(CONTENT));
    }

    #[gpui::test]
    async fn cancel_removes_a_created_file_and_folder(cx: &mut TestAppContext) {
        let mut setup = Setup::new(json!({ "main.rs": "" }), cx).await;
        assert!(!setup.folder_exists().await);
        setup.set_tab_size(4);
        assert!(
            setup
                .content()
                .await
                .is_some_and(|content| content.contains("\"tab_size\": 4"))
        );

        setup.cancel();
        assert!(!setup.folder_exists().await);
        assert!(!setup.is_window_open());
    }

    #[gpui::test]
    async fn cancel_keeps_a_created_folder_that_is_in_use(cx: &mut TestAppContext) {
        let mut setup = Setup::new(json!({ "main.rs": "" }), cx).await;
        setup.set_tab_size(4);
        // Not run until parked afterwards: the worktree must not have seen the file.
        setup
            .fs
            .insert_file(path!("/project/.idea/misc.xml"), b"<project />".to_vec())
            .await;

        setup.cancel();
        assert_eq!(setup.content().await, None);
        for file in [
            path!("/project/.idea/misc.xml"),
            path!("/project/.idea/.gitignore"),
        ] {
            assert!(setup.fs.is_file(file.as_ref()).await, "{file}");
        }
    }

    #[gpui::test]
    async fn cancel_keeps_a_file_edited_elsewhere(cx: &mut TestAppContext) {
        let mut setup = Setup::new(json!({ ".idea": { "feather.xml": CONTENT } }), cx).await;
        setup.set_tab_size(4);
        let foreign = CONTENT.replace("keep", "foreign");
        setup
            .fs
            .insert_file(
                path!("/project/.idea/feather.xml"),
                foreign.as_bytes().to_vec(),
            )
            .await;

        setup.cancel();
        assert_eq!(setup.content().await, Some(foreign));
        assert!(setup.is_window_open());
    }

    async fn assert_left_alone(content: &str, reason: &str, cx: &mut TestAppContext) {
        let mut setup = Setup::new(json!({ ".idea": { "feather.xml": content } }), cx).await;
        setup.set_tab_size(4);
        assert_eq!(setup.content().await.as_deref(), Some(content));
        let notice = setup
            .settings_window
            .read_with(&setup.cx, |this, _| this.dialog.notice())
            .expect("a notice");
        assert!(notice.contains(reason), "{notice}");
    }

    #[gpui::test]
    async fn broken_xml_is_left_alone(cx: &mut TestAppContext) {
        assert_left_alone("<project>", "not well-formed", cx).await;
    }

    #[gpui::test]
    async fn broken_json_is_left_alone(cx: &mut TestAppContext) {
        let content = CONTENT.replace("{ \"tab_size\": 2 }", "[");
        assert_left_alone(&content, "FeatherSettings", cx).await;
    }
}
