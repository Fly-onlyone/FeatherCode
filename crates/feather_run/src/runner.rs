//! Starts run configurations: what has to run before, what runs together, and what the terminal or
//! the debugger gets.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use collections::HashMap;
use feather_idea::run_configuration::{BeforeLaunchStep, RunConfiguration, RunConfigurationKind};
use fs::Fs;
use futures::channel::oneshot;
#[cfg(windows)]
use gpui::AppContext as _;
use gpui::{
    App, AsyncWindowContext, Context, Entity, Global, SharedString, Task as GpuiTask, TaskExt as _,
    WeakEntity, Window,
};
use language::LanguageName;
use project::{
    Project, ProjectPath, TaskSourceKind, WorktreeId,
    idea::{FolderKind, IdeaModels},
    trusted_worktrees::TrustedWorktrees,
};
use task::{ShellKind, TaskContext, TaskTemplate};
use util::{paths::home_dir, rel_path::RelPath};
use workspace::{Toast, Workspace, notifications::NotificationId, tasks::ScheduledTaskResult};

use crate::{
    launch::{
        self, Command, LaunchContext, commands, debug_adapter, debug_launch, environment_files,
        go_test_file, go_test_names, needs_open_file, task_template,
    },
    store::{ConfigurationId, Entry, RunStore, type_name},
};

const TASK_SOURCE: &str = "run configuration";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Run,
    Debug,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Configuration(ConfigurationStep),
    /// A task of the project or of the user, which has to run before.
    Task {
        worktree_id: WorktreeId,
        label: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConfigurationStep {
    pub id: ConfigurationId,
    pub label: String,
    pub configuration: RunConfiguration,
    pub mode: Mode,
}

impl Step {
    pub fn label(&self) -> &str {
        match self {
            Self::Configuration(step) => &step.label,
            Self::Task { label, .. } => label,
        }
    }

    fn id(&self) -> Option<&ConfigurationId> {
        match self {
            Self::Configuration(step) => Some(&step.id),
            Self::Task { .. } => None,
        }
    }
}

/// What starts when a configuration starts.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// They run at the same time. The steps of each run one after the other, as long as they succeed.
    pub sequences: Vec<Vec<Step>>,
    /// What the user has to know, as sentences.
    pub notices: Vec<String>,
}

struct Planner<'a> {
    store: &'a RunStore,
    notices: Vec<String>,
    /// The configurations that lead to the current one.
    path: Vec<ConfigurationId>,
}

pub(crate) fn plan(store: &RunStore, id: &ConfigurationId, mode: Mode) -> Result<Plan> {
    let entry = store
        .entry(id)
        .with_context(|| format!("The run configuration “{}” is gone.", id.reference.name))?;
    let mut planner = Planner {
        store,
        notices: Vec::new(),
        path: Vec::new(),
    };
    let mut sequences: Vec<Vec<Step>> = Vec::new();
    // Two compounds can hold the same configuration, which would otherwise stop its own first run.
    for sequence in planner.sequences(entry, mode)? {
        let is_known = sequences
            .iter()
            .any(|other| other.last().map(Step::id) == sequence.last().map(Step::id));
        if !is_known {
            sequences.push(sequence);
        }
    }
    Ok(Plan {
        sequences,
        notices: planner.notices,
    })
}

