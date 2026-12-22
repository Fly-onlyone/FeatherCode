use crate::{get_all_tasks, init_test, search};
use async_trait::async_trait;
use collections::HashMap;
use fs::{FakeFs, Fs as _, RemoveOptions};
use futures::future::BoxFuture;
use gpui::{App, Entity, TestAppContext, UpdateGlobal as _};
use language::{
    Language, LanguageConfig, LanguageMatcher, LanguageName, ManifestName, Toolchain,
    ToolchainList, ToolchainLister, ToolchainMetadata,
    language_settings::{AllLanguageSettings, LanguageSettings},
};
use pretty_assertions::assert_eq;
use project::{
    Candidates, Event, PathMatchCandidateSet, Project, ProjectPath, TaskContexts,
    idea::{FolderKind, IdeaModels, names_toolchain},
    search::SearchQuery,
    task_store::TaskStore,
    trusted_worktrees::{self, PathTrust, TrustedWorktrees},
};
use serde_json::{Value, json};
use settings::{ProjectFolder, Settings as _, SettingsLocation, SettingsStore, WorktreeId};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};
use task::{ShellKind, TaskContext};
use util::{
    path,
    paths::PathMatcher,
    rel_path::{RelPath, rel_path},
};
use worktree::EntryKind;

const TASKS: &str = r#"[{ "label": "from idea", "command": "echo" }]"#;

fn init_idea_test(cx: &mut TestAppContext) {
    init_test(cx);
    cx.update(|cx| {
        cx.set_global(ProjectFolder::Idea);
        TaskStore::init(None);
    });
}

fn project_xml(components: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<project version=\"4\">\n{components}\n</project>"
    )
}

fn feather_xml(settings: &str) -> String {
    project_xml(&format!(
        "  <component name=\"FeatherSettings\"><![CDATA[{settings}]]></component>"
    ))
}

async fn open_project(
    files: Value,
    cx: &mut TestAppContext,
) -> (Arc<FakeFs>, Entity<Project>, WorktreeId) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/dir"), files).await;
    let project = Project::test(fs.clone(), [path!("/dir").as_ref()], cx).await;
    cx.run_until_parked();
    let worktree_id = only_worktree_id(&project, cx);
    (fs, project, worktree_id)
}

fn only_worktree_id(project: &Entity<Project>, cx: &mut TestAppContext) -> WorktreeId {
    project.read_with(cx, |project, cx| {
        project.worktrees(cx).next().unwrap().read(cx).id()
    })
}

async fn write(fs: &FakeFs, path: &str, content: &str, cx: &mut TestAppContext) {
    fs.insert_file(path, content.as_bytes().to_vec()).await;
    cx.run_until_parked();
}

fn settings_for(
    worktree_id: WorktreeId,
    path: &str,
    language: Option<&'static str>,
    cx: &mut TestAppContext,
) -> Arc<LanguageSettings> {
    cx.update(|cx| {
        let location = Some(SettingsLocation {
            worktree_id,
            path: rel_path(path),
        });
        AllLanguageSettings::get(location, cx).language(
            location,
            language.map(LanguageName::new_static).as_ref(),
            cx,
        )
    })
}

fn tab_size(worktree_id: WorktreeId, cx: &mut TestAppContext) -> u32 {
    settings_for(worktree_id, "a.rs", None, cx).tab_size.get()
}

async fn task_labels(
    project: &Entity<Project>,
    worktree_id: WorktreeId,
    cx: &mut TestAppContext,
) -> Vec<String> {
    let mut contexts = TaskContexts::default();
    contexts.active_worktree_context = Some((worktree_id, TaskContext::default()));
    cx.update(|cx| get_all_tasks(project, Arc::new(contexts), cx))
        .await
        .into_iter()
        .map(|(_, task)| task.resolved_label)
        .collect()
}

/// `Err` for a message that is shown, `Ok` for one that is taken away.
type Messages = Rc<RefCell<Vec<Result<String, String>>>>;

fn record_messages(project: &Entity<Project>, cx: &mut TestAppContext) -> Messages {
    let messages = Messages::default();
    cx.update(|cx| {
        cx.subscribe(project, {
            let messages = messages.clone();
            move |_, event, _| match event {
                Event::Toast { message, .. } => messages.borrow_mut().push(Err(message.clone())),
                Event::HideToast { notification_id } => {
                    messages.borrow_mut().push(Ok(notification_id.to_string()))
                }
                _ => {}
            }
        })
        .detach();
    });
    messages
}

