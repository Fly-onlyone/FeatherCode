//! New Project: templates that need only the programs on this computer. The commands that will
//! run are shown, and a folder that holds files is not written into without a question.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use fs::Fs;
use futures::{FutureExt as _, StreamExt as _, future::BoxFuture};
use gpui::{
    DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Global, PathPromptOptions,
    PromptLevel, Subscription, Task, WeakEntity,
};
use ui::{SwitchField, TintColor, ToggleState, prelude::*};
use ui_input::{ErasedEditorEvent, InputField};
use util::ResultExt as _;
use workspace::{
    DismissDecision, ModalView, OpenMode, Workspace, notifications::DetachAndPromptErr as _,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectTemplate {
    Empty,
    Rust,
    Python,
    Node,
    Go,
    Shell,
}

impl ProjectTemplate {
    const ALL: [Self; 6] = [
        Self::Empty,
        Self::Rust,
        Self::Python,
        Self::Node,
        Self::Go,
        Self::Shell,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Empty => "Empty",
            Self::Rust => "Rust",
            Self::Python => "Python",
            Self::Node => "Node.js",
            Self::Go => "Go",
            Self::Shell => "Shell",
        }
    }

    /// A file that the command of this template would change when it is there already.
    fn file_it_must_not_find(self) -> Option<&'static str> {
        match self {
            Self::Rust => Some("Cargo.toml"),
            Self::Node => Some("package.json"),
            Self::Go => Some("go.mod"),
            Self::Empty | Self::Python | Self::Shell => None,
        }
    }

    /// The files that the template writes itself, each only where none is.
    fn files(self) -> &'static [(&'static str, &'static str)] {
        match self {
            // `cargo` writes the files of a Rust project.
            Self::Empty | Self::Rust => &[],
            Self::Python => &[
                (
                    "main.py",
                    "def main() -> None:\n    print(\"Hello\")\n\n\nif __name__ == \"__main__\":\n    main()\n",
                ),
                (".gitignore", ".venv/\n__pycache__/\n"),
            ],
            Self::Node => &[
                ("index.js", "console.log(\"Hello\");\n"),
                (".gitignore", "node_modules/\n"),
            ],
            Self::Go => &[(
                "main.go",
                "package main\n\nimport \"fmt\"\n\nfunc main() {\n\tfmt.Println(\"Hello\")\n}\n",
            )],
            Self::Shell => &[("main.sh", "#!/bin/sh\nset -eu\n\necho \"Hello\"\n")],
        }
    }
}

/// One program that New Project runs, with what it is given and where.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectCommand {
    pub program: &'static str,
    pub arguments: Vec<String>,
    pub directory: PathBuf,
}

impl ProjectCommand {
    fn shown(&self) -> String {
        let mut line = self.program.to_string();
        for argument in &self.arguments {
            line.push(' ');
            line.push_str(argument);
        }
        line
    }
}

/// Runs a command, and says in a sentence what went wrong.
pub type ProjectRunner =
    Arc<dyn Fn(ProjectCommand) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

/// Takes the place of running programs, for tests.
struct RunnerOverride(ProjectRunner);

impl Global for RunnerOverride {}

async fn run_command(command: ProjectCommand) -> Result<(), String> {
    let program = which::which(command.program).map_err(|_| {
        format!(
            "\u{201c}{}\u{201d} is not on the PATH. Install it, then try again.",
            command.program
        )
    })?;
    let output = util::command::new_command(program)
        .args(&command.arguments)
        .current_dir(&command.directory)
        // Nothing here may wait for an answer that nobody can give.
        .stdin(util::command::Stdio::null())
        .output()
        .await
        .map_err(|error| format!("\u{201c}{}\u{201d} did not start: {error}", command.program))?;
    if output.status.success() {
        return Ok(());
    }
    let mut said = String::from_utf8_lossy(&output.stderr).into_owned();
    if said.trim().is_empty() {
        said = String::from_utf8_lossy(&output.stdout).into_owned();
    }
    Err(format!("{} failed.\n{}", command.shown(), said.trim()))
}

