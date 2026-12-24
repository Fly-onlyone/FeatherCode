use std::{cell::RefCell, path::Path, process::ExitStatus, rc::Rc, sync::Arc, time::Duration};

use anyhow::Result;
use collections::HashMap;
use editor::Editor;
use feather_idea::run_configuration::{
    BeforeLaunchStep, ConfigurationReference, RunConfiguration, RunConfigurationKind,
};
use fs::{FakeFs, Fs as _, RemoveOptions};
use futures::channel::oneshot;
use gpui::{
    App, AppContext as _, Context, Entity, Focusable as _, Task, TestAppContext, VisualTestContext,
    Window, px, size,
};
use language::Buffer;
use project::{Project, WorktreeId, debugger::session::ThreadStatus, trusted_worktrees};
use serde_json::json;
use settings::{DEFAULT_KEYMAP_PATH, KeymapFile};
use task::{DebugScenario, SharedTaskContext, SpawnInTerminal, TaskContext, TaskTemplate};
use util::path;
use workspace::{AppState, DebuggerProvider, MultiWorkspace, TerminalProvider, Workspace};

use crate::{
    Change, ConfigurationList, EditConfigurations, Entry, Mode, Place, RunConfigurationsDialog,
    RunStore, Storage,
    configuration_list::Row,
    runner::{Plan, Step, plan},
};

/// Keeps what would have run, and lets a test say how it ended.
#[derive(Clone, Default)]
struct Terminals(Rc<RefCell<Vec<(SpawnInTerminal, oneshot::Sender<ExitStatus>)>>>);

impl TerminalProvider for Terminals {
    fn spawn(
        &self,
        task: SpawnInTerminal,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Option<Result<ExitStatus>>> {
        let (sender, receiver) = oneshot::channel();
        self.0.borrow_mut().push((task, sender));
        cx.background_spawn(async move { receiver.await.ok().map(Ok) })
    }
}

impl Terminals {
    /// The names of what runs now.
    fn running(&self) -> Vec<String> {
        let mut names = self
            .0
            .borrow()
            .iter()
            .map(|(task, _)| task.full_label.clone())
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    fn finish(&self, name: &str, succeeds: bool, cx: &mut VisualTestContext) -> SpawnInTerminal {
        let index = self
            .0
            .borrow()
            .iter()
            .position(|(task, _)| task.full_label == name)
            .expect("the task runs");
        let (task, sender) = self.0.borrow_mut().remove(index);
        sender.send(exit_status(succeeds)).ok();
        cx.run_until_parked();
        task
    }
}

fn exit_status(succeeds: bool) -> ExitStatus {
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt as _;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt as _;
    ExitStatus::from_raw(if succeeds { 0 } else { 256 })
}

#[derive(Clone, Default)]
struct Debuggers(Rc<RefCell<Vec<(DebugScenario, Option<WorktreeId>)>>>);

impl DebuggerProvider for Debuggers {
    fn start_session(
        &self,
        definition: DebugScenario,
        _task_context: SharedTaskContext,
        _active_buffer: Option<Entity<Buffer>>,
        worktree_id: Option<WorktreeId>,
        _window: &mut Window,
        _cx: &mut App,
    ) {
        self.0.borrow_mut().push((definition, worktree_id));
    }

    fn spawn_task_or_modal(
        &self,
        _workspace: &mut Workspace,
        _action: &zed_actions::Spawn,
        _window: &mut Window,
        _cx: &mut Context<Workspace>,
    ) {
    }

    fn task_scheduled(&self, _cx: &mut App) {}

    fn debug_scenario_scheduled(&self, _cx: &mut App) {}

    fn debug_scenario_scheduled_last(&self, _cx: &App) -> bool {
        false
    }

    fn active_thread_state(&self, _cx: &App) -> Option<ThreadStatus> {
        None
    }
}

struct Fixture {
    workspace: Entity<Workspace>,
    project: Entity<Project>,
    store: Entity<RunStore>,
    fs: Arc<FakeFs>,
    terminals: Terminals,
    debuggers: Debuggers,
}

async fn open(
    tree: serde_json::Value,
    cx: &mut TestAppContext,
) -> (Fixture, &mut VisualTestContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        cx.set_global(db::AppDatabase::test_new());
        editor::init(cx);
        crate::init(cx);
        for keymap in [
            DEFAULT_KEYMAP_PATH,
            "keymaps/linux/jetbrains.json",
            "keymaps/feather/default.json",
            "keymaps/feather/jetbrains.json",
        ] {
            cx.bind_keys(
                KeymapFile::load_asset_allow_partial_failure(keymap, cx).expect("the keymap loads"),
            );
        }
        app_state
    });
    let fs = app_state.fs.as_fake();
    fs.insert_tree(path!("/project"), tree).await;
    let project = Project::test(fs.clone(), [path!("/project").as_ref()], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let terminals = Terminals::default();
    let debuggers = Debuggers::default();
    workspace.update(cx, |workspace, _| {
        workspace.set_terminal_provider(terminals.clone());
        workspace.set_debugger_provider(debuggers.clone());
    });
    workspace.update_in(cx, |workspace, window, cx| {
        let focus_handle = workspace.focus_handle(cx);
        window.focus(&focus_handle, cx);
    });
    let store = cx.update(|_, cx| RunStore::of_project(&project, cx));
    cx.run_until_parked();
    let fixture = Fixture {
        workspace,
        project,
        store,
        fs,
        terminals,
        debuggers,
    };
    (fixture, cx)
}

impl Fixture {
    fn names(&self, cx: &mut VisualTestContext) -> Vec<String> {
        self.store.read_with(cx, |store, _| {
            store
                .entries()
                .map(|entry| entry.configuration.name.clone())
                .collect()
        })
    }

    fn entry(&self, name: &str, cx: &mut VisualTestContext) -> Entry {
        self.store.read_with(cx, |store, _| {
            store
                .entries()
                .find(|entry| entry.configuration.name == name)
                .cloned()
                .unwrap_or_else(|| panic!("{name} is not listed"))
        })
    }

    fn selected(&self, cx: &mut VisualTestContext) -> Option<String> {
        self.store.read_with(cx, |store, _| {
            store
                .selected()
                .map(|entry| entry.configuration.name.clone())
        })
    }

    fn plan(&self, name: &str, mode: Mode, cx: &mut VisualTestContext) -> Result<Plan> {
        let id = self.entry(name, cx).id;
        self.store.read_with(cx, |store, _| plan(store, &id, mode))
    }