impl Planner<'_> {
    fn sequences(&mut self, entry: &Entry, mode: Mode) -> Result<Vec<Vec<Step>>> {
        let label = self.store.label(entry);
        let configuration = &entry.configuration;
        if self.path.contains(&entry.id) {
            self.notices.push(format!(
                "“{label}” starts itself. It was started only once."
            ));
            return Ok(Vec::new());
        }
        let Some(kind) = configuration.kind else {
            bail!(
                "Feather cannot run “{label}”, because it does not know the type “{}”.",
                type_name(configuration)
            );
        };
        if let Some(obstacle) = configuration.obstacle {
            bail!("Feather cannot run “{label}”. {obstacle}");
        }
        self.path.push(entry.id.clone());
        let sequences = if kind == RunConfigurationKind::Compound {
            self.members(entry, &label, mode)
        } else {
            self.sequence(entry, kind, label, mode)
                .map(|sequence| vec![sequence])
        };
        self.path.pop();
        sequences
    }

    fn members(&mut self, entry: &Entry, label: &str, mode: Mode) -> Result<Vec<Vec<Step>>> {
        let mut sequences = Vec::new();
        for member in &entry.configuration.members {
            let Some(member_entry) = self.store.referenced(entry.id.worktree_id, member) else {
                self.notices.push(format!(
                    "“{label}” names “{}”, which does not exist.",
                    member.name
                ));
                continue;
            };
            match self.sequences(member_entry, mode) {
                Ok(started) => sequences.extend(started),
                Err(error) => self.notices.push(error.to_string()),
            }
        }
        // A compound that is a part of itself gives nothing the second time.
        if sequences.is_empty() && self.path.len() == 1 {
            let mut reasons = std::mem::take(&mut self.notices);
            reasons.insert(0, format!("“{label}” holds nothing that can start."));
            bail!(reasons.join(" "));
        }
        Ok(sequences)
    }

    fn sequence(
        &mut self,
        entry: &Entry,
        kind: RunConfigurationKind,
        label: String,
        mut mode: Mode,
    ) -> Result<Vec<Step>> {
        if mode == Mode::Debug && debug_adapter(kind).is_none() {
            let message = format!(
                "Feather has no debugger for the type “{}” of “{label}”.",
                kind.display_name()
            );
            // As a part of a compound it still has to run.
            ensure!(self.path.len() > 1, message);
            self.notices
                .push(format!("{message} It was started without one."));
            mode = Mode::Run;
        }
        let mut sequence = Vec::new();
        for step in &entry.configuration.before_launch {
            match step {
                BeforeLaunchStep::RunConfiguration(reference) => {
                    let before = self
                        .store
                        .referenced(entry.id.worktree_id, reference)
                        .with_context(|| {
                            format!(
                                "“{}” has to run before “{label}”, but it does not exist.",
                                reference.name
                            )
                        })?;
                    let steps = self.sequences(before, Mode::Run)?;
                    sequence.extend(steps.into_iter().flatten());
                }
                BeforeLaunchStep::Task(label) => sequence.push(Step::Task {
                    worktree_id: entry.id.worktree_id,
                    label: label.clone(),
                }),
                BeforeLaunchStep::DoneByTool => {}
                BeforeLaunchStep::Unknown(step) => self.notices.push(format!(
                    "“{label}” was started without its step “{}” before the launch, which Feather \
                     cannot do.",
                    step.name
                )),
            }
        }
        if mode == Mode::Debug && !entry.configuration.environment.inherits {
            self.notices.push(format!(
                "The debugger gives “{label}” the environment variables of the system as well."
            ));
        }
        sequence.push(Step::Configuration(ConfigurationStep {
            id: entry.id.clone(),
            label,
            configuration: entry.configuration.clone(),
            mode,
        }));
        Ok(sequence)
    }
}

/// Whether the user trusts the folder. Asking shows the question, so this is only for a launch.
fn is_trusted(
    project: &Entity<Project>,
    worktree_id: WorktreeId,
    cx: &mut Context<Workspace>,
) -> bool {
    let worktree_store = project.read(cx).worktree_store();
    match TrustedWorktrees::try_get_global(cx) {
        Some(trusted_worktrees) => trusted_worktrees.update(cx, |trusted_worktrees, cx| {
            trusted_worktrees.can_trust(&worktree_store, worktree_id, cx)
        }),
        None => true,
    }
}

struct RunNotice;

pub(crate) fn show_notice(
    workspace: &mut Workspace,
    message: impl Into<String>,
    cx: &mut Context<Workspace>,
) {
    let message: String = message.into();
    workspace.show_toast(
        Toast::new(NotificationId::unique::<RunNotice>(), message),
        cx,
    );
}

