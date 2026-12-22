use crate::init_test;
use fs::{FakeFs, Fs as _};
use gpui::{Entity, TestAppContext};
use language::Buffer;
use pretty_assertions::assert_eq;
use project::{
    Project, ProjectPath, Worktree,
    feather_file::{self, FeatherComponent, FeatherFile, SavedFile},
};
use serde_json::{Value, json};
use settings::{ProjectFolder, SettingsStore};
use std::{path::Path, sync::Arc};
use util::path;

const FOREIGN: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- keep -->\n\
    <project  version='4'>\n    <component name=\"Aaa\"  value = 'x&#10;y' />\n    \
    <component name=\"FeatherSettings\"><![CDATA[{}]]></component>\n    \
    <component name=\"Other\">\n        <option name=\"a\" value=\"&lt;b&gt;\"/>\n    \
    </component>\n</project>\n";

struct Setup {
    fs: Arc<FakeFs>,
    project: Entity<Project>,
    worktree: Entity<Worktree>,
}

impl Setup {
    async fn new(files: Value, cx: &mut TestAppContext) -> Self {
        if !cx.update(|cx| cx.has_global::<SettingsStore>()) {
            init_test(cx);
            cx.update(|cx| cx.set_global(ProjectFolder::Idea));
        }
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/dir"), files).await;
        let project = Project::test(fs.clone(), [Path::new(path!("/dir"))], cx).await;
        cx.run_until_parked();
        let worktree = project.read_with(cx, |project, cx| project.worktrees(cx).next().unwrap());
        Self {
            fs,
            project,
            worktree,
        }
    }

    async fn write(
        &self,
        component: FeatherComponent,
        json: &'static str,
        cx: &mut TestAppContext,
    ) -> anyhow::Result<SavedFile> {
        let project = self.project.clone();
        let worktree = self.worktree.clone();
        cx.spawn(async move |mut cx| {
            let mut file = FeatherFile::open(&project, &worktree, &mut cx).await?;
            file.set_json(component, json)?;
            file.save(&mut cx).await
        })
        .await
    }

    async fn content(&self) -> String {
        self.fs
            .load(path!("/dir/.idea/feather.xml").as_ref())
            .await
            .unwrap()
    }

    async fn open_buffer(&self, cx: &mut TestAppContext) -> Entity<Buffer> {
        let worktree_id = self.worktree.read_with(cx, |worktree, _| worktree.id());
        let project_path = ProjectPath {
            worktree_id,
            path: feather_file::path(),
        };
        self.project
            .update(cx, |project, cx| project.open_buffer(project_path, cx))
            .await
            .unwrap()
    }
}

#[gpui::test]
async fn test_two_writes_into_a_new_folder(cx: &mut TestAppContext) {
    let setup = Setup::new(json!({ "a.rs": "" }), cx).await;
    let first = setup
        .write(FeatherComponent::Settings, "{\n  \"tab_size\": 2\n}", cx)
        .await
        .unwrap();
    assert_eq!(first.previous_text, None);
    assert!(first.created_directory);
    assert_eq!(
        setup.content().await,
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<project version=\"4\">\n  \
         <component name=\"FeatherSettings\"><![CDATA[{\n  \"tab_size\": 2\n}]]></component>\n\
         </project>"
    );
    assert_eq!(
        setup
            .fs
            .load(path!("/dir/.idea/.gitignore").as_ref())
            .await
            .unwrap(),
        "# Default ignored files\n/shelf/\n/workspace.xml\n\
         # Editor-based HTTP Client requests\n/httpRequests/\n\
         # Ignored default folder with query files\n/queries/\n\
         # Datasource local storage ignored files\n/dataSources/\n/dataSources.local.xml\n"
    );

    let second = setup
        .write(FeatherComponent::Debug, "[]", cx)
        .await
        .unwrap();
    assert_eq!(second.previous_text.as_ref(), Some(&first.text));
    assert!(!second.created_directory);
    assert_eq!(
        setup.content().await,
        first.text.replace(
            "  <component",
            "  <component name=\"FeatherDebug\"><![CDATA[[]]]></component>\n  <component"
        )
    );
}

#[gpui::test]
async fn test_an_existing_folder_gets_no_gitignore(cx: &mut TestAppContext) {
    let setup = Setup::new(json!({ ".idea": { "misc.xml": "<project />" } }), cx).await;
    let saved = setup
        .write(FeatherComponent::Settings, "{}", cx)
        .await
        .unwrap();
    assert!(!saved.created_directory);
    assert!(
        !setup
            .fs
            .is_file(path!("/dir/.idea/.gitignore").as_ref())
            .await
    );
}

#[gpui::test]
async fn test_foreign_bytes_and_line_endings_stay(cx: &mut TestAppContext) {
    for line_ending in ["\n", "\r\n"] {
        for start in ["", "\u{feff}"] {
            let content = format!("{start}{}", FOREIGN.replace('\n', line_ending));
            let setup =
                Setup::new(json!({ ".idea": { "feather.xml": content.clone() } }), cx).await;
            for (component, json) in [
                (FeatherComponent::Settings, "{\n  \"tab_size\": 2\n}"),
                (FeatherComponent::Settings, "{ \"tab_size\": 3 }"),
            ] {
                setup.write(component, json, cx).await.unwrap();
            }
            assert_eq!(
                setup.content().await,
                content.replace("[{}]", "[{ \"tab_size\": 3 }]")
            );
        }
    }
}