    fn run(&self, name: &str, mode: Mode, cx: &mut VisualTestContext) {
        let id = self.entry(name, cx).id;
        self.workspace.update_in(cx, |workspace, window, cx| {
            crate::run(workspace, &self.store, &id, mode, window, cx);
        });
        cx.run_until_parked();
    }

    fn notifications(&self, cx: &mut VisualTestContext) -> usize {
        self.workspace
            .read_with(cx, |workspace, _| workspace.notification_ids().len())
    }

    async fn text(&self, file: &str) -> Option<String> {
        self.fs
            .load(&Path::new(path!("/project")).join(file))
            .await
            .ok()
    }

    async fn write(&self, file: &str, text: &str, cx: &mut VisualTestContext) {
        let path = Path::new(path!("/project")).join(file);
        self.fs.create_dir(path.parent().unwrap()).await.unwrap();
        self.fs.insert_file(path, text.as_bytes().to_vec()).await;
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
    }

    async fn apply(&self, change: Change, cx: &mut VisualTestContext) -> Result<()> {
        let applied = self
            .store
            .update(cx, |store, cx| store.apply(change, cx))
            .await;
        cx.run_until_parked();
        applied.map(|_| ())
    }

    async fn edit(
        &self,
        name: &str,
        storage: Option<Storage>,
        edit: impl FnOnce(&mut RunConfiguration),
        cx: &mut VisualTestContext,
    ) -> Result<()> {
        let entry = self.entry(name, cx);
        let mut edited = entry.configuration.clone();
        edit(&mut edited);
        self.apply(
            Change::Update {
                storage: storage.unwrap_or(Storage::of(&entry)),
                id: entry.id,
                base: entry.configuration,
                edited,
            },
            cx,
        )
        .await
    }
}

fn project_file(configurations: &str) -> String {
    format!("<component name=\"ProjectRunConfigurationManager\">\n{configurations}\n</component>")
}

fn cargo(name: &str, method: &str) -> String {
    format!(
        "  <configuration name=\"{name}\" type=\"CargoCommandRunConfiguration\" \
         factoryName=\"Cargo Command\">\n    <option name=\"command\" value=\"run\" />\n    \
         <method v=\"2\">{method}</method>\n  </configuration>"
    )
}

fn before(name: &str) -> String {
    format!(
        "<option name=\"RunConfigurationTask\" enabled=\"true\" run_configuration_name=\"{name}\" \
         run_configuration_type=\"CargoCommandRunConfiguration\" />"
    )
}

fn compound(name: &str, members: &[(&str, &str)]) -> String {
    let members = members
        .iter()
        .map(|(name, type_id)| format!("<toRun name=\"{name}\" type=\"{type_id}\" />"))
        .collect::<String>();
    format!(
        "  <configuration name=\"{name}\" type=\"CompoundRunConfigurationType\">{members}\
         </configuration>"
    )
}

const CARGO: &str = "CargoCommandRunConfiguration";
const SHELL: &str = "ShConfigurationType";
const COMPOUND: &str = "CompoundRunConfigurationType";

const SCRIPT: &str = "  <configuration name=\"script\" type=\"ShConfigurationType\">\
     <option name=\"SCRIPT_TEXT\" value=\"echo\" />\
     <option name=\"EXECUTE_SCRIPT_FILE\" value=\"false\" /></configuration>";

const WORKSPACE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="ChangeListManager"><list id="1"   name='x' /></component>
  <component name="RunManager" selected="Cargo.serve">
    <configuration name="serve" type="CargoCommandRunConfiguration" factoryName="Cargo Command" folderName="Servers">
      <option name="command" value="run --bin serve" />
      <envs>
        <env name="TOKEN" value="s3cret" />
      </envs>
      <method v="2" />
    </configuration>
    <configuration name="Tomcat" type="com.example.Tomcat"   factoryName="Local">
      <deployment><artifact  name = "a"/></deployment>
    </configuration>
    <configuration name="tried" type="CargoCommandRunConfiguration" factoryName="Cargo Command" temporary="true">
      <option name="command" value="check" />
    </configuration>
  </component>
</project>"#;

#[gpui::test]
async fn test_configurations_of_all_places_are_listed(cx: &mut TestAppContext) {
    let (fixture, cx) = open(
        json!({
            ".idea": {
                "workspace.xml": WORKSPACE,
                "runConfigurations": { "build.xml": project_file(&cargo("build", "")) },
            },
            ".run": {
                "a.run.xml": project_file(&format!("{}\n{SCRIPT}", cargo("Zeta", ""))),
                "other.xml": project_file(&cargo("not a run file", "")),
                "more": { "b.run.xml": project_file(&cargo("deep", "")) },
            },
        }),
        cx,
    )
    .await;
    assert_eq!(
        fixture.names(cx),
        [
            "serve", "build", "deep", "script", "Tomcat", "Zeta", "tried"
        ]
    );
    assert_eq!(fixture.selected(cx).as_deref(), Some("serve"));
    assert!(!fixture.entry("Tomcat", cx).can_run());
    assert!(fixture.entry("tried", cx).is_temporary());
    assert_eq!(
        fixture.entry("deep", cx).id.place,
        Place::File(".run/more/b.run.xml".into())
    );
}

#[gpui::test]
async fn test_project_files_are_watched(cx: &mut TestAppContext) {
    let (fixture, cx) = open(
        json!({ ".run": { "a.run.xml": project_file(&cargo("a", "")) } }),
        cx,
    )
    .await;
    fixture
        .write(
            ".idea/runConfigurations/b.xml",
            &project_file(&cargo("b", "")),
            cx,
        )
        .await;
    assert_eq!(fixture.names(cx), ["a", "b"]);

    // A file that is half written keeps what it had, and the user learns of it.
    fixture.write(".run/a.run.xml", "<component", cx).await;
    assert_eq!(fixture.names(cx), ["a", "b"]);
    fixture.store.read_with(cx, |store, _| {
        let problems = store.problems().collect::<Vec<_>>();
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains(".run/a.run.xml"));
    });

    fixture
        .fs
        .remove_file(
            path!("/project/.run/a.run.xml").as_ref(),
            RemoveOptions::default(),
        )
        .await
        .unwrap();
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    assert_eq!(fixture.names(cx), ["b"]);
}