pub fn run(
    workspace: &mut Workspace,
    store: &Entity<RunStore>,
    id: &ConfigurationId,
    mode: Mode,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    if !is_trusted(&project, id.worktree_id, cx) {
        show_notice(
            workspace,
            "This project is not trusted, so Feather starts nothing in it. Trust it first.",
            cx,
        );
        return;
    }
    let plan = match plan(store.read(cx), id, mode) {
        Ok(plan) => plan,
        Err(error) => {
            show_notice(workspace, error.to_string(), cx);
            return;
        }
    };
    if !plan.notices.is_empty() {
        show_notice(workspace, plan.notices.join("\n"), cx);
    }
    for sequence in plan.sequences {
        cx.spawn_in(window, async move |workspace, cx| {
            if let Err(error) = run_sequence(&workspace, sequence, cx).await {
                workspace.update(cx, |workspace, cx| {
                    show_notice(workspace, format!("{error:#}"), cx);
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }
}

async fn run_sequence(
    workspace: &WeakEntity<Workspace>,
    steps: Vec<Step>,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let last_label = steps
        .last()
        .map(|step| step.label().to_string())
        .unwrap_or_default();
    let count = steps.len();
    for (index, step) in steps.into_iter().enumerate() {
        let is_last = index + 1 == count;
        let succeeded = match &step {
            Step::Configuration(step) => start(workspace, step, is_last, cx).await,
            Step::Task { worktree_id, label } => run_task(workspace, *worktree_id, label, cx).await,
        }
        .map_err(|error| anyhow!("“{}” did not start. {error:#}", step.label()))?;
        if !succeeded && !is_last {
            bail!(
                "“{}” did not succeed, so “{last_label}” was not started.",
                step.label()
            );
        }
    }
    Ok(())
}

/// Runs a task by its label and waits for its end.
async fn run_task(
    workspace: &WeakEntity<Workspace>,
    worktree_id: WorktreeId,
    label: &str,
    cx: &mut AsyncWindowContext,
) -> Result<bool> {
    let contexts = workspace
        .update_in(cx, |workspace, window, cx| {
            tasks_ui::task_contexts(workspace, window, cx)
        })?
        .await;
    let tasks = workspace
        .update(cx, |workspace, cx| {
            named_tasks(workspace.project(), worktree_id, cx)
        })?
        .await;
    let (source, template) = tasks
        .into_iter()
        .find(|(_, template)| template.label == label)
        .context("There is no task with this label.")?;
    let default_context = TaskContext::default();
    let context = contexts
        .context_for_task(&source, &template)
        .unwrap_or(&default_context);
    let task = template
        .resolve_task(&source.to_id_base(), context)
        .context("Its variables have no values here.")?;
    let (sender, receiver) = oneshot::channel();
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.schedule_resolved_task_with_completion(
            source,
            task,
            false,
            move |result, _| {
                sender.send(result).ok();
            },
            window,
            cx,
        );
    })?;
    Ok(receiver.await == Ok(ScheduledTaskResult::Success))
}

/// The tasks of the project and of the user, without those that a language brings.
pub(crate) fn named_tasks(
    project: &Entity<Project>,
    worktree_id: WorktreeId,
    cx: &App,
) -> GpuiTask<Vec<(TaskSourceKind, TaskTemplate)>> {
    let Some(inventory) = project
        .read(cx)
        .task_store()
        .read(cx)
        .task_inventory()
        .cloned()
    else {
        return GpuiTask::ready(Vec::new());
    };
    inventory
        .read(cx)
        .list_tasks(None, None, Some(worktree_id), cx)
}

/// Starts one configuration, and waits for its end unless it is the last one. Returns whether the
/// next one may start.
async fn start(
    workspace: &WeakEntity<Workspace>,
    step: &ConfigurationStep,
    is_last: bool,
    cx: &mut AsyncWindowContext,
) -> Result<bool> {
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone())?;
    let fs = project.read_with(cx, |project, _| project.fs().clone());
    let context = launch_context(workspace, &project, fs.as_ref(), step, cx).await?;
    let (first, debugging) = match step.mode {
        Mode::Run => (commands(&step.configuration, &context)?, None),
        Mode::Debug => {
            let mut launch = debug_launch(&step.label, &step.configuration, &context)?;
            (std::mem::take(&mut launch.first), Some(launch))
        }
    };

    let count = first.len();
    for (index, command) in first.iter().enumerate() {
        check_files(fs.as_ref(), &command.directory, &command.files).await?;
        let template = task_template(&step.label, command, &step.configuration, &context)?;
        let result = schedule(workspace, step.id.worktree_id, &template, command, cx)?;
        if is_last && debugging.is_none() && index + 1 == count {
            return Ok(true);
        }
        // The terminal has shown how the command failed.
        if result.await != Ok(ScheduledTaskResult::Success) {
            return Ok(false);
        }
    }
    if let Some(launch) = debugging {
        check_files(fs.as_ref(), &launch.directory, &launch.files).await?;
        let task_context = TaskContext {
            cwd: Some(PathBuf::from(&launch.directory)),
            ..TaskContext::default()
        };
        workspace.update_in(cx, |workspace, window, cx| {
            // The Debug window runs the configuration again, with what comes before it.
            cx.default_global::<DebuggedConfigurations>()
                .0
                .insert(launch.scenario.label.clone(), step.id.clone());
            workspace.start_debug_session(
                launch.scenario,
                task_context.into(),
                None,
                Some(step.id.worktree_id),
                window,
                cx,
            );
        })?;
    }
    Ok(true)
}

fn schedule(
    workspace: &WeakEntity<Workspace>,
    worktree_id: WorktreeId,
    template: &TaskTemplate,
    command: &Command,
    cx: &mut AsyncWindowContext,
) -> Result<oneshot::Receiver<ScheduledTaskResult>> {
    let context = TaskContext {
        cwd: Some(PathBuf::from(&command.directory)),
        ..TaskContext::default()
    };
    let source = TaskSourceKind::Worktree {
        id: worktree_id,
        directory_in_worktree: RelPath::empty_arc(),
        id_base: TASK_SOURCE.into(),
    };
    let task = template
        .resolve_task(&source.to_id_base(), &context)
        .context("Its name or its command is empty.")?;
    let (sender, receiver) = oneshot::channel();
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.schedule_resolved_task_with_completion(
            source,
            task,
            false,
            move |result, _| {
                // Nobody waits for the last command.
                sender.send(result).ok();
            },
            window,
            cx,
        );
    })?;
    Ok(receiver)
}