fn runner(cx: &App) -> ProjectRunner {
    match cx.try_global::<RunnerOverride>() {
        Some(runner) => runner.0.clone(),
        None => Arc::new(|command| run_command(command).boxed()),
    }
}

fn python_program() -> &'static str {
    // On Windows `python` can be the shortcut to the store, so the launcher comes first.
    let candidates: [&str; 2] = if cfg!(windows) {
        ["py", "python"]
    } else {
        ["python3", "python"]
    };
    candidates
        .into_iter()
        .find(|program| which::which(program).is_ok())
        .unwrap_or(candidates[1])
}

/// Why a project cannot have this name.
fn name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        Some("Enter a name.")
    } else if name.starts_with('-') {
        Some("A name cannot begin with a hyphen.")
    } else if name.ends_with('.')
        || name
            .chars()
            .any(|character| character.is_control() || "<>:\"/\\|?*".contains(character))
    {
        Some("A name cannot contain \\ / : * ? \" < > | and cannot end with a dot.")
    } else {
        None
    }
}

/// What a press of Create does.
#[derive(Clone, Debug, PartialEq)]
struct ProjectPlan {
    template: ProjectTemplate,
    folder: PathBuf,
    /// The folder that has to be there before the commands run.
    folder_to_make: PathBuf,
    commands: Vec<ProjectCommand>,
    creates_repository: bool,
}