#[gpui::test]
async fn test_the_selection_is_remembered(cx: &mut TestAppContext) {
    let (mut fixture, cx) = open(
        json!({
            ".idea": { "workspace.xml": WORKSPACE },
            ".run": { "a.run.xml": project_file(&cargo("a", "")) },
        }),
        cx,
    )
    .await;
    let id = fixture.entry("a", cx).id;
    fixture.store.update(cx, |store, cx| store.select(&id, cx));
    cx.run_until_parked();

    // Another store of the same folder, as after a restart.
    fixture.store = cx.update(|_, cx| cx.new(|cx| RunStore::new(fixture.project.clone(), cx)));
    cx.run_until_parked();
    assert_eq!(fixture.selected(cx).as_deref(), Some("a"));

    fixture
        .fs
        .remove_file(
            path!("/project/.run/a.run.xml").as_ref(),
            RemoveOptions::default(),
        )
        .await
        .unwrap();
    fixture.store.update(cx, |store, cx| store.reload_all(cx));
    cx.run_until_parked();
    assert_eq!(fixture.selected(cx).as_deref(), Some("serve"));
}

#[gpui::test]
async fn test_configurations_with_the_same_name_are_told_apart(cx: &mut TestAppContext) {
    let (fixture, cx) = open(
        json!({
            ".idea": { "runConfigurations": { "a.xml": project_file(&cargo("same", "")) } },
            ".run": { "a.run.xml": project_file(&cargo("same", "")) },
        }),
        cx,
    )
    .await;
    let labels = fixture.store.read_with(cx, |store, _| {
        store
            .entries()
            .map(|entry| store.label(entry))
            .collect::<Vec<_>>()
    });
    assert_eq!(
        labels,
        [
            "same (Cargo, .idea/runConfigurations/a.xml)",
            "same (Cargo, .run/a.run.xml)",
        ]
    );
}