async fn check_files(fs: &dyn Fs, directory: &str, files: &[String]) -> Result<()> {
    ensure!(
        fs.is_dir(Path::new(directory)).await,
        "The working directory {directory} does not exist."
    );
    for file in files {
        ensure!(
            fs.metadata(Path::new(file)).await?.is_some(),
            "{file} does not exist."
        );
    }
    Ok(())
}

async fn launch_context(
    workspace: &WeakEntity<Workspace>,
    project: &Entity<Project>,
    fs: &dyn Fs,
    step: &ConfigurationStep,
    cx: &mut AsyncWindowContext,
) -> Result<LaunchContext> {
    let configuration = &step.configuration;
    let root = project
        .read_with(cx, |project, cx| {
            project
                .worktree_for_id(step.id.worktree_id, cx)
                .map(|worktree| worktree.read(cx).abs_path())
        })
        .context("The project folder is closed.")?;
    let mut context = LaunchContext {
        project_directory: root.to_string_lossy().into_owned(),
        user_home: home_dir().to_string_lossy().into_owned(),
        is_windows: cfg!(windows),
        shell: ShellKind::system(),
        ..LaunchContext::default()
    };
    if needs_open_file(configuration) {
        let contexts = workspace.update_in(cx, |workspace, window, cx| {
            tasks_ui::task_contexts(workspace, window, cx)
        })?;
        if let Some((_, _, active)) = contexts.await.active_item_context {
            context.file_variables = active.task_variables;
        }
    }
    match configuration.kind {
        Some(RunConfigurationKind::Python) => {
            add_python(&mut context, project, step.id.worktree_id, &root, cx).await?;
            for file in environment_files(configuration, &context)? {
                let text = fs
                    .load(Path::new(&file))
                    .await
                    .with_context(|| format!("{file} cannot be read."))?;
                for variable in dotenvy::from_read_iter(text.as_bytes()) {
                    // The reader's own message quotes the line, which can hold a secret.
                    let variable = variable.map_err(|_| {
                        anyhow!("{file} has a line that is not of the form NAME=value.")
                    })?;
                    context.environment_files.push(variable);
                }
            }
        }
        Some(RunConfigurationKind::GoTest) => {
            if let Some(file) = go_test_file(configuration, &context)? {
                let text = fs
                    .load(Path::new(&file))
                    .await
                    .with_context(|| format!("{file} cannot be read."))?;
                context.go_tests = go_test_names(&text, configuration.value("framework"));
            }
        }
        #[cfg(windows)]
        Some(RunConfigurationKind::Shell) => {
            context.bash = cx
                .background_spawn(async { util::shell::get_windows_bash() })
                .await
                .map(|(bash, _)| bash);
        }
        _ => {}
    }
    Ok(context)
}

