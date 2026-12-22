//! Offers once to take the content of a project's `.zed` folder over into `.idea/feather.xml`. The
//! folder itself is never changed.

use anyhow::Result;
use collections::{HashMap, HashSet};
use db::kvp::KeyValueStore;
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, Subscription, Task, WeakEntity};
use project::{
    Event, Project, Worktree, WorktreeId,
    feather_file::{FeatherComponent, FeatherFile, importable_zed_files},
    trusted_worktrees::{TrustedWorktrees, TrustedWorktreesEvent},
};
use settings::ProjectFolder;
use util::ResultExt as _;
use workspace::{
    Workspace,
    notifications::{NotificationId, simple_message_notification::MessageNotification},
};

const ZED_FOLDER: &str = ".zed";
const ANSWER_KEY: &str = "feather-zed-folder-import";

pub(crate) struct ZedImport {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    checks: HashMap<WorktreeId, Task<()>>,
    offered: HashSet<WorktreeId>,
    _trust_subscription: Option<Subscription>,
}

pub(crate) fn init(workspace: &Workspace, cx: &mut Context<Workspace>) {
    let project = workspace.project().clone();
    let import = cx.new(|cx| ZedImport::new(workspace.weak_handle(), project.clone(), cx));
    // The workspace drops this handler, and with it the import, when it closes.
    cx.subscribe(&project, move |_, _, event: &Event, cx| {
        import.update(cx, |import, cx| import.handle_project_event(event, cx));
    })
    .detach();
}

impl ZedImport {
    fn new(
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        cx: &mut Context<Self>,
    ) -> Self {
        let trust_subscription = TrustedWorktrees::try_get_global(cx).map(|trusted_worktrees| {
            cx.subscribe(&trusted_worktrees, |this: &mut Self, _, event, cx| {
                if let TrustedWorktreesEvent::Trusted(..) = event {
                    this.check_all(cx);
                }
            })
        });
        let mut this = Self {
            workspace,
            project,
            checks: HashMap::default(),
            offered: HashSet::default(),
            _trust_subscription: trust_subscription,
        };
        this.check_all(cx);
        this
    }

    fn handle_project_event(&mut self, event: &Event, cx: &mut Context<Self>) {
        match event {
            Event::WorktreeAdded(worktree_id) => self.check(*worktree_id, cx),
            Event::WorktreeUpdatedEntries(worktree_id, changes)
                if changes
                    .iter()
                    .any(|(path, _, _)| path.components().next() == Some(ZED_FOLDER)) =>
            {
                self.check(*worktree_id, cx)
            }
            Event::WorktreeRemoved(worktree_id) => {
                self.checks.remove(worktree_id);
                self.offered.remove(worktree_id);
            }
            _ => {}
        }
    }