fn shown(messages: &Messages) -> Vec<String> {
    messages
        .borrow_mut()
        .drain(..)
        .filter_map(Result::err)
        .collect()
}

#[gpui::test]
async fn test_feather_xml_replaces_the_zed_folder(cx: &mut TestAppContext) {
    init_idea_test(cx);
    let (fs, project, worktree_id) = open_project(
        json!({
            ".zed": {
                "settings.json": r#"{ "tab_size": 8 }"#,
                "tasks.json": r#"[{ "label": "from zed", "command": "echo" }]"#,
            },
            ".idea": {
                "feather.xml": project_xml(&format!(
                    "  <component name=\"FeatherSettings\"><![CDATA[{{ \"tab_size\": 3 }}]]></component>\n  \
                     <component name=\"FeatherTasks\"><![CDATA[{TASKS}]]></component>"
                )),
            },
            "a.rs": "",
        }),
        cx,
    )
    .await;

    assert_eq!(tab_size(worktree_id, cx), 3);
    assert_eq!(task_labels(&project, worktree_id, cx).await, ["from idea"]);

    write(
        &fs,
        path!("/dir/.idea/feather.xml"),
        &feather_xml(r#"{ "tab_size": 5 }"#),
        cx,
    )
    .await;
    assert_eq!(tab_size(worktree_id, cx), 5);
    assert!(task_labels(&project, worktree_id, cx).await.is_empty());

    fs.remove_dir(
        path!("/dir/.idea").as_ref(),
        RemoveOptions {
            recursive: true,
            ignore_if_not_exists: false,
        },
    )
    .await
    .unwrap();
    cx.run_until_parked();
    assert_eq!(tab_size(worktree_id, cx), 4);
}

#[gpui::test]
async fn test_zed_folder_is_ignored(cx: &mut TestAppContext) {
    init_idea_test(cx);
    let (fs, project, worktree_id) = open_project(
        json!({
            ".zed": {
                "settings.json": r#"{ "tab_size": 8 }"#,
                "tasks.json": r#"[{ "label": "from zed", "command": "echo" }]"#,
            },
            "a.rs": "",
        }),
        cx,
    )
    .await;
    assert_eq!(tab_size(worktree_id, cx), 4);
    assert!(task_labels(&project, worktree_id, cx).await.is_empty());

    write(
        &fs,
        path!("/dir/.zed/settings.json"),
        r#"{ "tab_size": 7 }"#,
        cx,
    )
    .await;
    assert_eq!(tab_size(worktree_id, cx), 4);
    assert!(
        !fs.is_dir(path!("/dir/.idea").as_ref()).await,
        "opening a project must not create the folder"
    );
}

#[gpui::test]
async fn test_idea_folder_is_ignored_with_the_switch_off(cx: &mut TestAppContext) {
    init_test(cx);
    let (_, _, worktree_id) = open_project(
        json!({
            ".idea": { "feather.xml": feather_xml(r#"{ "tab_size": 3 }"#) },
            "a.rs": "",
        }),
        cx,
    )
    .await;
    assert_eq!(tab_size(worktree_id, cx), 4);
    cx.read(|cx| assert!(IdeaModels::model(worktree_id, cx).is_none()));
}

#[gpui::test]
async fn test_broken_files_change_nothing(cx: &mut TestAppContext) {
    init_idea_test(cx);
    let modules = project_xml(
        r#"  <component name="ProjectModuleManager">
    <modules>
      <module fileurl="file://$PROJECT_DIR$/.idea/app.iml" filepath="$PROJECT_DIR$/.idea/app.iml" />
    </modules>
  </component>"#,
    );
    let (fs, project, worktree_id) = open_project(
        json!({
            ".idea": {
                "feather.xml": feather_xml(r#"{ "tab_size": 3 }"#),
                "modules.xml": modules,
                "app.iml": module_xml(r#"<excludeFolder url="file://$MODULE_DIR$/out" />"#),
            },
            "a.rs": "",
        }),
        cx,
    )
    .await;
    let messages = record_messages(&project, cx);
    let is_excluded = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            IdeaModels::model(worktree_id, cx)
                .unwrap()
                .folders
                .is_excluded(rel_path("out/a.rs"))
        })
    };
    assert!(is_excluded(cx));

    let feather_file = path!("/dir/.idea/feather.xml");
    write(&fs, feather_file, &feather_xml(r#"{ "tab_size": "#), cx).await;
    let toasts = shown(&messages);
    assert_eq!(toasts.len(), 1, "{toasts:?}");
    assert!(toasts[0].contains(".idea/feather.xml"), "{toasts:?}");
    assert!(toasts[0].contains("FeatherSettings"), "{toasts:?}");
    assert_eq!(tab_size(worktree_id, cx), 3);

    for broken in [
        "",
        "<project>",
        "<<<<<<< ours\n<a/>\n=======\n<b/>\n>>>>>>> theirs",
    ] {
        write(&fs, feather_file, broken, cx).await;
        assert_eq!(tab_size(worktree_id, cx), 3);
        let toasts = shown(&messages);
        assert!(
            toasts
                .iter()
                .any(|toast| toast.contains(".idea/feather.xml")),
            "{toasts:?}"
        );
    }

    for file in ["modules.xml", "app.iml", "misc.xml", "vcs.xml"] {
        write(
            &fs,
            &format!("{}/{file}", path!("/dir/.idea")),
            "<project",
            cx,
        )
        .await;
        assert!(is_excluded(cx), "{file}");
        assert_eq!(tab_size(worktree_id, cx), 3);
        let toasts = shown(&messages);
        assert!(
            toasts
                .iter()
                .any(|toast| toast.contains(&format!(".idea/{file}"))),
            "{toasts:?}"
        );
    }

    messages.borrow_mut().clear();
    write(&fs, feather_file, &feather_xml(r#"{ "tab_size": 6 }"#), cx).await;
    assert_eq!(tab_size(worktree_id, cx), 6);
    assert!(messages.borrow().iter().any(|message| {
        message
            .as_ref()
            .is_ok_and(|hidden| hidden.contains(".idea/feather.xml"))
    }));
    assert!(shown(&messages).is_empty());
}

#[gpui::test]
async fn test_errors_name_the_tasks_component(cx: &mut TestAppContext) {
    init_idea_test(cx);
    let (fs, project, _) = open_project(json!({ "a.rs": "" }), cx).await;
    let messages = record_messages(&project, cx);
    fs.insert_tree(
        path!("/dir/.idea"),
        json!({
            "feather.xml": project_xml(
                "  <component name=\"FeatherTasks\">[1</component>\n  \
                 <component name=\"FeatherDebug\">[2</component>"
            ),
        }),
    )
    .await;
    cx.run_until_parked();
    let toasts = shown(&messages);
    for component in ["FeatherTasks", "FeatherDebug"] {
        assert!(
            toasts
                .iter()
                .any(|toast| toast.contains(component) && toast.contains(".idea/feather.xml")),
            "{toasts:?}"
        );
    }
}

fn code_style_files(per_project: bool) -> Value {
    json!({
        "codeStyleConfig.xml": format!(
            r#"<component name="ProjectCodeStyleConfiguration">
  <state>
    <option name="USE_PER_PROJECT_SETTINGS" value="{per_project}" />
  </state>
</component>"#
        ),
        "Project.xml": r#"<component name="ProjectCodeStyleConfiguration">
  <code_scheme name="Project" version="173">
    <option name="RIGHT_MARGIN" value="100" />
    <option name="OTHER_INDENT_OPTIONS">
      <value>
        <option name="INDENT_SIZE" value="7" />
      </value>
    </option>
    <codeStyleSettings language="TypeScript">
      <option name="RIGHT_MARGIN" value="90" />
      <indentOptions>
        <option name="INDENT_SIZE" value="2" />
        <option name="TAB_SIZE" value="6" />
      </indentOptions>
    </codeStyleSettings>
    <codeStyleSettings language="go">
      <indentOptions>
        <option name="INDENT_SIZE" value="5" />
        <option name="TAB_SIZE" value="3" />
        <option name="USE_TAB_CHARACTER" value="true" />
      </indentOptions>
    </codeStyleSettings>
    <codeStyleSettings language="Python">
      <indentOptions>
        <option name="INDENT_SIZE" value="4000000000" />
      </indentOptions>
    </codeStyleSettings>
    <codeStyleSettings language="Klingon">
      <indentOptions>
        <option name="INDENT_SIZE" value="1" />
      </indentOptions>
    </codeStyleSettings>
  </code_scheme>
</component>"#,
    })
}

#[gpui::test]
async fn test_code_styles(cx: &mut TestAppContext) {
    init_idea_test(cx);
    // Bound to a name because the project stops watching the folder when it is dropped.
    let (fs, _project, worktree_id) = open_project(
        json!({
            ".idea": {
                "feather.xml": feather_xml(
                    r#"{ "tab_size": 8, "hard_tabs": false, "preferred_line_length": 70 }"#
                ),
                "codeStyles": code_style_files(true),
            },
            "edited": { ".editorconfig": "root = true\n[*]\nindent_size = 9\nindent_style = space\n" },
        }),
        cx,
    )
    .await;
    let style = |path: &str, language, cx: &mut TestAppContext| {
        let settings = settings_for(worktree_id, path, language, cx);
        (
            settings.tab_size.get(),
            settings.hard_tabs,
            settings.preferred_line_length,
        )
    };

    assert_eq!(style("a.ts", Some("TypeScript"), cx), (2, false, 90));
    assert_eq!(style("a.tsx", Some("TSX"), cx), (2, false, 90));
    assert_eq!(style("a.go", Some("Go"), cx), (3, true, 100));
    assert_eq!(style("a.py", Some("Python"), cx), (8, false, 100));
    assert_eq!(style("a.rs", Some("Rust"), cx), (8, false, 100));
    assert_eq!(style("a.txt", None, cx), (7, false, 100));
    assert_eq!(style("edited/a.ts", Some("TypeScript"), cx), (9, false, 90));

    fs.insert_tree(path!("/dir/.idea/codeStyles"), code_style_files(false))
        .await;
    cx.run_until_parked();
    assert_eq!(style("a.ts", Some("TypeScript"), cx), (8, false, 70));
}

#[gpui::test]
async fn test_mapping_a_repository_that_was_found_before(cx: &mut TestAppContext) {
    init_idea_test(cx);
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.project.worktree.file_scan_depth = Some(5);
            });
        });
    });
    let (fs, project, _) = open_project(
        json!({ "libraries": { "mapped": { ".git": {} }, "unmapped": { ".git": {} } } }),
        cx,
    )
    .await;
    let repositories = |cx: &mut TestAppContext| {
        project.read_with(cx, |project, cx| {
            project
                .repositories(cx)
                .values()
                .map(|repository| repository.read(cx).work_directory_abs_path.to_path_buf())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(repositories(cx), Vec::<PathBuf>::new());

    fs.insert_tree(
        path!("/dir/.idea"),
        json!({
            "vcs.xml": project_xml(
                r#"  <component name="VcsDirectoryMappings">
    <mapping directory="$PROJECT_DIR$/libraries/mapped" vcs="Git" />
  </component>"#
            ),
        }),
    )
    .await;
    cx.run_until_parked();
    assert_eq!(
        repositories(cx),
        [PathBuf::from(path!("/dir/libraries/mapped"))]
    );
}

#[gpui::test]
async fn test_mapped_repositories_below_the_scan_depth(cx: &mut TestAppContext) {
    init_idea_test(cx);
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.project.worktree.file_scan_depth = Some(2);
            });
        });
    });
    let deep = json!({ "b": { "c": { "repo": { ".git": {}, "main.rs": "" } } } });
    let (fs, project, _) =
        open_project(json!({ "mapped": deep.clone(), "unmapped": deep }), cx).await;
    fs.insert_tree(path!("/outside"), json!({ ".git": {} }))
        .await;
    project.read_with(cx, |project, cx| {
        assert_eq!(project.repositories(cx).len(), 0);
    });

    fs.insert_tree(
        path!("/dir/.idea"),
        json!({
            "vcs.xml": project_xml(
                r#"  <component name="VcsDirectoryMappings">
    <mapping directory="" vcs="Git" />
    <mapping directory="$PROJECT_DIR$/mapped/b/c/repo" vcs="Git" />
    <mapping directory="$PROJECT_DIR$/../outside" vcs="Git" />
    <mapping directory="$PROJECT_DIR$/unmapped/b/c/repo" vcs="svn" />
  </component>"#
            ),
        }),
    )
    .await;
    cx.run_until_parked();
    project.read_with(cx, |project, cx| {
        assert_eq!(
            project
                .repositories(cx)
                .values()
                .map(|repository| repository.read(cx).work_directory_abs_path.to_path_buf())
                .collect::<Vec<_>>(),
            [PathBuf::from(path!("/dir/mapped/b/c/repo"))]
        );
    });
}