async fn add_python(
    context: &mut LaunchContext,
    project: &Entity<Project>,
    worktree_id: WorktreeId,
    root: &Path,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let (interpreter, folders, toolchain) = cx.update(|_, cx| {
        let interpreter = IdeaModels::trusted_interpreter(worktree_id, cx);
        let model = IdeaModels::model(worktree_id, cx);
        let folders = |kinds: &[FolderKind]| {
            model
                .iter()
                .flat_map(|model| {
                    kinds
                        .iter()
                        .flat_map(move |kind| model.folders.of_kind(*kind))
                })
                .map(|folder| {
                    root.join(folder.as_std_path())
                        .to_string_lossy()
                        .into_owned()
                })
                .collect::<Vec<_>>()
        };
        let folders = (
            folders(&[FolderKind::ContentRoot]),
            folders(&[FolderKind::Source, FolderKind::Test]),
        );
        let toolchain = project.read(cx).active_toolchain(
            ProjectPath {
                worktree_id,
                path: RelPath::empty_arc(),
            },
            LanguageName::new_static("Python"),
            cx,
        );
        (interpreter, folders, toolchain)
    })?;
    (context.content_roots, context.source_roots) = folders;
    if context.content_roots.is_empty() {
        context.content_roots = vec![context.project_directory.clone()];
    }
    context.python = match interpreter {
        Some(interpreter) => Some(interpreter.to_string_lossy().into_owned()),
        None => toolchain.await.map(|toolchain| toolchain.path.to_string()),
    };
    context.inherited_python_path = std::env::var("PYTHONPATH").ok();
    Ok(())
}

/// The configurations that were debugged, by the name of their session.
#[derive(Default)]
struct DebuggedConfigurations(HashMap<SharedString, ConfigurationId>);

impl Global for DebuggedConfigurations {}

fn debugged_configuration(label: &str, cx: &App) -> Option<ConfigurationId> {
    cx.try_global::<DebuggedConfigurations>()?
        .0
        .get(label)
        .cloned()
}

/// Whether a session of this name was started from a run configuration.
pub fn was_debugged(label: &str, cx: &App) -> bool {
    debugged_configuration(label, cx).is_some()
}

/// Debugs the configuration of a session again, with its steps before the launch.
pub fn debug_again(
    workspace: &mut Workspace,
    label: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(id) = debugged_configuration(label, cx) else {
        return;
    };
    let store = RunStore::of_project(workspace.project(), cx);
    run(workspace, &store, &id, Mode::Debug, window, cx);
}

/// Remembers a task that was started from the gutter of an editor.
pub(crate) fn remember_task(
    store: &mut RunStore,
    task: &task::ResolvedTask,
    cx: &mut Context<RunStore>,
) {
    if let Some((worktree_id, configuration)) = configuration_of_runnable(store, task) {
        store.add_temporary(worktree_id, configuration, cx);
    }
}

/// The configuration that a task of the gutter becomes, and the folder that it belongs to.
pub(crate) fn configuration_of_runnable(
    store: &RunStore,
    task: &task::ResolvedTask,
) -> Option<(WorktreeId, RunConfiguration)> {
    let directory = task.resolved.cwd.as_deref();
    let worktree_ids = store.worktree_ids();
    let root = worktree_ids
        .iter()
        .filter_map(|id| Some((*id, store.root_path(*id)?)))
        .filter(|(_, root)| directory.is_some_and(|directory| directory.starts_with(root)))
        .max_by_key(|(_, root)| root.components().count())
        .or_else(|| {
            let id = *worktree_ids.first()?;
            Some((id, store.root_path(id)?))
        });
    let (worktree_id, root) = root?;
    let configuration = launch::configuration_of_task(
        task,
        &root.to_string_lossy(),
        &home_dir().to_string_lossy(),
    )?;
    Some((worktree_id, configuration))
}

/// Whether a run was started from a run configuration.
pub fn is_configuration_task(id: &task::TaskId) -> bool {
    id.0.starts_with(TASK_SOURCE)
}