    fn check_all(&mut self, cx: &mut Context<Self>) {
        let worktree_ids = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx).id())
            .collect::<Vec<_>>();
        for worktree_id in worktree_ids {
            self.check(worktree_id, cx);
        }
    }

    fn check(&mut self, worktree_id: WorktreeId, cx: &mut Context<Self>) {
        if ProjectFolder::get(cx) != ProjectFolder::Idea
            || self.offered.contains(&worktree_id)
            || self.project.read(cx).is_via_collab()
        {
            return;
        }
        let Some(worktree) = self.project.read(cx).worktree_for_id(worktree_id, cx) else {
            return;
        };
        if !worktree.read(cx).is_visible() || worktree.read(cx).is_single_file() {
            return;
        }
        let scan_complete = worktree
            .read(cx)
            .as_local()
            .map(|worktree| worktree.scan_complete());
        let project = self.project.clone();
        let check = cx.spawn(async move |this, cx| {
            if let Some(scan_complete) = scan_complete {
                scan_complete.await;
            }
            match importable_zed_files(&project, &worktree, cx).await {
                Ok(files) if files.is_empty() => {}
                Ok(files) => {
                    this.update(cx, |this, cx| this.offer(&worktree, &files, cx))
                        .log_err();
                }
                Err(error) => log::error!("Failed to read the .zed folder: {error:#}"),
            }
        });
        self.checks.insert(worktree_id, check);
    }

    fn offer(
        &mut self,
        worktree: &Entity<Worktree>,
        files: &[(FeatherComponent, String)],
        cx: &mut Context<Self>,
    ) {
        let worktree_id = worktree.read(cx).id();
        let answer = KeyValueStore::global(cx).read_kvp(&self.answer_key(worktree, cx));
        if !matches!(answer.log_err(), Some(None)) {
            return;
        }
        let worktree_store = self.project.read(cx).worktree_store();
        if let Some(trusted_worktrees) = TrustedWorktrees::try_get_global(cx)
            && !trusted_worktrees.update(cx, |trusted_worktrees, cx| {
                trusted_worktrees.can_trust(&worktree_store, worktree_id, cx)
            })
        {
            return;
        }
        if !self.offered.insert(worktree_id) {
            return;
        }

        let message = format!(
            "This project has a .zed folder with {}. Import them into .idea/feather.xml? \
             The .zed folder stays as it is.",
            describe(files)
        );
        let import = cx.weak_entity();
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.show_notification(notification_id(worktree_id), cx, |cx| {
                    cx.new(|cx| {
                        let decline = import.clone();
                        MessageNotification::new(message, cx)
                            .show_close_button(false)
                            .primary_message("Import")
                            .primary_on_click(move |_, cx| {
                                import
                                    .update(cx, |import, cx| import.accept(worktree_id, cx))
                                    .log_err();
                            })
                            .secondary_message("Don't Import")
                            .secondary_on_click(move |_, cx| {
                                decline
                                    .update(cx, |import, cx| import.decline(worktree_id, cx))
                                    .log_err();
                            })
                    })
                });
            })
            .log_err();
    }

    fn accept(&mut self, worktree_id: WorktreeId, cx: &mut Context<Self>) {
        let project = self.project.clone();
        let Some(worktree) = project.read(cx).worktree_for_id(worktree_id, cx) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let imported = import_files(&project, &worktree, cx).await;
            this.update(cx, |this, cx| match imported {
                Ok(()) => this.remember_answer(&worktree, "imported", cx),
                Err(error) => {
                    this.offered.remove(&worktree_id);
                    this.workspace
                        .update(cx, |workspace, cx| {
                            workspace.show_error(format!("The import did not work: {error:#}"), cx);
                        })
                        .log_err();
                }
            })
            .log_err();
        })
        .detach();
    }

    fn decline(&mut self, worktree_id: WorktreeId, cx: &mut Context<Self>) {
        if let Some(worktree) = self.project.read(cx).worktree_for_id(worktree_id, cx) {
            self.remember_answer(&worktree, "declined", cx);
        }
    }

    fn remember_answer(&self, worktree: &Entity<Worktree>, answer: &'static str, cx: &App) {
        let key = self.answer_key(worktree, cx);
        let store = KeyValueStore::global(cx);
        db::write_and_log(cx, move || async move {
            store.write_kvp(key, answer.to_string()).await
        });
    }

    fn answer_key(&self, worktree: &Entity<Worktree>, cx: &App) -> String {
        let host = self
            .project
            .read(cx)
            .remote_connection_options(cx)
            .map(|options| options.display_name())
            .unwrap_or_default();
        let path = worktree.read(cx).abs_path();
        format!("{ANSWER_KEY}:{host}:{}", path.display())
    }
}

struct ImportOffer;

fn notification_id(worktree_id: WorktreeId) -> NotificationId {
    NotificationId::composite::<ImportOffer>(worktree_id.to_usize())
}

fn describe(files: &[(FeatherComponent, String)]) -> String {
    let names = files
        .iter()
        .map(|(component, _)| match component {
            FeatherComponent::Settings => "settings",
            FeatherComponent::Tasks => "tasks",
            FeatherComponent::Debug => "debug configurations",
        })
        .collect::<Vec<_>>();
    match names.as_slice() {
        [others @ .., last] if !others.is_empty() => format!("{} and {last}", others.join(", ")),
        names => names.concat(),
    }
}