#[gpui::test]
async fn test_plans(cx: &mut TestAppContext) {
    let unknown_step = "<option name=\"NpmBeforeRunTask\" enabled=\"true\" />";
    let (fixture, cx) = open(
        json!({ ".run": { "a.run.xml": project_file(&[
            cargo("first", ""),
            cargo("second", &before("first")),
            cargo("third", &format!("{unknown_step}{}", before("second"))),
            cargo("lost", &before("nowhere")),
            cargo("snake", &before("tail")),
            cargo("tail", &before("snake")),
            SCRIPT.to_string(),
            compound("all", &[
                ("first", CARGO), ("script", SHELL), ("inner", COMPOUND), ("nowhere", CARGO),
            ]),
            compound("inner", &[("all", COMPOUND), ("first", CARGO), ("second", CARGO)]),
            compound("loop", &[("loop", COMPOUND)]),
            "  <configuration name=\"Tomcat\" type=\"com.example.Tomcat\" />".to_string(),
        ].join("\n")) } }),
        cx,
    )
    .await;
    let labels = |plan: &Plan| {
        plan.sequences
            .iter()
            .map(|sequence| {
                sequence
                    .iter()
                    .map(|step| step.label().to_string())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };

    let third = fixture.plan("third", Mode::Run, cx).unwrap();
    assert_eq!(labels(&third), [["first", "second", "third"]]);
    assert_eq!(third.notices.len(), 1);
    assert!(third.notices[0].contains("Run an npm script"));

    let second = fixture.plan("second", Mode::Debug, cx).unwrap();
    let modes = second.sequences[0]
        .iter()
        .filter_map(|step| match step {
            Step::Configuration(step) => Some(step.mode),
            Step::Task { .. } => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(modes, [Mode::Run, Mode::Debug]);

    let error = fixture.plan("lost", Mode::Run, cx).unwrap_err();
    assert!(error.to_string().contains("nowhere"));
    let error = fixture.plan("Tomcat", Mode::Run, cx).unwrap_err();
    assert!(error.to_string().contains("com.example.Tomcat"));
    let error = fixture.plan("script", Mode::Debug, cx).unwrap_err();
    assert!(error.to_string().contains("no debugger"));

    let snake = fixture.plan("snake", Mode::Run, cx).unwrap();
    assert_eq!(labels(&snake), [["tail", "snake"]]);
    assert!(snake.notices[0].contains("starts itself"));

    let all = fixture.plan("all", Mode::Debug, cx).unwrap();
    assert_eq!(
        labels(&all),
        [vec!["first"], vec!["script"], vec!["first", "second"]]
    );
    let notices = all.notices.join("\n");
    assert!(notices.contains("starts itself"), "{notices}");
    assert!(notices.contains("no debugger"), "{notices}");
    assert!(notices.contains("nowhere"), "{notices}");
    let error = fixture.plan("loop", Mode::Run, cx).unwrap_err();
    assert!(error.to_string().contains("nothing that can start"));
}

#[gpui::test]
async fn test_steps_run_one_after_the_other(cx: &mut TestAppContext) {
    let (fixture, cx) = open(
        json!({ ".run": { "a.run.xml": project_file(&[
            cargo("first", ""),
            cargo("second", &before("first")),
            compound("all", &[("first", CARGO), ("second", CARGO)]),
        ].join("\n")) } }),
        cx,
    )
    .await;

    fixture.run("second", Mode::Run, cx);
    assert_eq!(fixture.terminals.running(), ["first"]);
    let first = fixture.terminals.finish("first", true, cx);
    assert!(first.command.unwrap().contains("cargo run"));
    assert_eq!(first.env["RUST_BACKTRACE"], "short");
    assert_eq!(first.cwd.as_deref(), Some(path!("/project").as_ref()));
    assert_eq!(fixture.terminals.running(), ["second"]);
    fixture.terminals.finish("second", true, cx);
    assert_eq!(fixture.notifications(cx), 0);

    fixture.run("second", Mode::Run, cx);
    fixture.terminals.finish("first", false, cx);
    assert!(fixture.terminals.running().is_empty());
    assert_eq!(fixture.notifications(cx), 1);

    fixture.run("all", Mode::Run, cx);
    assert_eq!(fixture.terminals.running(), ["first", "first"]);
}

#[gpui::test]
async fn test_a_missing_file_stops_the_launch(cx: &mut TestAppContext) {
    let script = "  <configuration name=\"main\" type=\"PythonConfigurationType\" \
        factoryName=\"Python\"><option name=\"SCRIPT_NAME\" value=\"$PROJECT_DIR$/main.py\" />\
        </configuration>";
    let (fixture, cx) = open(json!({ ".run": { "a.run.xml": project_file(script) } }), cx).await;
    fixture.run("main", Mode::Run, cx);
    assert!(fixture.terminals.running().is_empty());
    assert_eq!(fixture.notifications(cx), 1);
    fixture.run("main", Mode::Debug, cx);
    assert!(fixture.debuggers.0.borrow().is_empty());

    fixture.write("main.py", "", cx).await;
    fixture.run("main", Mode::Run, cx);
    assert_eq!(fixture.terminals.running(), ["main"]);
}

#[gpui::test]
async fn test_debugging_names_the_adapter(cx: &mut TestAppContext) {
    let (fixture, cx) = open(
        json!({ ".run": { "a.run.xml": project_file(&[
            cargo("first", ""),
            cargo("app", &before("first")),
        ].join("\n")) } }),
        cx,
    )
    .await;
    fixture.run("app", Mode::Debug, cx);
    assert!(fixture.debuggers.0.borrow().is_empty());
    fixture.terminals.finish("first", true, cx);
    let started = fixture.debuggers.0.borrow_mut().pop().unwrap();
    assert_eq!(started.0.adapter, "CodeLLDB");
    assert_eq!(started.0.label, "app");
    assert!(started.0.build.is_some());
    assert_eq!(started.1, Some(fixture.entry("app", cx).id.worktree_id));
}

#[gpui::test]
async fn test_nothing_runs_in_a_project_that_is_not_trusted(cx: &mut TestAppContext) {
    let (fixture, cx) = open(
        json!({ ".run": { "a.run.xml": project_file(&cargo("a", "")) } }),
        cx,
    )
    .await;
    cx.update(|_, cx| trusted_worktrees::init(HashMap::default(), cx));
    for mode in [Mode::Run, Mode::Debug] {
        fixture.run("a", mode, cx);
    }
    assert!(fixture.terminals.running().is_empty());
    assert!(fixture.debuggers.0.borrow().is_empty());
    assert_eq!(fixture.notifications(cx), 1);
    assert_eq!(fixture.names(cx), ["a"]);
}

#[gpui::test]
async fn test_saving_leaves_everything_else_as_it_is(cx: &mut TestAppContext) {
    let (fixture, cx) = open(json!({ ".idea": { "workspace.xml": WORKSPACE } }), cx).await;
    fixture
        .edit(
            "serve",
            None,
            |serve| serve.set_value("command", "run --bin other"),
            cx,
        )
        .await
        .unwrap();
    assert_eq!(
        fixture.text(".idea/workspace.xml").await.unwrap(),
        WORKSPACE.replace("run --bin serve", "run --bin other")
    );
    assert_eq!(
        fixture.entry("serve", cx).configuration.value("command"),
        "run --bin other"
    );

    // The file has changed again since the user opened the configuration.
    let entry = fixture.entry("serve", cx);
    let on_disk = WORKSPACE.replace("run --bin serve", "test");
    fixture.write(".idea/workspace.xml", &on_disk, cx).await;
    let mut edited = entry.configuration.clone();
    edited.set_value("command", "bench");
    let result = fixture
        .apply(
            Change::Update {
                id: entry.id,
                base: entry.configuration,
                edited,
                storage: Storage::Workspace,
            },
            cx,
        )
        .await;
    assert!(result.unwrap_err().to_string().contains("Command"));
    assert_eq!(fixture.text(".idea/workspace.xml").await, Some(on_disk));
}

#[gpui::test]
async fn test_a_configuration_moves_between_places(cx: &mut TestAppContext) {
    let (fixture, cx) = open(json!({ ".idea": { "workspace.xml": WORKSPACE } }), cx).await;
    let serve = fixture.entry("serve", cx).id;
    fixture
        .store
        .update(cx, |store, cx| store.select(&serve, cx));
    fixture
        .edit(
            "serve",
            Some(Storage::RunFolder),
            |serve| serve.name = "my server".into(),
            cx,
        )
        .await
        .unwrap();
    let workspace = fixture.text(".idea/workspace.xml").await.unwrap();
    assert!(!workspace.contains("name=\"serve\""));
    assert!(workspace.contains("<deployment><artifact  name = \"a\"/></deployment>"));
    let file = fixture.text(".run/my server.run.xml").await.unwrap();
    assert!(file.starts_with("<component name=\"ProjectRunConfigurationManager\">\n  <conf"));
    assert!(file.contains("name=\"my server\"") && file.contains("s3cret"));
    assert_eq!(fixture.selected(cx).as_deref(), Some("my server"));

    fixture
        .edit("my server", Some(Storage::ProjectFolder), |_| {}, cx)
        .await
        .unwrap();
    assert_eq!(fixture.text(".run/my server.run.xml").await, None);
    assert!(
        fixture
            .text(".idea/runConfigurations/my_server.xml")
            .await
            .is_some()
    );

    // What a JetBrains IDE holds as temporary stays so until it is stored elsewhere.
    fixture
        .edit(
            "tried",
            None,
            |tried| tried.set_value("command", "build"),
            cx,
        )
        .await
        .unwrap();
    assert!(fixture.entry("tried", cx).is_temporary());
    fixture
        .edit("tried", Some(Storage::Workspace), |_| {}, cx)
        .await
        .unwrap();
    let tried = fixture.entry("tried", cx);
    assert!(!tried.is_temporary());
    assert_eq!(tried.configuration.value("command"), "build");

    let id = fixture.entry("my server", cx).id;
    fixture.apply(Change::Remove { id }, cx).await.unwrap();
    assert_eq!(
        fixture.text(".idea/runConfigurations/my_server.xml").await,
        None
    );
    assert_eq!(fixture.names(cx), ["Tomcat", "tried"]);
}

#[gpui::test]
async fn test_a_new_name_reaches_the_configurations_that_use_it(cx: &mut TestAppContext) {
    let (fixture, cx) = open(
        json!({ ".run": {
            "a.run.xml": project_file(&cargo("app", "")),
            "all.run.xml": project_file(&compound("all", &[("app", CARGO)])),
            "b.run.xml": project_file(&cargo("b", &before("app"))),
        } }),
        cx,
    )
    .await;
    fixture
        .edit("app", None, |app| app.name = "new".into(), cx)
        .await
        .unwrap();
    assert_eq!(
        fixture.entry("all", cx).configuration.members,
        [ConfigurationReference {
            type_id: CARGO.into(),
            name: "new".into(),
        }]
    );
    let plan = fixture.plan("b", Mode::Run, cx).unwrap();
    assert_eq!(plan.sequences[0].len(), 2);
}

#[gpui::test]
async fn test_a_new_configuration_goes_into_a_new_file(cx: &mut TestAppContext) {
    let (fixture, cx) = open(json!({}), cx).await;
    assert_eq!(fixture.selected(cx), None);
    let worktree_id = fixture
        .store
        .read_with(cx, |store, _| store.worktree_ids()[0]);
    for (storage, file) in [
        (Storage::Workspace, ".idea/workspace.xml"),
        (Storage::ProjectFolder, ".idea/runConfigurations/a__b.xml"),
        (Storage::RunFolder, ".run/a_ b.run.xml"),
    ] {
        let mut configuration = RunConfiguration::new(RunConfigurationKind::Npm, "a: b");
        configuration.set_value("scripts", "start");
        fixture
            .apply(
                Change::Add {
                    worktree_id,
                    configuration,
                    storage,
                    from_template: false,
                },
                cx,
            )
            .await
            .unwrap();
        let text = fixture.text(file).await.unwrap();
        assert!(text.contains("<script value=\"start\" />"), "{text}");
    }
    assert!(fixture.text(".idea/.gitignore").await.is_some());
    assert_eq!(fixture.names(cx).len(), 3);
}

fn started_from_the_gutter(number: usize, fixture: &Fixture, cx: &mut VisualTestContext) {
    let task = TaskTemplate {
        label: format!("test {number}"),
        command: "cargo".into(),
        args: vec!["test".into(), "--".into(), format!("test_{number}")],
        cwd: Some(path!("/project").into()),
        ..TaskTemplate::default()
    }
    .resolve_task("test", &TaskContext::default())
    .unwrap();
    fixture.workspace.update(cx, |_, cx| {
        cx.emit(workspace::Event::RunnableStarted(Box::new(task)));
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn test_the_gutter_makes_temporary_configurations(cx: &mut TestAppContext) {
    let (mut fixture, cx) = open(json!({ "a.rs": "" }), cx).await;
    for number in 1..=6 {
        started_from_the_gutter(number, &fixture, cx);
    }
    started_from_the_gutter(4, &fixture, cx);
    let expected = ["test 4", "test 6", "test 5", "test 3", "test 2"];
    assert_eq!(fixture.names(cx), expected);
    assert_eq!(fixture.selected(cx).as_deref(), Some("test 4"));
    assert_eq!(fixture.text(".idea/workspace.xml").await, None);

    fixture.store = cx.update(|_, cx| cx.new(|cx| RunStore::new(fixture.project.clone(), cx)));
    cx.run_until_parked();
    assert_eq!(fixture.names(cx), expected);
    assert_eq!(fixture.selected(cx).as_deref(), Some("test 4"));

    fixture
        .edit("test 4", Some(Storage::RunFolder), |_| {}, cx)
        .await
        .unwrap();
    let entry = fixture.entry("test 4", cx);
    assert!(!entry.is_temporary());
    assert_eq!(entry.configuration.value("command"), "test -- test_4");
    assert_eq!(
        entry.configuration.value("workingDirectory"),
        "$PROJECT_DIR$"
    );
    assert_eq!(fixture.names(cx).len(), 5);
    assert_eq!(fixture.selected(cx).as_deref(), Some("test 4"));
}

fn list(fixture: &Fixture, cx: &mut VisualTestContext) -> Entity<ConfigurationList> {
    fixture.workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<ConfigurationList>(cx)
            .expect("the list is open")
    })
}

#[gpui::test]
async fn test_the_list_runs_and_debugs_by_keyboard(cx: &mut TestAppContext) {
    let (fixture, cx) = open(json!({ ".idea": { "workspace.xml": WORKSPACE } }), cx).await;
    cx.simulate_keystrokes("alt-shift-f10");
    cx.run_until_parked();
    list(&fixture, cx).read_with(cx, |list, cx| {
        let delegate = &list.picker.read(cx).delegate;
        let rows = delegate
            .rows
            .iter()
            .map(|row| match row {
                Row::Header(title) => format!("[{title}]"),
                Row::Configuration { label, .. } => label.to_string(),
                Row::Problem(problem) => problem.to_string(),
                Row::CurrentFile => "current file".to_string(),
                Row::Edit => "edit".to_string(),
                Row::RunTask => "task".to_string(),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            rows,
            [
                "[Servers]",
                "serve",
                "[Other]",
                "Tomcat",
                "[Temporary]",
                "tried",
                "current file",
                "edit",
                "task",
            ]
        );
        assert_eq!(delegate.selected_index, 1);
    });

    // The type that Feather cannot run is passed over.
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert_eq!(fixture.terminals.running(), ["tried"]);
    assert_eq!(fixture.selected(cx).as_deref(), Some("tried"));

    cx.simulate_keystrokes("shift-f9");
    cx.run_until_parked();
    assert!(fixture.debuggers.0.borrow().is_empty());
    assert_eq!(fixture.notifications(cx), 1);

    cx.simulate_keystrokes("alt-shift-f10");
    cx.run_until_parked();
    cx.simulate_keystrokes("up ctrl-enter");
    cx.run_until_parked();
    assert_eq!(fixture.debuggers.0.borrow().len(), 1);
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    assert_eq!(fixture.terminals.running(), ["serve", "tried"]);
}

#[gpui::test]
async fn test_a_project_without_configurations_runs_the_open_file(cx: &mut TestAppContext) {
    let (fixture, cx) = open(
        json!({ "tools": { "build.py": "" }, "notes.md": "", "a.py": "" }),
        cx,
    )
    .await;
    cx.simulate_keystrokes("alt-shift-f10");
    cx.run_until_parked();
    list(&fixture, cx).read_with(cx, |list, cx| {
        assert_eq!(
            list.picker.read(cx).delegate.rows,
            [Row::CurrentFile, Row::Edit, Row::RunTask]
        );
    });
    cx.simulate_keystrokes("escape");

    // Without a file there is nothing to run, and with one that cannot run neither.
    for file in [None, Some("notes.md")] {
        if let Some(file) = file {
            open_file(file, &fixture, cx).await;
        }
        cx.simulate_keystrokes("shift-f10");
        cx.run_until_parked();
        assert!(fixture.terminals.running().is_empty());
        assert_eq!(fixture.notifications(cx), 1);
    }

    open_file("tools/build.py", &fixture, cx).await;
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    assert_eq!(fixture.terminals.running(), ["build.py"]);
    let task = fixture.terminals.finish("build.py", true, cx);
    assert_eq!(task.cwd.as_deref(), Some(path!("/project/tools").as_ref()));
    // It stays the current file that runs, and does not become the chosen configuration.
    assert!(
        fixture
            .store
            .read_with(cx, |store, _| store.has_chosen_current_file())
    );
    assert_eq!(fixture.names(cx), ["build.py"]);
    open_file("a.py", &fixture, cx).await;
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    assert_eq!(fixture.terminals.running(), ["a.py"]);
}

async fn open_file(path: &str, fixture: &Fixture, cx: &mut VisualTestContext) {
    fixture
        .workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_abs_path(
                Path::new(path!("/project")).join(path),
                workspace::OpenOptions::default(),
                window,
                cx,
            )
        })
        .await
        .expect("the file opens");
    cx.run_until_parked();
}

#[gpui::test]
async fn test_the_chord_runs_the_file_without_a_choice(cx: &mut TestAppContext) {
    let (fixture, cx) = open(
        json!({ ".idea": { "workspace.xml": WORKSPACE }, "a.py": "" }),
        cx,
    )
    .await;
    open_file("a.py", &fixture, cx).await;
    cx.simulate_keystrokes("ctrl-shift-f10");
    cx.run_until_parked();
    assert_eq!(fixture.terminals.running(), ["a.py"]);
    // As in JetBrains IDEs, what was run this way is what Shift+F10 runs next.
    assert_eq!(fixture.selected(cx).as_deref(), Some("a.py"));

    cx.dispatch_action(crate::ModifyContext);
    cx.run_until_parked();
    let name = dialog(&fixture, cx)
        .expect("the dialog is open")
        .read_with(cx, |dialog, cx| dialog.input("Name", cx))
        .expect("it shows the configuration");
    assert_eq!(name.read_with(cx, |name, cx| name.text(cx)), "a.py");
}

#[gpui::test]
async fn test_a_task_runs_before_the_launch(cx: &mut TestAppContext) {
    let step = "<option name=\"FeatherTask\" enabled=\"true\" task=\"generate\" />";
    let missing = "<option name=\"FeatherTask\" enabled=\"true\" task=\"nowhere\" />";
    let (fixture, cx) = open(
        json!({ ".run": { "a.run.xml": project_file(
            &[cargo("app", step), cargo("lost", missing)].join("\n")
        ) } }),
        cx,
    )
    .await;
    fixture.project.update(cx, |project, cx| {
        project.task_store().update(cx, |store, cx| {
            store.task_inventory().unwrap().update(cx, |inventory, _| {
                inventory
                    .update_file_based_tasks(
                        project::task_store::TaskSettingsLocation::Global(Path::new("tasks.json")),
                        Some(r#"[{ "label": "generate", "command": "make" }]"#),
                    )
                    .unwrap();
            });
        });
    });
    fixture.run("app", Mode::Run, cx);
    assert_eq!(fixture.terminals.running(), ["generate"]);
    fixture.terminals.finish("generate", true, cx);
    assert_eq!(fixture.terminals.running(), ["app"]);

    fixture.run("lost", Mode::Run, cx);
    assert_eq!(fixture.terminals.running(), ["app"]);
    assert_eq!(fixture.notifications(cx), 1);
}

fn dialog(
    fixture: &Fixture,
    cx: &mut VisualTestContext,
) -> Option<Entity<RunConfigurationsDialog>> {
    fixture.workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<RunConfigurationsDialog>(cx)
    })
}

/// Types into a field of the dialog as a user does.
fn type_into(label: &str, text: &str, fixture: &Fixture, cx: &mut VisualTestContext) {
    let dialog = dialog(fixture, cx).expect("the dialog is open");
    let editor = dialog
        .read_with(cx, |dialog, cx| dialog.input(label, cx))
        .expect("the dialog has the field");
    editor.update_in(cx, |editor, window, cx| {
        let focus_handle = editor.focus_handle(cx);
        window.focus(&focus_handle, cx);
        editor.select_all(&editor::actions::SelectAll, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input(text);
}

fn open_dialog(cx: &mut VisualTestContext) {
    cx.dispatch_action(EditConfigurations);
    cx.run_until_parked();
}

#[gpui::test]
async fn test_the_dialog_writes_only_what_was_changed(cx: &mut TestAppContext) {
    let (fixture, cx) = open(json!({ ".idea": { "workspace.xml": WORKSPACE } }), cx).await;
    open_dialog(cx);
    // The arrows move in the list. The last one is of a type that has no fields here.
    for (key, has_fields) in [("down", true), ("down", false), ("up", true), ("up", true)] {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        let field = dialog(&fixture, cx)
            .unwrap()
            .read_with(cx, |dialog, cx| dialog.input("Command", cx));
        assert_eq!(field.is_some(), has_fields);
    }
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    assert!(dialog(&fixture, cx).is_none());
    assert_eq!(
        fixture.text(".idea/workspace.xml").await.as_deref(),
        Some(WORKSPACE)
    );

    open_dialog(cx);
    type_into("Command", "run --bin other", &fixture, cx);
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    assert!(dialog(&fixture, cx).is_none());
    assert_eq!(
        fixture.text(".idea/workspace.xml").await.unwrap(),
        WORKSPACE.replace("run --bin serve", "run --bin other")
    );
}

#[gpui::test]
async fn test_the_dialog_fits_a_small_window(cx: &mut TestAppContext) {
    let (fixture, cx) = open(
        json!({ ".idea": { "runConfigurations": { "script.xml": project_file(SCRIPT) } } }),
        cx,
    )
    .await;
    let height = px(480.);
    cx.simulate_resize(size(px(900.), height));
    open_dialog(cx);
    for selector in [
        "run-configurations-buttons",
        "run-configuration-list-buttons",
    ] {
        let bounds = cx.debug_bounds(selector).expect("the buttons are drawn");
        assert!(bounds.bottom() <= height, "{selector} is at {bounds:?}");
    }

    let editor = dialog(&fixture, cx)
        .expect("the dialog is open")
        .read_with(cx, |dialog, cx| dialog.input("Script Text", cx))
        .expect("a script has a text");
    editor.read_with(cx, |editor, cx| {
        assert_eq!(editor.text(cx), "echo");
        let bounds = editor.last_bounds().expect("the field is drawn");
        assert!(bounds.size.width > px(200.), "the field is {bounds:?}");
    });
}

#[gpui::test]
async fn test_the_dialog_keeps_edits_while_the_file_changes(cx: &mut TestAppContext) {
    let (fixture, cx) = open(
        json!({ ".run": { "a.run.xml": project_file(&cargo("app", "")) } }),
        cx,
    )
    .await;
    open_dialog(cx);
    type_into("Command", "test", &fixture, cx);
    let changed = project_file(&cargo("app", "")).replace("value=\"run\"", "value=\"run\" x=\"1\"");
    let changed = changed.replace(
        "    <method",
        "    <option name=\"channel\" value=\"BETA\" />\n    <method",
    );
    fixture.write(".run/a.run.xml", &changed, cx).await;
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    assert_eq!(
        fixture.text(".run/a.run.xml").await.unwrap(),
        changed.replace("value=\"run\"", "value=\"test\"")
    );

    // Both changed the same field, so the dialog stays open and the file as it is.
    open_dialog(cx);
    type_into("Command", "bench", &fixture, cx);
    fixture.write(".run/a.run.xml", &changed, cx).await;
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    let dialog = dialog(&fixture, cx).expect("the dialog is still open");
    dialog.read_with(cx, |dialog, _| {
        assert!(dialog.error().unwrap().contains("Command"));
    });
    assert_eq!(
        fixture.text(".run/a.run.xml").await.as_deref(),
        Some(changed.as_str())
    );

    // Now the user has seen it.
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    assert_eq!(
        fixture.text(".run/a.run.xml").await.unwrap(),
        changed.replace("value=\"run\"", "value=\"bench\"")
    );
}

#[gpui::test]
async fn test_the_dialog_asks_before_it_drops_changes(cx: &mut TestAppContext) {
    let (fixture, cx) = open(json!({ ".idea": { "workspace.xml": WORKSPACE } }), cx).await;
    open_dialog(cx);
    // What is typed after the first question is a new change, so it is asked about again.
    for text in ["x", "y"] {
        type_into("Command", text, &fixture, cx);
        cx.dispatch_action(menu::Cancel);
        cx.run_until_parked();
        assert!(dialog(&fixture, cx).is_some());
    }
    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();
    assert!(dialog(&fixture, cx).is_none());
    assert_eq!(
        fixture.text(".idea/workspace.xml").await.as_deref(),
        Some(WORKSPACE)
    );
}

#[gpui::test]
async fn test_a_temporary_configuration_is_saved_from_the_dialog(cx: &mut TestAppContext) {
    let (fixture, cx) = open(json!({ "a.rs": "" }), cx).await;
    started_from_the_gutter(1, &fixture, cx);
    open_dialog(cx);
    dialog(&fixture, cx).unwrap().update(cx, |dialog, cx| {
        dialog.set_storage(Storage::ProjectFolder, cx)
    });
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    assert!(
        fixture
            .text(".idea/runConfigurations/test_1.xml")
            .await
            .is_some()
    );
    assert!(!fixture.entry("test 1", cx).is_temporary());
}

#[gpui::test]
async fn test_the_dialog_groups_by_type_and_folder(cx: &mut TestAppContext) {
    let (fixture, cx) = open(
        json!({
            ".idea": { "workspace.xml": WORKSPACE },
            ".run": { "a.run.xml": project_file(&format!("{}\n{SCRIPT}", cargo("build", ""))) },
        }),
        cx,
    )
    .await;
    open_dialog(cx);
    let dialog = dialog(&fixture, cx).expect("the dialog is open");
    assert_eq!(
        dialog.read_with(cx, |dialog, cx| dialog.row_labels(cx)),
        [
            "[Cargo]",
            " [Servers]",
            "  serve",
            " build",
            " tried",
            "[Shell Script]",
            " script",
            "[com.example.Tomcat]",
            " Tomcat",
        ]
    );

    dialog.update_in(cx, |dialog, window, cx| {
        dialog.move_into_new_folder(window, cx)
    });
    cx.run_until_parked();
    type_into("Folder", "Web", &fixture, cx);
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    assert_eq!(
        fixture.text(".idea/workspace.xml").await.unwrap(),
        WORKSPACE.replace("folderName=\"Servers\"", "folderName=\"Web\"")
    );
}

#[gpui::test]
async fn test_a_copy_keeps_what_feather_does_not_know(cx: &mut TestAppContext) {
    let unknown = "<option name=\"ToolBeforeRunTask\" enabled=\"true\" actionId='X' />";
    let (fixture, cx) = open(
        json!({ ".run": { "a.run.xml": project_file(&cargo("app", unknown)) } }),
        cx,
    )
    .await;
    let before = fixture.text(".run/a.run.xml").await;
    open_dialog(cx);
    dialog(&fixture, cx)
        .expect("the dialog is open")
        .update_in(cx, |dialog, window, cx| dialog.copy_shown(window, cx));
    cx.run_until_parked();
    type_into("Command", "test", &fixture, cx);
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    assert_eq!(fixture.text(".run/a.run.xml").await, before);
    let copy = fixture
        .text(".run/app (1).run.xml")
        .await
        .expect("the copy has a file of its own");
    assert!(copy.contains(unknown), "{copy}");
    assert!(copy.contains("name=\"app (1)\"") && copy.contains("value=\"test\""));
}

#[gpui::test]
async fn test_a_cancelled_copy_and_template_change_nothing(cx: &mut TestAppContext) {
    let (fixture, cx) = open(json!({ ".idea": { "workspace.xml": WORKSPACE } }), cx).await;
    open_dialog(cx);
    dialog(&fixture, cx)
        .expect("the dialog is open")
        .update_in(cx, |dialog, window, cx| {
            dialog.copy_shown(window, cx);
            dialog.show_template(RunConfigurationKind::Cargo, window, cx);
        });
    cx.run_until_parked();
    type_into("Command", "test", &fixture, cx);
    for _ in 0..2 {
        cx.dispatch_action(menu::Cancel);
        cx.run_until_parked();
    }
    assert!(dialog(&fixture, cx).is_none());
    assert_eq!(
        fixture.text(".idea/workspace.xml").await.as_deref(),
        Some(WORKSPACE)
    );
}

#[gpui::test]
async fn test_new_configurations_start_with_the_template(cx: &mut TestAppContext) {
    let (fixture, cx) = open(json!({ ".idea": { "workspace.xml": WORKSPACE } }), cx).await;
    open_dialog(cx);
    dialog(&fixture, cx)
        .expect("the dialog is open")
        .update_in(cx, |dialog, window, cx| {
            dialog.show_template(RunConfigurationKind::Cargo, window, cx)
        });
    cx.run_until_parked();
    type_into("Command", "clippy", &fixture, cx);
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    let text = fixture.text(".idea/workspace.xml").await.unwrap();
    assert!(text.contains("default=\"true\""), "{text}");
    assert!(text.contains("<deployment><artifact  name = \"a\"/></deployment>"));
    assert_eq!(fixture.names(cx), ["serve", "Tomcat", "tried"]);

    open_dialog(cx);
    let dialog = dialog(&fixture, cx).expect("the dialog is open");
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.add_of_kind(RunConfigurationKind::Cargo, window, cx)
    });
    let command = dialog
        .read_with(cx, |dialog, cx| dialog.input("Command", cx))
        .expect("a Cargo configuration has a command");
    assert_eq!(
        command.read_with(cx, |command, cx| command.text(cx)),
        "clippy"
    );
}

#[gpui::test]
async fn test_the_dialog_changes_the_steps_and_runs(cx: &mut TestAppContext) {
    let (fixture, cx) = open(
        json!({ ".run": { "a.run.xml": project_file(
            &[cargo("app", ""), cargo("prepare", "")].join("\n")
        ) } }),
        cx,
    )
    .await;
    open_dialog(cx);
    dialog(&fixture, cx)
        .expect("the dialog is open")
        .update_in(cx, |dialog, window, cx| {
            dialog.change_steps(
                |steps| {
                    steps.push(BeforeLaunchStep::RunConfiguration(ConfigurationReference {
                        type_id: CARGO.into(),
                        name: "prepare".into(),
                    }))
                },
                cx,
            );
            dialog.save_and_run(window, cx);
        });
    cx.run_until_parked();
    assert!(dialog(&fixture, cx).is_none());
    assert!(
        fixture
            .text(".run/a.run.xml")
            .await
            .unwrap()
            .contains("run_configuration_name=\"prepare\"")
    );
    assert_eq!(fixture.terminals.running(), ["prepare"]);
    fixture.terminals.finish("prepare", true, cx);
    assert_eq!(fixture.terminals.running(), ["app"]);
}

#[gpui::test]
async fn test_modify_options_adds_and_asks_before_it_drops(cx: &mut TestAppContext) {
    let (fixture, cx) = open(json!({ ".idea": { "workspace.xml": WORKSPACE } }), cx).await;
    open_dialog(cx);
    let dialog = dialog(&fixture, cx).expect("the dialog is open");
    let options = |cx: &mut VisualTestContext| {
        dialog.read_with(cx, |dialog, _| {
            dialog
                .options()
                .into_iter()
                .filter(|(_, is_checked)| *is_checked)
                .map(|(label, _)| label)
                .collect::<Vec<_>>()
        })
    };
    let choose = |label: &str, cx: &mut VisualTestContext| {
        dialog.update_in(cx, |dialog, window, cx| {
            dialog.choose_option(label, window, cx)
        });
        cx.run_until_parked();
    };
    assert_eq!(
        options(cx),
        [
            "Environment variables",
            "Open run/debug tool window when started"
        ]
    );
    choose("Channel", cx);
    choose("Allow multiple instances", cx);
    choose("Open run/debug tool window when started", cx);
    assert_eq!(
        options(cx),
        [
            "Channel",
            "Environment variables",
            "Allow multiple instances"
        ]
    );

    // Variables are work of the user.
    choose("Environment variables", cx);
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(options(cx).contains(&"Environment variables"));
    choose("Environment variables", cx);
    cx.simulate_prompt_answer("Remove");
    cx.run_until_parked();
    assert!(!options(cx).contains(&"Environment variables"));
    // Nothing is written yet.
    assert_eq!(
        fixture.text(".idea/workspace.xml").await.as_deref(),
        Some(WORKSPACE)
    );

    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    let text = fixture.text(".idea/workspace.xml").await.unwrap();
    assert!(text.contains("singleton=\"false\""), "{text}");
    assert!(
        text.contains("activateToolWindowBeforeRun=\"false\""),
        "{text}"
    );
    assert!(!text.contains("s3cret"), "{text}");
    assert!(text.contains("<deployment><artifact  name = \"a\"/></deployment>"));
}

#[gpui::test]
async fn test_a_configuration_from_a_template_keeps_the_unknown(cx: &mut TestAppContext) {
    let unknown = "<option name=\"ToolBeforeRunTask\" enabled=\"true\" actionId=\"X\" />";
    let workspace = WORKSPACE.replace(
        "  <component name=\"RunManager\" selected=\"Cargo.serve\">\n",
        &format!(
            "  <component name=\"RunManager\" selected=\"Cargo.serve\">\n    <configuration \
             default=\"true\" type=\"CargoCommandRunConfiguration\" factoryName=\"Cargo Command\">\n\
             \x20     <later />\n      <method v=\"2\">{unknown}</method>\n    </configuration>\n"
        ),
    );
    let (fixture, cx) = open(json!({ ".idea": { "workspace.xml": workspace } }), cx).await;
    open_dialog(cx);
    dialog(&fixture, cx)
        .expect("the dialog is open")
        .update_in(cx, |dialog, window, cx| {
            dialog.add_of_kind(RunConfigurationKind::Cargo, window, cx)
        });
    cx.run_until_parked();
    type_into("Name", "fresh", &fixture, cx);
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    let text = fixture.text(".idea/workspace.xml").await.unwrap();
    let added = text
        .get(text.find("name=\"fresh\"").expect("it was added")..)
        .expect("it was added");
    assert!(
        added.contains("<later />") && added.contains(unknown),
        "{added}"
    );
}

/// The editor inside a field, which the dialog only knows as a text field.
pub(crate) fn editor_of(input: &ui_input::InputField) -> Option<Entity<Editor>> {
    input
        .editor()
        .as_any()
        .downcast_ref::<Entity<Editor>>()
        .cloned()
}

#[gpui::test]
async fn run_and_debug_in_a_side_window_are_about_its_file(cx: &mut TestAppContext) {
    let (fixture, cx) = open(
        json!({ "main.js": "main();\n", "side.js": "side();\n" }),
        cx,
    )
    .await;
    let main_window = cx
        .update(|window, _| window.window_handle())
        .downcast::<MultiWorkspace>()
        .unwrap();
    let (side_window, side) = workspace::feather_side_windows::open_for_test(main_window, cx);
    for (window, workspace, file) in [
        (main_window, &fixture.workspace, path!("/project/main.js")),
        (side_window, &side, path!("/project/side.js")),
    ] {
        let opened = gpui::AnyWindowHandle::from(window)
            .update(cx, |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.open_abs_path(file.into(), Default::default(), window, cx)
                })
            })
            .unwrap();
        opened.await.unwrap();
    }
    let mut side_cx = VisualTestContext::from_window(side_window.into(), cx);
    side_cx.dispatch_action(crate::RunContext);
    side_cx.run_until_parked();
    let task = fixture.terminals.finish("side.js", true, cx);
    assert_eq!(task.label, "side.js");

    side_cx.dispatch_action(crate::DebugContext);
    side_cx.run_until_parked();
    let debugged = fixture.debuggers.0.borrow();
    assert_eq!(debugged.len(), 1);
    assert!(debugged[0].0.config.to_string().contains("side.js"));
}