fn module_xml(content: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<module type="PYTHON_MODULE" version="4">
  <component name="NewModuleRootManager">
    <content url="file://$MODULE_DIR$">
      {content}
    </content>
  </component>
</module>"#
    )
}

fn module_project() -> Value {
    json!({
        ".idea": {
            "modules.xml": project_xml(
                r#"  <component name="ProjectModuleManager">
    <modules>
      <module fileurl="file://$PROJECT_DIR$/.idea/app.iml" filepath="$PROJECT_DIR$/.idea/app.iml" />
      <module fileurl="file://$PROJECT_DIR$/out/tool/tool.iml" filepath="$PROJECT_DIR$/out/tool/tool.iml" />
      <module fileurl="file://$PROJECT_DIR$/../other/other.iml" filepath="$PROJECT_DIR$/../other/other.iml" />
    </modules>
  </component>"#
            ),
            "app.iml": module_xml(
                r#"<sourceFolder url="file://$MODULE_DIR$/src" isTestSource="false" />
      <sourceFolder url="file://$MODULE_DIR$/tests" isTestSource="true" />
      <excludeFolder url="file://$MODULE_DIR$/out" />"#
            ),
        },
        "out": {
            "needle.rs": "needle",
            "tool": { "tool.iml": module_xml(""), "needle.rs": "needle" },
        },
        "src": { "needle.rs": "needle" },
        "tests": { "needle.rs": "needle" },
    })
}