async fn import_files(
    project: &Entity<Project>,
    worktree: &Entity<Worktree>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let files = importable_zed_files(project, worktree, cx).await?;
    let mut feather_file = FeatherFile::open(project, worktree, cx).await?;
    for (component, text) in &files {
        feather_file.set_json(*component, text)?;
    }
    if feather_file.is_changed() {
        feather_file.save(cx).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::{FakeFs, Fs as _};
    use gpui::{TestAppContext, VisualTestContext};
    use project::trusted_worktrees::{self, PathTrust};
    use serde_json::{Value, json};
    use settings::SettingsStore;
    use std::{path::Path, sync::Arc};
    use util::path;
    use workspace::MultiWorkspace;

    const SETTINGS: &str = "// Mine\r\n{\r\n  \"tab_size\": 3\r\n}\r\n";
    const TASKS: &str = r#"[{ "label": "a]]>b", "command": "echo" }]"#;

    async fn init_test(files: Value, cx: &mut TestAppContext) -> Arc<FakeFs> {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            cx.set_global(db::AppDatabase::test_new());
            cx.set_global(ProjectFolder::Idea);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            cx.observe_new(|workspace: &mut Workspace, _, cx| init(workspace, cx))
                .detach();
        });
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/dir"), files).await;
        fs
    }

    fn open_workspace(
        project: &Entity<Project>,
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, VisualTestContext) {
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        cx.run_until_parked();
        (workspace, cx.clone())
    }

    async fn open(
        fs: &Arc<FakeFs>,
        cx: &mut TestAppContext,
    ) -> (Entity<Project>, Entity<Workspace>, VisualTestContext) {
        let project = Project::test(fs.clone(), [Path::new(path!("/dir"))], cx).await;
        let (workspace, cx) = open_workspace(&project, cx);
        (project, workspace, cx)
    }

    fn worktree_id(project: &Entity<Project>, cx: &mut TestAppContext) -> WorktreeId {
        project.read_with(cx, |project, cx| {
            project.worktrees(cx).next().unwrap().read(cx).id()
        })
    }

    fn is_offered(
        project: &Entity<Project>,
        workspace: &Entity<Workspace>,
        cx: &mut TestAppContext,
    ) -> bool {
        let id = notification_id(worktree_id(project, cx));
        workspace.read_with(cx, |workspace, _| {
            workspace.notification_ids().contains(&id)
        })
    }

    /// The buttons call these methods and nothing else.
    fn answer(
        project: &Entity<Project>,
        workspace: &Entity<Workspace>,
        accept: bool,
        cx: &mut TestAppContext,
    ) {
        let worktree_id = worktree_id(project, cx);
        let import =
            cx.update(|cx| cx.new(|cx| ZedImport::new(workspace.downgrade(), project.clone(), cx)));
        import.update(cx, |import, cx| {
            if accept {
                import.accept(worktree_id, cx);
            } else {
                import.decline(worktree_id, cx);
            }
        });
        cx.run_until_parked();
    }

    async fn feather_xml(fs: &FakeFs) -> Option<String> {
        fs.load(path!("/dir/.idea/feather.xml").as_ref()).await.ok()
    }

    #[gpui::test]
    async fn test_an_accepted_import_leaves_the_folder_alone(cx: &mut TestAppContext) {
        let fs = init_test(
            json!({ ".zed": { "settings.json": SETTINGS, "tasks.json": TASKS } }),
            cx,
        )
        .await;
        let (project, workspace, mut cx) = open(&fs, cx).await;
        assert!(is_offered(&project, &workspace, &mut cx));
        assert!(!fs.is_dir(path!("/dir/.idea").as_ref()).await);

        answer(&project, &workspace, true, &mut cx);

        assert_eq!(
            feather_xml(&fs).await.as_deref(),
            Some(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<project version=\"4\">\n  \
                 <component name=\"FeatherSettings\"><![CDATA[// Mine\n{\n  \"tab_size\": 3\n}]]>\
                 </component>\n  \
                 <component name=\"FeatherTasks\"><![CDATA[[{ \"label\": \"a]]]]><![CDATA[>b\", \
                 \"command\": \"echo\" }]]]></component>\n</project>"
            )
        );
        for (path, content) in [
            (path!("/dir/.zed/settings.json"), SETTINGS),
            (path!("/dir/.zed/tasks.json"), TASKS),
        ] {
            assert_eq!(fs.load(path.as_ref()).await.unwrap(), content);
        }
        assert!(fs.is_file(path!("/dir/.idea/.gitignore").as_ref()).await);

        let (project, workspace, mut cx) = open(&fs, &mut cx).await;
        assert!(!is_offered(&project, &workspace, &mut cx));
    }

    #[gpui::test]
    async fn test_a_declined_import_is_not_offered_again(cx: &mut TestAppContext) {
        let fs = init_test(json!({ ".zed": { "settings.json": SETTINGS } }), cx).await;
        let (project, workspace, mut cx) = open(&fs, cx).await;
        assert!(is_offered(&project, &workspace, &mut cx));

        answer(&project, &workspace, false, &mut cx);

        assert!(!fs.is_dir(path!("/dir/.idea").as_ref()).await);
        let (project, workspace, mut cx) = open(&fs, &mut cx).await;
        assert!(!is_offered(&project, &workspace, &mut cx));
    }

    #[gpui::test]
    async fn test_only_missing_components_are_offered(cx: &mut TestAppContext) {
        let existing = "<project version=\"4\">\n  <component name=\"FeatherSettings\">{}\
                        </component>\n</project>";
        let fs = init_test(
            json!({
                ".zed": { "settings.json": SETTINGS },
                ".idea": { "feather.xml": existing }
            }),
            cx,
        )
        .await;
        let (project, workspace, mut cx) = open(&fs, cx).await;
        assert!(!is_offered(&project, &workspace, &mut cx));

        fs.insert_file(path!("/dir/.zed/tasks.json"), TASKS.as_bytes().to_vec())
            .await;
        cx.run_until_parked();
        assert!(is_offered(&project, &workspace, &mut cx));
        answer(&project, &workspace, true, &mut cx);
        let written = feather_xml(&fs).await.unwrap();
        assert!(written.contains("<component name=\"FeatherSettings\">{}</component>"));
        assert!(written.contains("FeatherTasks"));
        assert!(!written.contains("tab_size"));
    }

    #[gpui::test]
    async fn test_nothing_is_offered_or_created_without_the_folder(cx: &mut TestAppContext) {
        let fs = init_test(json!({ "main.rs": "" }), cx).await;
        let (project, workspace, mut cx) = open(&fs, cx).await;
        assert!(!is_offered(&project, &workspace, &mut cx));
        assert!(!fs.is_dir(path!("/dir/.idea").as_ref()).await);
        assert!(!fs.is_dir(path!("/dir/.zed").as_ref()).await);
    }

    #[gpui::test]
    async fn test_nothing_is_offered_with_the_switch_off(cx: &mut TestAppContext) {
        let fs = init_test(json!({ ".zed": { "settings.json": SETTINGS } }), cx).await;
        cx.update(|cx| cx.set_global(ProjectFolder::Zed));
        let (project, workspace, mut cx) = open(&fs, cx).await;
        assert!(!is_offered(&project, &workspace, &mut cx));
    }

    #[gpui::test]
    async fn test_the_offer_waits_for_trust(cx: &mut TestAppContext) {
        let fs = init_test(json!({ ".zed": { "settings.json": SETTINGS } }), cx).await;
        cx.update(|cx| trusted_worktrees::init(HashMap::default(), cx));
        let project =
            Project::test_with_worktree_trust(fs.clone(), [Path::new(path!("/dir"))], cx).await;
        let (workspace, mut cx) = open_workspace(&project, cx);
        assert!(!is_offered(&project, &workspace, &mut cx));

        let worktree_id = worktree_id(&project, &mut cx);
        let worktree_store = project.read_with(&cx, |project, _| project.worktree_store());
        cx.update(|_, cx| {
            TrustedWorktrees::try_get_global(cx)
                .unwrap()
                .update(cx, |trusted_worktrees, cx| {
                    let trusted = HashSet::from_iter([PathTrust::Worktree(worktree_id)]);
                    trusted_worktrees.trust(&worktree_store, trusted, cx);
                });
        });
        cx.run_until_parked();
        assert!(is_offered(&project, &workspace, &mut cx));
    }

    #[test]
    fn the_message_lists_what_is_there() {
        let file = |component| (component, String::new());
        let files = [
            file(FeatherComponent::Settings),
            file(FeatherComponent::Tasks),
            file(FeatherComponent::Debug),
        ];
        assert_eq!(describe(&files), "settings, tasks and debug configurations");
        assert_eq!(describe(&files[..2]), "settings and tasks");
        assert_eq!(describe(&files[2..]), "debug configurations");
    }
}