fn plan(
    template: ProjectTemplate,
    name: &str,
    location: &Path,
    with_git: bool,
    folder_exists: bool,
    python: &'static str,
) -> ProjectPlan {
    let folder = location.join(name);
    let mut folder_to_make = folder.clone();
    let mut commands = Vec::new();
    let command = |program: &'static str, arguments: &[&str], directory: &Path| ProjectCommand {
        program,
        arguments: arguments
            .iter()
            .map(|argument| argument.to_string())
            .collect(),
        directory: directory.to_path_buf(),
    };
    let version_control = if with_git { "git" } else { "none" };
    match template {
        ProjectTemplate::Empty | ProjectTemplate::Shell => {}
        ProjectTemplate::Rust if folder_exists => commands.push(command(
            "cargo",
            &["init", "--vcs", version_control, "--name", name],
            &folder,
        )),
        ProjectTemplate::Rust => {
            // `cargo new` makes the folder itself and refuses one that is there.
            folder_to_make = location.to_path_buf();
            commands.push(command(
                "cargo",
                &["new", "--vcs", version_control, name],
                location,
            ));
        }
        // `-I` keeps a file of the folder from standing in for a module of Python.
        ProjectTemplate::Python => {
            commands.push(command(python, &["-I", "-m", "venv", ".venv"], &folder))
        }
        ProjectTemplate::Node => commands.push(command("npm", &["init", "-y"], &folder)),
        ProjectTemplate::Go => commands.push(command("go", &["mod", "init", name], &folder)),
    }
    // `cargo` makes the repository of a Rust project.
    let creates_repository = with_git && template != ProjectTemplate::Rust;
    if creates_repository {
        commands.push(command("git", &["init"], &folder));
    }
    ProjectPlan {
        template,
        folder,
        folder_to_make,
        commands,
        creates_repository,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FolderState {
    Missing,
    Empty,
    HasFiles,
    IsFile,
}

async fn folder_state(folder: &Path, fs: &dyn Fs) -> Result<FolderState, String> {
    if fs.is_file(folder).await {
        return Ok(FolderState::IsFile);
    }
    if !fs.is_dir(folder).await {
        return Ok(FolderState::Missing);
    }
    let mut entries = fs
        .read_dir(folder)
        .await
        .map_err(|error| format!("{} cannot be read: {error:#}", folder.display()))?;
    Ok(if entries.next().await.is_some() {
        FolderState::HasFiles
    } else {
        FolderState::Empty
    })
}

/// Makes the folder, runs the commands and writes the files. Stops at the first failure and
/// removes nothing.
async fn create_project(
    plan: ProjectPlan,
    fs: Arc<dyn Fs>,
    run: ProjectRunner,
) -> Result<(), String> {
    let failed = |what: &Path, error: anyhow::Error| {
        format!("{} cannot be written: {error:#}", what.display())
    };
    if let Some(file) = plan.template.file_it_must_not_find()
        && fs.is_file(&plan.folder.join(file)).await
    {
        return Err(format!(
            "The folder already holds {file}. Open the folder instead."
        ));
    }
    fs.create_dir(&plan.folder_to_make)
        .await
        .map_err(|error| failed(&plan.folder_to_make, error))?;
    for command in &plan.commands {
        // A repository that is there stays as it is.
        if plan.creates_repository
            && command.program == "git"
            && fs.is_dir(&plan.folder.join(".git")).await
        {
            continue;
        }
        run(command.clone()).await?;
    }
    for (file, content) in plan.template.files() {
        let path = plan.folder.join(file);
        if !fs.is_file(&path).await {
            fs.write(&path, content.as_bytes())
                .await
                .map_err(|error| failed(&path, error))?;
        }
    }
    Ok(())
}

/// The folder that projects are made in by default, as JetBrains IDEs have one.
fn default_location() -> PathBuf {
    util::paths::home_dir().join("FeatherProjects")
}

pub struct NewProjectDialog {
    workspace: WeakEntity<Workspace>,
    fs: Arc<dyn Fs>,
    template: ProjectTemplate,
    name: Entity<InputField>,
    location: Entity<InputField>,
    with_git: bool,
    python: &'static str,
    /// Whether the folder of the project is there, which decides the commands.
    folder_exists: bool,
    folder_check: Task<()>,
    error: Option<SharedString>,
    is_creating: bool,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl NewProjectDialog {
    pub fn open(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
        let fs = workspace.app_state().fs.clone();
        let weak_workspace = workspace.weak_handle();
        workspace.toggle_modal(window, cx, |window, cx| {
            Self::new(weak_workspace, fs, window, cx)
        });
    }

    fn new(
        workspace: WeakEntity<Workspace>,
        fs: Arc<dyn Fs>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = Vec::new();
        let mut field =
            |label: &'static str, text: &str, window: &mut Window, cx: &mut Context<Self>| {
                let input = cx.new(|cx| {
                    let input = InputField::new(window, cx, label).label(label).tab_index(0);
                    input.set_text(text, window, cx);
                    input
                });
                let editor = input.read(cx).editor().clone();
                let dialog = cx.weak_entity();
                subscriptions.push(editor.subscribe(
                    Box::new(move |event, _, cx| {
                        if event == ErasedEditorEvent::BufferEdited {
                            dialog
                                .update(cx, |this, cx| {
                                    this.error = None;
                                    this.check_folder(cx);
                                    cx.notify();
                                })
                                .log_err();
                        }
                    }),
                    window,
                    cx,
                ));
                input
            };
        let name = field("Name", "untitled", window, cx);
        let location = field(
            "Location",
            &default_location().to_string_lossy(),
            window,
            cx,
        );
        let mut this = Self {
            workspace,
            fs,
            template: ProjectTemplate::Empty,
            name,
            location,
            with_git: true,
            python: python_program(),
            folder_exists: false,
            folder_check: Task::ready(()),
            error: None,
            is_creating: false,
            focus_handle: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        this.check_folder(cx);
        this
    }

    fn check_folder(&mut self, cx: &mut Context<Self>) {
        let Ok((name, location)) = self.answers(cx) else {
            return;
        };
        let folder = location.join(name);
        let fs = self.fs.clone();
        self.folder_check = cx.spawn(async move |this, cx| {
            let folder_exists = fs.is_dir(&folder).await;
            this.update(cx, |this, cx| {
                this.folder_exists = folder_exists;
                cx.notify();
            })
            .log_err();
        });
    }

    fn name_text(&self, cx: &App) -> String {
        self.name.read(cx).text(cx).trim().to_string()
    }

    fn location_text(&self, cx: &App) -> PathBuf {
        PathBuf::from(self.location.read(cx).text(cx).trim())
    }

    /// The name and the location, or why Create cannot run.
    fn answers(&self, cx: &App) -> Result<(String, PathBuf), &'static str> {
        let name = self.name_text(cx);
        if let Some(problem) = name_problem(&name) {
            return Err(problem);
        }
        let location = self.location_text(cx);
        if !location.is_absolute() {
            return Err("Enter the full path of the location.");
        }
        Ok((name, location))
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_creating {
            cx.emit(DismissEvent);
        }
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        // A focused button answers Enter itself. Cancel must not create the project.
        let is_in_a_field = self.focus_handle.is_focused(window)
            || [&self.name, &self.location]
                .iter()
                .any(|field| field.focus_handle(cx).contains_focused(window, cx));
        if is_in_a_field {
            self.create(window, cx);
        } else {
            cx.propagate();
        }
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_creating {
            return;
        }
        let (name, location) = match self.answers(cx) {
            Ok(answers) => answers,
            Err(problem) => {
                self.error = Some(problem.into());
                cx.notify();
                return;
            }
        };
        self.is_creating = true;
        self.error = None;
        cx.notify();

        let template = self.template;
        let with_git = self.with_git;
        let python = self.python;
        let fs = self.fs.clone();
        let run = runner(cx);
        cx.spawn_in(window, async move |this, cx| {
            let folder = location.join(&name);
            let state = folder_state(&folder, fs.as_ref()).await;
            let outcome = match state {
                Err(error) => Some(Err(error)),
                Ok(FolderState::IsFile) => Some(Err(format!("{} is a file.", folder.display()))),
                Ok(state) => {
                    let project = plan(
                        template,
                        &name,
                        &location,
                        with_git,
                        state != FolderState::Missing,
                        python,
                    );
                    let confirmed = state != FolderState::HasFiles
                        || confirm_folder_with_files(&project, cx).await;
                    if confirmed {
                        Some(create_project(project, fs, run).await)
                    } else {
                        None
                    }
                }
            };
            let created = this.update(cx, |this, cx| {
                this.is_creating = false;
                cx.notify();
                match outcome {
                    Some(Ok(())) => {
                        cx.emit(DismissEvent);
                        Some(this.workspace.clone())
                    }
                    Some(Err(error)) => {
                        this.error = Some(error.into());
                        // The folder can have been made before the failure.
                        this.check_folder(cx);
                        None
                    }
                    None => None,
                }
            });
            let Some(Some(workspace)) = created.log_err() else {
                return;
            };
            workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace
                        .open_workspace_for_paths(OpenMode::Activate, vec![folder], window, cx)
                        .detach_and_prompt_err(
                            "Cannot open the new project",
                            window,
                            cx,
                            |_, _, _| None,
                        );
                })
                .log_err();
        })
        .detach();
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = paths.await;
            this.update_in(cx, |this, window, cx| match answer {
                Ok(Ok(Some(folders))) => {
                    if let Some(folder) = folders.first() {
                        let editor = this.location.read(cx).editor().clone();
                        editor.set_text(&folder.to_string_lossy(), window, cx);
                    }
                }
                Ok(Err(error)) => {
                    this.error = Some(format!("The file dialog did not open: {error:#}").into());
                    cx.notify();
                }
                Ok(Ok(None)) | Err(_) => {}
            })
            .log_err();
        })
        .detach();
    }

    /// What Create will do, as far as it can be said before.
    fn preview_lines(&self, cx: &App) -> Vec<String> {
        match self.answers(cx) {
            Err(_) => Vec::new(),
            Ok((name, location)) => {
                let project = plan(
                    self.template,
                    &name,
                    &location,
                    self.with_git,
                    self.folder_exists,
                    self.python,
                );
                let mut lines = vec![format!("Creates {}", project.folder.display())];
                lines.extend(
                    project
                        .commands
                        .iter()
                        .map(|command| format!("Runs: {}", command.shown())),
                );
                let files: Vec<_> = self
                    .template
                    .files()
                    .iter()
                    .map(|(file, _)| *file)
                    .collect();
                if !files.is_empty() {
                    lines.push(format!("Writes: {}", files.join(", ")));
                }
                lines
            }
        }
    }

    fn render_preview(&self, cx: &App) -> impl IntoElement + use<> {
        v_flex().gap_0p5().children(
            self.preview_lines(cx)
                .into_iter()
                .map(|line| Label::new(line).size(LabelSize::Small).color(Color::Muted)),
        )
    }
}