async fn found_files(
    project: &Entity<Project>,
    include_ignored: bool,
    cx: &mut TestAppContext,
) -> Vec<String> {
    let query = SearchQuery::text(
        "needle",
        false,
        true,
        include_ignored,
        PathMatcher::default(),
        PathMatcher::default(),
        false,
        None,
    )
    .unwrap();
    let mut files = search(project, query, cx)
        .await
        .unwrap()
        .into_keys()
        .map(|path| path.replace('\\', "/"))
        .collect::<Vec<_>>();
    files.sort();
    files
}

#[gpui::test]
async fn test_module_folders(cx: &mut TestAppContext) {
    init_idea_test(cx);
    let (fs, project, worktree_id) = open_project(module_project(), cx).await;

    cx.read(|cx| {
        let model = IdeaModels::model(worktree_id, cx).unwrap();
        for (path, kind) in [
            ("src/needle.rs", FolderKind::Source),
            ("tests/needle.rs", FolderKind::Test),
            ("out/needle.rs", FolderKind::Excluded),
            ("out/tool/needle.rs", FolderKind::ContentRoot),
            ("readme.md", FolderKind::ContentRoot),
        ] {
            assert_eq!(
                model.folders.enclosing_kind(rel_path(path)),
                Some(kind),
                "{path}"
            );
        }
        assert_eq!(model.folders.kind(rel_path("src/needle.rs")), None);
    });

    assert_eq!(
        found_files(&project, false, cx).await,
        [
            "dir/out/tool/needle.rs",
            "dir/src/needle.rs",
            "dir/tests/needle.rs"
        ]
    );
    assert!(
        found_files(&project, true, cx)
            .await
            .contains(&"dir/out/needle.rs".to_string())
    );
    project.read_with(cx, |project, cx| {
        let worktree = project.worktree_for_id(worktree_id, cx).unwrap();
        assert!(
            worktree
                .read(cx)
                .entry_for_path(rel_path("out/needle.rs"))
                .is_some(),
            "excluded folders stay in the project panel"
        );
    });

    write(
        &fs,
        path!("/dir/.idea/app.iml"),
        &module_xml(r#"<excludeFolder url="file://$MODULE_DIR$/src" />"#),
        cx,
    )
    .await;
    assert_eq!(
        found_files(&project, false, cx).await,
        [
            "dir/out/needle.rs",
            "dir/out/tool/needle.rs",
            "dir/tests/needle.rs"
        ]
    );
}

#[gpui::test]
async fn test_go_to_file_leaves_out_excluded_folders(cx: &mut TestAppContext) {
    init_idea_test(cx);
    let (_, project, worktree_id) = open_project(module_project(), cx).await;
    for (with_model, expected) in [
        (
            true,
            vec!["out/tool/needle.rs", "src/needle.rs", "tests/needle.rs"],
        ),
        (
            false,
            vec![
                "out/needle.rs",
                "out/tool/needle.rs",
                "src/needle.rs",
                "tests/needle.rs",
            ],
        ),
    ] {
        let candidates = project.read_with(cx, |project, cx| PathMatchCandidateSet {
            snapshot: project
                .worktree_for_id(worktree_id, cx)
                .unwrap()
                .read(cx)
                .snapshot(),
            include_ignored: false,
            include_root_name: false,
            candidates: Candidates::Files,
            idea_model: with_model
                .then(|| IdeaModels::model(worktree_id, cx))
                .flatten(),
        });
        let mut paths = fuzzy_nucleo::match_path_sets(
            &[candidates],
            "needle",
            &None,
            fuzzy_nucleo::PathMatchOptions {
                max_results: fuzzy_nucleo::MaxResults::limit::<100>(),
                ..Default::default()
            },
            cx.executor(),
        )
        .await
        .into_iter()
        .map(|path_match| path_match.path.as_unix_str().to_string())
        .collect::<Vec<_>>();
        paths.sort();
        assert_eq!(paths, expected);
    }
}

#[gpui::test]
async fn test_ignored_idea_folder_is_scanned(cx: &mut TestAppContext) {
    init_idea_test(cx);
    let (fs, project, worktree_id) = open_project(
        json!({
            ".git": {},
            ".gitignore": ".idea\n.zed\n",
            ".zed": { "settings.json": "{}" },
            ".idea": {
                "feather.xml": feather_xml(r#"{ "tab_size": 3 }"#),
                "workspace.xml": "<not xml",
                "codeStyles": code_style_files(true),
                "shelf": { "change": { "old.patch": "" } },
                "dataSources": { "a.xml": "" },
                "httpRequests": { "a.http": "" },
                "queries": { "a.sql": "" },
            },
        }),
        cx,
    )
    .await;
    let messages = record_messages(&project, cx);
    assert_eq!(tab_size(worktree_id, cx), 7, "from the code style");
    project.read_with(cx, |project, cx| {
        let worktree = project.worktree_for_id(worktree_id, cx).unwrap();
        let kind = |path: &str| {
            worktree
                .read(cx)
                .entry_for_path(rel_path(path))
                .map(|entry| entry.kind)
        };
        assert_eq!(kind(".idea"), Some(EntryKind::Dir));
        assert_eq!(kind(".idea/codeStyles"), Some(EntryKind::Dir));
        for folder in ["shelf", "dataSources", "httpRequests", "queries"] {
            let path = format!(".idea/{folder}");
            assert_eq!(kind(&path), Some(EntryKind::UnloadedDir), "{folder}");
        }
        assert_eq!(kind(".zed"), Some(EntryKind::UnloadedDir));
    });

    fs.insert_tree(path!("/dir/.idea/codeStyles"), code_style_files(false))
        .await;
    write(&fs, path!("/dir/.idea/workspace.xml"), "<still not", cx).await;
    assert_eq!(tab_size(worktree_id, cx), 3);
    assert!(shown(&messages).is_empty());
}

#[gpui::test]
async fn test_rider_keeps_its_files_in_a_nested_folder(cx: &mut TestAppContext) {
    init_idea_test(cx);
    let (_, _, worktree_id) = open_project(
        json!({
            ".idea": { ".idea.App": { ".idea": {
                "vcs.xml": project_xml(
                    r#"  <component name="VcsDirectoryMappings">
    <mapping directory="$PROJECT_DIR$/../.." vcs="Git" />
    <mapping directory="$PROJECT_DIR$/../../lib" vcs="Git" />
  </component>"#
                ),
            } } },
            "lib": {},
        }),
        cx,
    )
    .await;
    cx.read(|cx| {
        let model = IdeaModels::model(worktree_id, cx).unwrap();
        assert_eq!(model.git_roots, [rel_path("lib").into_arc()]);
    });
}

struct EchoToolchainLister;

#[async_trait]
impl ToolchainLister for EchoToolchainLister {
    async fn list(
        &self,
        _: PathBuf,
        _: Arc<RelPath>,
        _: Option<HashMap<String, String>>,
    ) -> ToolchainList {
        ToolchainList::default()
    }

    async fn resolve(
        &self,
        path: PathBuf,
        _: Option<HashMap<String, String>>,
    ) -> anyhow::Result<Toolchain> {
        Ok(python_toolchain(&path.to_string_lossy()))
    }

    fn activation_script(
        &self,
        _: &Toolchain,
        _: ShellKind,
        _: &App,
    ) -> BoxFuture<'static, Vec<String>> {
        Box::pin(async { Vec::new() })
    }

    fn meta(&self) -> ToolchainMetadata {
        ToolchainMetadata {
            term: "Virtual Environment".into(),
            manifest_name: ManifestName::from(gpui::SharedString::new_static("pyproject.toml")),
        }
    }
}

fn python_toolchain(path: &str) -> Toolchain {
    Toolchain {
        name: "Python".into(),
        path: path.to_string().into(),
        language_name: LanguageName::new_static("Python"),
        as_json: Value::Null,
    }
}

fn python_language() -> Arc<Language> {
    Arc::new(
        Language::new(
            LanguageConfig {
                name: "Python".into(),
                matcher: (LanguageMatcher {
                    path_suffixes: vec!["py".into()],
                    ..Default::default()
                })
                .into(),
                ..Default::default()
            },
            None,
        )
        .with_toolchain_lister(Some(Arc::new(EchoToolchainLister))),
    )
}

fn misc_xml(name: &str, sdk_type: &str) -> String {
    project_xml(&format!(
        r#"  <component name="ProjectRootManager" version="2" project-jdk-name="{name}" project-jdk-type="{sdk_type}" />"#
    ))
}

async fn insert_jdk_tables(fs: &FakeFs) {
    let table = |entries: &[(&str, &str, &str)]| {
        let entries = entries
            .iter()
            .map(|(name, sdk_type, home)| {
                format!(
                    r#"<jdk version="2">
      <name value="{name}" />
      <type value="{sdk_type}" />
      <homePath value="{home}" />
    </jdk>"#
                )
            })
            .collect::<String>();
        format!(
            "<application>\n  <component name=\"ProjectJdkTable\">{entries}</component>\n</application>"
        )
    };
    fs.insert_tree(
        path!("/sdk"),
        json!({ "new": { "python": "" }, "old": { "python": "" }, "java": {} }),
    )
    .await;
    fs.insert_tree(
        paths::jetbrains_config_dir().unwrap(),
        json!({
            "PyCharm2025.3": { "options": { "jdk.table.xml": table(&[
                ("Python 3.14", "Python SDK", path!("/sdk/old/python")),
                ("Python 3.9", "Python SDK", path!("/sdk/old/python")),
            ]) } },
            "PyCharm2026.2": { "options": { "jdk.table.xml": table(&[
                ("Python 3.14", "Python SDK", path!("/sdk/new/python")),
                ("Python 3.9", "Python SDK", path!("/sdk/gone/python")),
                ("Python 3.8", "Python SDK", path!("/sdk/gone/python")),
                ("21", "JavaSDK", path!("/sdk/java")),
            ]) } },
            "consentOptions": {},
        }),
    )
    .await;
}

async fn active_interpreter(
    project: &Entity<Project>,
    worktree_id: WorktreeId,
    cx: &mut TestAppContext,
) -> Option<String> {
    project
        .update(cx, |project, cx| {
            project.active_toolchain(
                ProjectPath {
                    worktree_id,
                    path: rel_path("src/a.py").into(),
                },
                LanguageName::new_static("Python"),
                cx,
            )
        })
        .await
        .map(|toolchain| toolchain.path.to_string())
}

async fn open_python_project(
    trust: bool,
    cx: &mut TestAppContext,
) -> (Arc<FakeFs>, Entity<Project>, WorktreeId) {
    let fs = FakeFs::new(cx.executor());
    insert_jdk_tables(&fs).await;
    fs.insert_tree(
        path!("/dir"),
        json!({
            ".idea": { "misc.xml": misc_xml("Python 3.14", "Python SDK") },
            "src": { "a.py": "" },
        }),
    )
    .await;
    let no_paths: [&Path; 0] = [];
    let project = if trust {
        Project::test_with_worktree_trust(fs.clone(), no_paths, cx).await
    } else {
        Project::test(fs.clone(), no_paths, cx).await
    };
    project.read_with(cx, |project, _| project.languages().add(python_language()));
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/dir"), true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    let worktree_id = only_worktree_id(&project, cx);
    (fs, project, worktree_id)
}

#[gpui::test]
async fn test_project_sdk_is_the_default_interpreter(cx: &mut TestAppContext) {
    init_idea_test(cx);
    let (fs, project, worktree_id) = open_python_project(false, cx).await;
    let new = path!("/sdk/new/python").to_string();
    let old = path!("/sdk/old/python").to_string();
    assert_eq!(
        active_interpreter(&project, worktree_id, cx).await,
        Some(new.clone())
    );
    let named = cx
        .update(|cx| {
            let worktree = project.read(cx).worktree_for_id(worktree_id, cx).unwrap();
            names_toolchain(&worktree, &LanguageName::new_static("Python"), cx)
        })
        .await;
    assert!(named);

    let misc = path!("/dir/.idea/misc.xml");
    write(&fs, misc, &misc_xml("Python 3.9", "Python SDK"), cx).await;
    assert_eq!(
        active_interpreter(&project, worktree_id, cx).await,
        Some(old)
    );
    write(&fs, misc, &misc_xml("Python 3.8", "Python SDK"), cx).await;
    assert_eq!(active_interpreter(&project, worktree_id, cx).await, None);

    write(&fs, misc, &misc_xml("21", "JavaSDK"), cx).await;
    assert_eq!(active_interpreter(&project, worktree_id, cx).await, None);
    cx.read(|cx| {
        let model = IdeaModels::model(worktree_id, cx).unwrap();
        assert_eq!(
            model.project_sdk_home.as_deref(),
            Some(Path::new(path!("/sdk/java")))
        );
    });

    write(&fs, misc, &misc_xml("Python 3.14", "Python SDK"), cx).await;
    assert_eq!(
        active_interpreter(&project, worktree_id, cx).await,
        Some(new)
    );
    project
        .update(cx, |project, cx| {
            project.activate_toolchain(
                ProjectPath {
                    worktree_id,
                    path: RelPath::empty_arc(),
                },
                python_toolchain("chosen"),
                cx,
            )
        })
        .await;
    assert_eq!(
        active_interpreter(&project, worktree_id, cx).await,
        Some("chosen".to_string())
    );
}

#[gpui::test]
async fn test_untrusted_project_runs_nothing(cx: &mut TestAppContext) {
    init_idea_test(cx);
    cx.update(|cx| trusted_worktrees::init(Default::default(), cx));
    let (fs, project, worktree_id) = open_python_project(true, cx).await;
    write(
        &fs,
        path!("/dir/.idea/feather.xml"),
        &feather_xml(r#"{ "tab_size": 3 }"#),
        cx,
    )
    .await;

    assert_eq!(active_interpreter(&project, worktree_id, cx).await, None);
    assert_eq!(tab_size(worktree_id, cx), 4);

    let worktree_store = project.read_with(cx, |project, _| project.worktree_store());
    cx.update(|cx| {
        TrustedWorktrees::try_get_global(cx)
            .unwrap()
            .update(cx, |trusted_worktrees, cx| {
                trusted_worktrees.trust(
                    &worktree_store,
                    [PathTrust::Worktree(worktree_id)].into_iter().collect(),
                    cx,
                );
            });
    });
    cx.run_until_parked();
    assert_eq!(
        active_interpreter(&project, worktree_id, cx).await,
        Some(path!("/sdk/new/python").to_string())
    );
    assert_eq!(tab_size(worktree_id, cx), 3);
}