#[gpui::test]
async fn test_unsaved_edits_are_kept_and_the_write_can_be_undone(cx: &mut TestAppContext) {
    let setup = Setup::new(json!({ ".idea": { "feather.xml": FOREIGN } }), cx).await;
    let buffer = setup.open_buffer(cx).await;
    buffer.update(cx, |buffer, cx| {
        let position = buffer.text().find("keep").unwrap();
        buffer.edit([(position..position, "still ")], None, cx);
        buffer.finalize_last_transaction();
    });
    let edited = FOREIGN.replace("keep", "still keep");

    let saved = setup
        .write(FeatherComponent::Settings, "{ \"tab_size\": 3 }", cx)
        .await
        .unwrap();
    assert_eq!(saved.previous_text.as_ref(), Some(&edited));
    assert_eq!(
        setup.content().await,
        edited.replace("[{}]", "[{ \"tab_size\": 3 }]")
    );

    buffer.update(cx, |buffer, cx| buffer.undo(cx));
    assert_eq!(buffer.read_with(cx, |buffer, _| buffer.text()), edited);
}

#[gpui::test]
async fn test_a_write_reads_the_disk_again(cx: &mut TestAppContext) {
    let setup = Setup::new(json!({ ".idea": { "feather.xml": FOREIGN } }), cx).await;
    let _buffer = setup.open_buffer(cx).await;
    let changed = FOREIGN.replace("keep", "changed");
    // Not run until parked afterwards: the buffer must not have seen the change.
    setup
        .fs
        .insert_file(path!("/dir/.idea/feather.xml"), changed.as_bytes().to_vec())
        .await;

    let saved = setup
        .write(FeatherComponent::Settings, "{ \"tab_size\": 3 }", cx)
        .await
        .unwrap();
    assert_eq!(saved.previous_text.as_ref(), Some(&changed));
    assert_eq!(
        setup.content().await,
        changed.replace("[{}]", "[{ \"tab_size\": 3 }]")
    );
}

#[gpui::test]
async fn test_a_conflict_keeps_both_versions(cx: &mut TestAppContext) {
    let setup = Setup::new(json!({ ".idea": { "feather.xml": FOREIGN } }), cx).await;
    let buffer = setup.open_buffer(cx).await;
    buffer.update(cx, |buffer, cx| {
        let position = buffer.text().find("keep").unwrap();
        buffer.edit([(position..position, "still ")], None, cx);
    });
    let edited = FOREIGN.replace("keep", "still keep");
    let changed = FOREIGN.replace("keep", "changed");
    setup
        .fs
        .insert_file(path!("/dir/.idea/feather.xml"), changed.as_bytes().to_vec())
        .await;

    // Once before the buffer has seen the change on disk, and once after.
    for _ in 0..2 {
        let error = setup
            .write(FeatherComponent::Settings, "{ \"tab_size\": 3 }", cx)
            .await
            .err()
            .expect("the write should be refused");
        assert!(
            error.to_string().contains("Save or reload it first"),
            "{error:#}"
        );
        assert_eq!(setup.content().await, changed);
        assert_eq!(buffer.read_with(cx, |buffer, _| buffer.text()), edited);
        cx.run_until_parked();
    }
}

#[gpui::test(iterations = 10)]
async fn test_readers_do_not_cancel_each_other(cx: &mut TestAppContext) {
    let setup = Setup::new(json!({ ".idea": { "feather.xml": FOREIGN } }), cx).await;
    let readers = (0..4)
        .map(|_| {
            let project = setup.project.clone();
            let worktree = setup.worktree.clone();
            cx.spawn(async move |mut cx| {
                FeatherFile::open(&project, &worktree, &mut cx)
                    .await?
                    .json(FeatherComponent::Settings)
            })
        })
        .collect::<Vec<_>>();
    for json in futures::future::join_all(readers).await {
        assert_eq!(json.unwrap().as_deref(), Some("{}"));
    }
}

#[gpui::test]
async fn test_a_broken_file_is_not_touched(cx: &mut TestAppContext) {
    let duplicate = FOREIGN.replace("\"Other\"", "\"FeatherSettings\"");
    let conflict = format!("<<<<<<< ours\n{FOREIGN}=======\n>>>>>>> theirs\n");
    for (content, reason) in [
        ("<project>", "not well-formed"),
        (duplicate.as_str(), "2 components"),
        (conflict.as_str(), "conflict markers"),
    ] {
        let setup = Setup::new(json!({ ".idea": { "feather.xml": content } }), cx).await;
        let result = setup.write(FeatherComponent::Settings, "[1]", cx).await;
        let message = format!("{:#}", result.err().unwrap());
        assert!(message.contains(reason), "{message}");
        assert!(message.contains(".idea/feather.xml"), "{message}");
        assert_eq!(setup.content().await, content);
        let buffer = setup.open_buffer(cx).await;
        assert!(!buffer.read_with(cx, |buffer, _| buffer.is_dirty()));
    }
}

#[gpui::test]
async fn test_only_an_untouched_gitignore_is_taken_back(cx: &mut TestAppContext) {
    let setup = Setup::new(json!({ "a.rs": "" }), cx).await;
    setup
        .write(FeatherComponent::Settings, "{}", cx)
        .await
        .unwrap();
    let gitignore = Path::new(path!("/dir/.idea/.gitignore"));
    let remove = |cx: &mut TestAppContext| {
        let project = setup.project.clone();
        let worktree = setup.worktree.clone();
        cx.spawn(async move |mut cx| {
            feather_file::remove_created_gitignore(&project, &worktree, &mut cx).await
        })
    };

    remove(cx).await.unwrap();
    assert!(setup.fs.is_file(gitignore).await);

    setup
        .fs
        .remove_file(path!("/dir/.idea/feather.xml").as_ref(), Default::default())
        .await
        .unwrap();
    remove(cx).await.unwrap();
    assert!(!setup.fs.is_file(gitignore).await);
}