/// Asks before anything happens in a folder that holds files.
async fn confirm_folder_with_files(
    project: &ProjectPlan,
    cx: &mut gpui::AsyncWindowContext,
) -> bool {
    let mut detail = format!(
        "{}\n\nNo file that is there is written over. ",
        project.folder.display()
    );
    if !project.commands.is_empty() {
        let commands: Vec<_> = project.commands.iter().map(ProjectCommand::shown).collect();
        detail.push_str(&format!(
            "These commands run inside the folder and can read its configuration files, so \
             continue only if you trust what it holds:\n{}",
            commands.join("\n")
        ));
    }
    let answer = cx.prompt(
        PromptLevel::Warning,
        "The folder is not empty",
        Some(&detail),
        &["Create Anyway", "Cancel"],
    );
    answer.await == Ok(0)
}

impl EventEmitter<DismissEvent> for NewProjectDialog {}

impl Focusable for NewProjectDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl ModalView for NewProjectDialog {
    fn on_before_dismiss(&mut self, _: &mut Window, _: &mut Context<Self>) -> DismissDecision {
        // The commands go on running, so the dialog stays to say how they ended.
        DismissDecision::Dismiss(!self.is_creating)
    }
}

impl Render for NewProjectDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let templates =
            h_flex()
                .flex_wrap()
                .gap_1()
                .children(ProjectTemplate::ALL.into_iter().map(|template| {
                    Button::new(template.label(), template.label())
                        .toggle_state(self.template == template)
                        .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                        .tab_index(0isize)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.template = template;
                            this.error = None;
                            cx.notify();
                        }))
                }));
        let git = SwitchField::new(
            "new-project-git",
            Some("Create Git repository"),
            None,
            if self.with_git {
                ToggleState::Selected
            } else {
                ToggleState::Unselected
            },
            {
                let dialog = cx.weak_entity();
                move |state: &ToggleState, _, cx| {
                    let with_git = *state == ToggleState::Selected;
                    dialog
                        .update(cx, |this, cx| {
                            this.with_git = with_git;
                            cx.notify();
                        })
                        .log_err();
                }
            },
        )
        .tab_index(0);
        let preview = self.render_preview(cx);

        v_flex()
            .key_context("NewProjectDialog")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(|_: &menu::SelectNext, window, cx| window.focus_next(cx))
            .on_action(|_: &menu::SelectPrevious, window, cx| window.focus_prev(cx))
            .elevation_3(cx)
            .w(rems(34.))
            .max_w(modal_max_width(window))
            .p_4()
            .gap_3()
            .child(Label::new("New Project"))
            .child(templates)
            .child(self.name.clone())
            .child(
                h_flex()
                    .items_end()
                    .gap_2()
                    .child(div().flex_1().child(self.location.clone()))
                    .child(
                        Button::new("browse-location", "Browse\u{2026}")
                            .style(ButtonStyle::Outlined)
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| this.browse(window, cx))),
                    ),
            )
            .child(git)
            .child(preview)
            .when_some(self.error.clone(), |this, error| {
                this.child(Label::new(error).size(LabelSize::Small).color(Color::Error))
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel-new-project", "Cancel")
                            .tab_index(0isize)
                            .disabled(self.is_creating)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.cancel(&menu::Cancel, window, cx)
                            })),
                    )
                    .child(
                        Button::new(
                            "create-new-project",
                            if self.is_creating {
                                "Creating\u{2026}"
                            } else {
                                "Create"
                            },
                        )
                        // The default button stands out from the others.
                        .style(ButtonStyle::Tinted(TintColor::Accent))
                        .tab_index(0isize)
                        .disabled(self.is_creating)
                        .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests;
