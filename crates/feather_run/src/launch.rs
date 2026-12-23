//! What a run configuration starts: the command lines, and the debug scenario with its adapter.
//! Nothing here touches the file system or runs a program.

use anyhow::{Context as _, Result, bail};
use collections::HashMap;
use feather_idea::{
    paths::PathMacros,
    run_configuration::{
        RunConfiguration, RunConfigurationKind, join_parameters, split_parameters,
    },
};
use serde_json::{Map, Value, json};
use task::{
    BuildTaskDefinition, DebugScenario, ResolvedTask, RevealStrategy, SaveStrategy, Shell,
    ShellKind, TaskTemplate, TaskVariables, VariableName, ZED_VARIABLE_NAME_PREFIX,
};

const PROJECT_DIRECTORY_MACRO: &str = "$PROJECT_DIR$";
/// Macros of other names that stand for the project directory as well. Feather has no modules, so
/// the directory of a module is that of the project, which is what it is in almost every project.
const PROJECT_DIRECTORY_SYNONYMS: &[&str] = &[
    "$MODULE_DIR$",
    "$MODULE_WORKING_DIR$",
    "$ProjectFileDir$",
    "$ModuleFileDir$",
    "$ContentRoot$",
];
const CARGO_LOCATOR: &str = "rust-cargo-locator";

/// JetBrains' macros about the open file, with the task variables that hold the same.
fn file_macros() -> [(&'static str, VariableName); 9] {
    [
        ("$FilePath$", VariableName::File),
        ("$FileName$", VariableName::Filename),
        ("$FileDir$", VariableName::Dirname),
        ("$FileNameWithoutExtension$", VariableName::Stem),
        (
            "$FilePathRelativeToProjectRoot$",
            VariableName::RelativeFile,
        ),
        ("$FileDirRelativeToProjectRoot$", VariableName::RelativeDir),
        ("$SelectedText$", VariableName::SelectedText),
        ("$LineNumber$", VariableName::Row),
        ("$ColumnNumber$", VariableName::Column),
    ]
}

/// What a launch depends on besides the configuration. It can hold secrets, so it has no debug text.
#[derive(Clone, Default)]
pub(crate) struct LaunchContext {
    pub project_directory: String,
    pub user_home: String,
    pub is_windows: bool,
    /// The shell in which tasks run.
    pub shell: ShellKind,
    /// The interpreter that the project uses, when there is one.
    pub python: Option<String>,
    pub content_roots: Vec<String>,
    pub source_roots: Vec<String>,
    /// `PYTHONPATH` of Feather itself.
    pub inherited_python_path: Option<String>,
    /// Bash of Git for Windows.
    pub bash: Option<String>,
    /// About the open file. Only filled for a configuration that uses it.
    pub file_variables: TaskVariables,
    /// The content of the files that `ENV_FILES` names.
    pub environment_files: Vec<(String, String)>,
    /// The names of the tests in the file of a Go test configuration.
    pub go_tests: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CommandLine {
    /// The arguments reach the program exactly as they are here.
    Program {
        program: String,
        arguments: Vec<String>,
    },
    /// Text for a shell, which is that of the tasks when none is named.
    Script { text: String, shell: Option<String> },
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Command {
    pub line: CommandLine,
    pub directory: String,
    pub environment: HashMap<String, String>,
    pub inherits_environment: bool,
    /// The files without which the command cannot work.
    pub files: Vec<String>,
}

pub(crate) struct DebugLaunch {
    pub scenario: DebugScenario,
    pub directory: String,
    pub files: Vec<String>,
    /// Run one after the other before the debugger starts.
    pub first: Vec<Command>,
}

/// The adapter that debugs a kind of configuration.
pub(crate) fn debug_adapter(kind: RunConfigurationKind) -> Option<&'static str> {
    match kind {
        RunConfigurationKind::Cargo => Some("CodeLLDB"),
        RunConfigurationKind::Python => Some("Debugpy"),
        RunConfigurationKind::Node | RunConfigurationKind::Npm => Some("JavaScript"),
        RunConfigurationKind::GoBuild | RunConfigurationKind::GoTest => Some("Delve"),
        RunConfigurationKind::Shell | RunConfigurationKind::Compound => None,
    }
}

/// Whether the configuration uses a macro about the open file.
pub(crate) fn needs_open_file(configuration: &RunConfiguration) -> bool {
    let macros = file_macros();
    texts(configuration).any(|text| macros.iter().any(|(name, _)| text.contains(name)))
}

fn texts(configuration: &RunConfiguration) -> impl Iterator<Item = &str> {
    configuration
        .kind
        .into_iter()
        .flat_map(RunConfigurationKind::fields)
        .map(|field| configuration.value(field.name))
        .chain(
            configuration
                .environment
                .variables
                .iter()
                .map(|(_, value)| value.as_str()),
        )
}

pub(crate) fn environment_files(
    configuration: &RunConfiguration,
    context: &LaunchContext,
) -> Result<Vec<String>> {
    let separator = if context.is_windows { ';' } else { ':' };
    configuration
        .value("ENV_FILES")
        .split(separator)
        .filter_map(|path| context.path(path).transpose())
        .collect()
}

/// The file whose tests a Go configuration without a pattern runs.
pub(crate) fn go_test_file(
    configuration: &RunConfiguration,
    context: &LaunchContext,
) -> Result<Option<String>> {
    if configuration.kind == Some(RunConfigurationKind::GoTest)
        && configuration.value("kind") == "FILE"
        && configuration.value("pattern").is_empty()
    {
        context.path(configuration.value("filePath"))
    } else {
        Ok(None)
    }
}

/// The names of the test functions of a Go file for a test framework of GoLand.
pub(crate) fn go_test_names(text: &str, framework: &str) -> Vec<String> {
    let prefix = match framework {
        "gobench" => "Benchmark",
        "go test -fuzz" => "Fuzz",
        _ => "Test",
    };
    text.lines()
        .filter_map(|line| line.strip_prefix("func "))
        .filter_map(|line| line.split_once('('))
        .map(|(name, _)| name.trim())
        .filter(|name| name.starts_with(prefix) && *name != "TestMain")
        .map(str::to_string)
        .collect()
}

impl LaunchContext {
    fn macros(&self) -> PathMacros {
        PathMacros {
            project_directory: Some(self.project_directory.clone()),
            module_directory: None,
            user_home: Some(self.user_home.clone()),
        }
    }

    fn replace_named_macros(&self, text: &str) -> Result<String> {
        let mut replaced = text.to_string();
        for name in PROJECT_DIRECTORY_SYNONYMS {
            replaced = replaced.replace(name, PROJECT_DIRECTORY_MACRO);
        }
        for (name, variable) in file_macros() {
            if replaced.contains(name) {
                let value = self
                    .file_variables
                    .get(&variable)
                    .with_context(|| format!("It uses {name}, which needs an open file."))?;
                replaced = replaced.replace(name, value);
            }
        }
        Ok(replaced)
    }

    /// Replaces the macros. Every other `$` stays, so it means what the started program says.
    fn text(&self, text: &str) -> Result<String> {
        Ok(self
            .macros()
            .expand_in_text(&self.replace_named_macros(text)?))
    }

    /// Splits first, so that a project directory with a space stays inside its parameter.
    fn parameters(&self, text: &str) -> Result<Vec<String>> {
        split_parameters(text)
            .iter()
            .map(|parameter| self.text(parameter))
            .collect()
    }

    /// An absolute path in the form of the system, or `None` for an empty text.
    fn path(&self, text: &str) -> Result<Option<String>> {
        self.path_below(&self.project_directory, text)
    }

    fn path_below(&self, directory: &str, text: &str) -> Result<Option<String>> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(None);
        }
        let path = self.macros().expand(&self.replace_named_macros(text)?);
        Ok(Some(self.system_path(&if is_absolute(&path) {
            path
        } else {
            format!("{}/{path}", directory.trim_end_matches(['/', '\\']))
        })))
    }

    fn system_path(&self, path: &str) -> String {
        if self.is_windows {
            path.replace('/', "\\")
        } else {
            path.to_string()
        }
    }

    fn directory(&self, text: &str) -> Result<String> {
        Ok(self
            .path(text)?
            .unwrap_or_else(|| self.system_path(&self.project_directory)))
    }

    /// A program by its name stays as it is, because it is looked up in PATH.
    fn program(&self, text: &str) -> Result<Option<String>> {
        let text = text.trim();
        if text.is_empty() {
            Ok(None)
        } else if text.contains(['/', '\\']) || text.contains('$') {
            self.path(text)
        } else {
            Ok(Some(text.to_string()))
        }
    }

    fn command(
        &self,
        configuration: &RunConfiguration,
        line: CommandLine,
        directory: String,
        defaults: Vec<(String, String)>,
        files: Vec<String>,
    ) -> Result<Command> {
        let mut environment = HashMap::from_iter(defaults);
        environment.extend(self.environment_files.iter().cloned());
        for (name, value) in &configuration.environment.variables {
            environment.insert(name.clone(), self.text(value)?);
        }
        Ok(Command {
            line,
            directory,
            environment,
            inherits_environment: configuration.environment.inherits,
            files,
        })
    }
}

fn is_absolute(path: &str) -> bool {
    path.starts_with(['/', '\\'])
        || matches!(path.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic())
}

fn has_extension(path: &str, extensions: &[&str]) -> bool {
    path.rsplit(['/', '\\'])
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .is_some_and(|(_, extension)| {
            extensions
                .iter()
                .any(|other| other.eq_ignore_ascii_case(extension))
        })
}

/// The last part of a path without `.exe` and the like.
fn program_name(path: &str) -> &str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, extension))
            if ["exe", "cmd", "bat"]
                .iter()
                .any(|other| other.eq_ignore_ascii_case(extension)) =>
        {
            stem
        }
        _ => name,
    }
}

/// The commands of a configuration, in the order in which they have to succeed.
pub(crate) fn commands(
    configuration: &RunConfiguration,
    context: &LaunchContext,
) -> Result<Vec<Command>> {
    if let Some(obstacle) = configuration.obstacle {
        bail!(obstacle);
    }
    let kind = configuration
        .kind
        .context("Feather cannot run this type.")?;
    match kind {
        RunConfigurationKind::Cargo => Ok(vec![CargoLaunch::new(configuration, context)?.run()?]),
        RunConfigurationKind::Python => Ok(vec![PythonLaunch::new(configuration, context)?.run()?]),
        RunConfigurationKind::Node => Ok(vec![NodeLaunch::new(configuration, context)?.run()?]),
        RunConfigurationKind::Npm => npm_commands(configuration, context),
        RunConfigurationKind::Shell => Ok(vec![shell_command(configuration, context)?]),
        RunConfigurationKind::GoBuild => Ok(vec![go_build(configuration, context)?.run()?]),
        RunConfigurationKind::GoTest => Ok(vec![go_test(configuration, context)?.run()?]),
        RunConfigurationKind::Compound => bail!("A compound has no command of its own."),
    }
}

pub(crate) fn debug_launch(
    label: &str,
    configuration: &RunConfiguration,
    context: &LaunchContext,
) -> Result<DebugLaunch> {
    let mut commands = commands(configuration, context)?;
    let kind = configuration
        .kind
        .context("Feather cannot run this type.")?;
    let adapter = debug_adapter(kind).context("Feather has no debugger for this type.")?;
    let command = commands.pop().context("There is nothing to debug.")?;
    let first = commands;

    let mut build = None;
    let mut config = match kind {
        RunConfigurationKind::Cargo => {
            let (template, config) = CargoLaunch::new(configuration, context)?.debug(&command)?;
            build = Some(BuildTaskDefinition::Template {
                task_template: template,
                locator_name: Some(CARGO_LOCATOR.into()),
            });
            config
        }
        RunConfigurationKind::Python => PythonLaunch::new(configuration, context)?.debug(),
        RunConfigurationKind::Node => NodeLaunch::new(configuration, context)?.debug(),
        RunConfigurationKind::Npm => {
            let CommandLine::Program { program, arguments } = &command.line else {
                bail!("There is nothing to debug.");
            };
            json!({
                "type": "pwa-node",
                "request": "launch",
                "runtimeExecutable": program,
                "runtimeArgs": arguments,
                "console": "integratedTerminal",
            })
        }
        RunConfigurationKind::GoBuild => go_build(configuration, context)?.debug("debug"),
        RunConfigurationKind::GoTest => go_test(configuration, context)?.debug("test"),
        RunConfigurationKind::Shell | RunConfigurationKind::Compound => {
            bail!("Feather has no debugger for this type.")
        }
    };
    if let Some(config) = config.as_object_mut() {
        config.insert("cwd".to_string(), command.directory.clone().into());
        config.insert(
            "env".to_string(),
            command
                .environment
                .iter()
                .map(|(name, value)| (name.clone(), Value::from(value.clone())))
                .collect::<Map<_, _>>()
                .into(),
        );
    }
    // The debugger's UI replaces task variables in the configuration, and once more after a build.
    escape_config(None, &mut config, if build.is_some() { 2 } else { 1 });
    Ok(DebugLaunch {
        scenario: DebugScenario {
            adapter: adapter.into(),
            label: label.to_string().into(),
            build,
            config,
            tcp_connection: None,
        },
        directory: command.directory,
        files: command.files,
        first,
    })
}

/// Task templates replace `$NAME`. Doubling the sign is how it is written literally there.
fn escape(text: &str) -> String {
    text.replace('$', "$$")
}

fn escape_config(key: Option<&str>, config: &mut Value, times: usize) {
    match config {
        Value::Object(object) => {
            for (key, value) in object.iter_mut() {
                escape_config(Some(key), value, times);
            }
        }
        Value::Array(array) => {
            for value in array {
                escape_config(None, value, times);
            }
        }
        Value::String(text) => {
            // These two are replaced one more time, when relative paths are made absolute.
            let times = times + usize::from(matches!(key, Some("program" | "cwd")));
            for _ in 0..times {
                *text = escape(text);
            }
        }
        _ => {}
    }
}

pub(crate) fn task_template(
    label: &str,
    command: &Command,
    configuration: &RunConfiguration,
    context: &LaunchContext,
) -> Result<TaskTemplate> {
    let (line, shell) = command.for_shell(context.shell, context.is_windows)?;
    let parallel = configuration.allows_parallel_runs;
    Ok(TaskTemplate {
        label: escape(label),
        // One text with every argument quoted: a task's arguments reach the shell unquoted.
        command: escape(&line),
        args: Vec::new(),
        env: escaped_environment(&command.environment),
        cwd: Some(escape(&command.directory)),
        use_new_terminal: parallel,
        allow_concurrent_runs: parallel,
        reveal: if !configuration.shows_tool_window {
            RevealStrategy::Never
        } else if configuration.focuses_tool_window {
            RevealStrategy::Always
        } else {
            RevealStrategy::NoFocus
        },
        shell,
        show_summary: true,
        show_command: true,
        save: SaveStrategy::All,
        ..TaskTemplate::default()
    })
}

fn escaped_environment(environment: &HashMap<String, String>) -> HashMap<String, String> {
    environment
        .iter()
        .map(|(name, value)| (escape(name), escape(value)))
        .collect()
}

impl Command {
    /// The text for the shell. It names the variables of the environment and never their values,
    /// because the terminal shows it.
    fn for_shell(&self, kind: ShellKind, is_windows: bool) -> Result<(String, Shell)> {
        if self.inherits_environment {
            return match &self.line {
                CommandLine::Program { program, arguments } => {
                    Ok((quoted_line(kind, program, arguments)?, Shell::System))
                }
                CommandLine::Script { text, shell } => Ok((
                    text.clone(),
                    shell.clone().map_or(Shell::System, Shell::Program),
                )),
            };
        }

        // Only these shells are known to clear the environment.
        let (kind, shell) = match kind {
            ShellKind::PowerShell | ShellKind::Pwsh | ShellKind::Posix => (kind, Shell::System),
            _ if is_windows => (
                ShellKind::PowerShell,
                Shell::Program("powershell.exe".to_string()),
            ),
            _ => (ShellKind::Posix, Shell::Program("/bin/sh".to_string())),
        };
        let mut names = self.environment.keys().collect::<Vec<_>>();
        names.sort();
        if kind == ShellKind::Posix {
            let assignments = names
                .iter()
                .filter(|name| is_identifier(name))
                .map(|name| format!("{name}=\"${name}\" "))
                .collect::<String>();
            let (program, arguments) = match &self.line {
                CommandLine::Program { program, arguments } => (program.clone(), arguments.clone()),
                CommandLine::Script { text, shell } => (
                    shell.clone().unwrap_or_else(|| "/bin/sh".to_string()),
                    vec!["-c".to_string(), text.clone()],
                ),
            };
            let program = quote_argument(kind, &program)?;
            let arguments = quoted_arguments(kind, &arguments)?;
            // `env` looks the program up in the PATH that it has just cleared.
            return Ok((
                format!("env -i {assignments}\"$(command -v {program})\"{arguments}"),
                shell,
            ));
        }

        // Windows programs do not start without SystemRoot. JetBrains IDEs keep it as well.
        let kept = std::iter::once("SystemRoot")
            .chain(names.iter().map(|name| name.as_str()))
            .map(powershell_literal)
            .collect::<Vec<_>>()
            .join(",");
        let clear = format!("Get-ChildItem Env: | Where-Object Name -NotIn {kept} | Remove-Item; ");
        let find = |program: &str| {
            format!(
                "$program = (Get-Command -CommandType Application -Name {} -ErrorAction Stop | \
                 Select-Object -First 1).Source; ",
                powershell_literal(program)
            )
        };
        let text = match &self.line {
            CommandLine::Program { program, arguments } => format!(
                "{}{clear}& $program{}",
                find(program),
                quoted_arguments(kind, arguments)?
            ),
            CommandLine::Script {
                text,
                shell: Some(shell),
            } => format!(
                "{}{clear}& $program{}",
                find(shell),
                quoted_arguments(kind, &["-c".to_string(), text.clone()])?
            ),
            CommandLine::Script { text, shell: None } => format!("{clear}{text}"),
        };
        Ok((text, shell))
    }
}

fn is_identifier(name: &str) -> bool {
    !name.starts_with(|character: char| character.is_ascii_digit())
        && !name.is_empty()
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
}

fn powershell_literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn quoted_line(kind: ShellKind, program: &str, arguments: &[String]) -> Result<String> {
    let program = kind
        .try_quote_prefix_aware(program)
        .context("The program holds a character that no shell takes.")?;
    Ok(format!("{program}{}", quoted_arguments(kind, arguments)?))
}

/// Starts with a space unless there are no arguments.
fn quoted_arguments(kind: ShellKind, arguments: &[String]) -> Result<String> {
    let mut line = String::new();
    for argument in arguments {
        line.push(' ');
        line.push_str(&quote_argument(kind, argument)?);
    }
    Ok(line)
}

fn quote_argument(kind: ShellKind, argument: &str) -> Result<String> {
    let quoted = kind
        .try_quote(argument)
        .context("A parameter holds a character that no shell takes.")?
        .into_owned();
    let is_powershell = matches!(kind, ShellKind::PowerShell | ShellKind::Pwsh);
    // PowerShell cuts `-a.b` and `-a:b` in two and takes a bare `--` for itself.
    if is_powershell
        && argument.starts_with('-')
        && (argument == "--" || argument.contains(['.', ':']))
        && !quoted.starts_with('\'')
    {
        return Ok(powershell_literal(&quoted));
    }
    Ok(quoted)
}

struct CargoLaunch<'a> {
    configuration: &'a RunConfiguration,
    context: &'a LaunchContext,
    toolchain: Option<String>,
    command: String,
    /// What the fields add to the command.
    added: Vec<String>,
    /// The rest of the command, before and after `--`.
    before: Vec<String>,
    after: Option<Vec<String>>,
}

/// Cargo options that take the next argument as their value.
const CARGO_OPTIONS_WITH_VALUE: &[&str] = &[
    "-p",
    "--package",
    "--exclude",
    "--bin",
    "--example",
    "--test",
    "--bench",
    "-F",
    "--features",
    "--profile",
    "--target",
    "--target-dir",
    "--manifest-path",
    "--lockfile-path",
    "--message-format",
    "-j",
    "--jobs",
    "--color",
    "--config",
    "-Z",
    "-C",
];
/// The same for the arguments of a test program.
const TEST_OPTIONS_WITH_VALUE: &[&str] = &[
    "--test-threads",
    "--skip",
    "--logfile",
    "--format",
    "--color",
    "--shuffle-seed",
    "-Z",
];

fn first_positional(arguments: &[String], options_with_value: &[&str]) -> Option<usize> {
    let mut is_value = false;
    arguments.iter().position(|argument| {
        if is_value {
            is_value = false;
            false
        } else if argument.starts_with('-') {
            is_value = options_with_value.contains(&argument.as_str());
            false
        } else {
            true
        }
    })
}

/// The first argument of `cargo test`, or of the test program behind `--`, that names tests.
pub fn cargo_filter_position(arguments: &[String], are_for_program: bool) -> Option<usize> {
    first_positional(
        arguments,
        if are_for_program {
            TEST_OPTIONS_WITH_VALUE
        } else {
            CARGO_OPTIONS_WITH_VALUE
        },
    )
}

impl<'a> CargoLaunch<'a> {
    fn new(configuration: &'a RunConfiguration, context: &'a LaunchContext) -> Result<Self> {
        let mut arguments = context.parameters(configuration.value("command"))?;
        let mut toolchain = None;
        if let Some(name) = arguments.first().and_then(|first| first.strip_prefix('+')) {
            toolchain = Some(name.to_string());
            arguments.remove(0);
        }
        // The field wins over the command, as in the Rust plugin.
        let channel = configuration.value("channel");
        if !channel.is_empty() && channel != "DEFAULT" {
            toolchain = Some(channel.to_ascii_lowercase());
        }
        if arguments.is_empty() {
            bail!("The Cargo command is empty.");
        }
        let command = arguments.remove(0);
        let after = arguments
            .iter()
            .position(|argument| argument == "--")
            .map(|position| {
                let after = arguments.split_off(position + 1);
                arguments.truncate(position);
                after
            });
        let before = arguments;

        let mut added = Vec::new();
        let is_test = matches!(command.as_str(), "test" | "t" | "bench");
        if is_test
            && configuration.is_on("allFeatures")
            && !before.iter().any(|argument| argument == "--all-features")
        {
            added.push("--all-features".to_string());
        }
        let has_profile = before.iter().any(|argument| {
            matches!(argument.as_str(), "--release" | "-r" | "--profile")
                || argument.starts_with("--profile=")
        });
        let takes_profile = is_test
            || matches!(
                command.as_str(),
                "run" | "r" | "build" | "b" | "check" | "c" | "clippy" | "doc" | "d" | "rustc"
            );
        if takes_profile && !has_profile {
            match configuration.value("buildProfileId") {
                "" | "dev" | "test" | "bench" => {}
                "release" => added.push("--release".to_string()),
                profile => added.extend(["--profile".to_string(), profile.to_string()]),
            }
        }
        Ok(Self {
            configuration,
            context,
            toolchain,
            command,
            added,
            before,
            after,
        })
    }

    fn run(&self) -> Result<Command> {
        let mut arguments = Vec::new();
        arguments.extend(self.toolchain.iter().map(|name| format!("+{name}")));
        arguments.push(self.command.clone());
        arguments.extend(self.added.iter().cloned());
        arguments.extend(self.before.iter().cloned());
        if let Some(after) = &self.after {
            arguments.push("--".to_string());
            arguments.extend(after.iter().cloned());
        }
        self.command(arguments)
    }

    fn command(&self, arguments: Vec<String>) -> Result<Command> {
        let backtrace = match self.configuration.value("backtrace") {
            "NO" => "0",
            "FULL" => "full",
            _ => "short",
        };
        let directory = self
            .context
            .directory(self.configuration.value("workingDirectory"))?;
        self.context.command(
            self.configuration,
            CommandLine::Program {
                program: "cargo".to_string(),
                arguments,
            },
            directory,
            vec![("RUST_BACKTRACE".to_string(), backtrace.to_string())],
            Vec::new(),
        )
    }

    /// The build, which the locator repeats to learn the name of the program, and the rest of the
    /// debugger's configuration.
    fn debug(&self, command: &Command) -> Result<(TaskTemplate, Value)> {
        let after = self.after.clone().unwrap_or_default();
        let mut options = self.before.clone();
        let mut arguments = self.added.clone();
        let mut program_arguments;
        match self.command.as_str() {
            "run" | "r" => {
                // The first argument that is no option ends Cargo's own arguments.
                program_arguments = first_positional(&options, CARGO_OPTIONS_WITH_VALUE)
                    .map(|position| options.split_off(position))
                    .unwrap_or_default();
                program_arguments.extend(after);
                arguments.insert(0, "build".to_string());
                arguments.extend(options);
            }
            "test" | "t" => {
                let filter = first_positional(&options, CARGO_OPTIONS_WITH_VALUE)
                    .map(|position| options.remove(position));
                program_arguments = filter.into_iter().chain(after).collect::<Vec<_>>();
                arguments.insert(0, "test".to_string());
                arguments.extend(options);
                arguments.extend(["--no-run".to_string(), "--".to_string()]);
                // The locator picks the test program that lists the last name after `--`.
                let name = first_positional(&program_arguments, TEST_OPTIONS_WITH_VALUE)
                    .and_then(|position| program_arguments.get(position));
                arguments.extend(name.cloned());
                if !program_arguments
                    .iter()
                    .any(|argument| argument == "--nocapture")
                {
                    program_arguments.push("--nocapture".to_string());
                }
            }
            command => {
                bail!("Feather can debug “cargo run” and “cargo test”, not “cargo {command}”.")
            }
        }
        let mut environment = command.environment.clone();
        if let Some(toolchain) = &self.toolchain {
            // The locator expects the command as the first argument.
            environment.insert("RUSTUP_TOOLCHAIN".to_string(), toolchain.clone());
        }
        let template = TaskTemplate {
            label: escape(&format!("Build {}", self.configuration.name)),
            command: "cargo".to_string(),
            args: arguments.iter().map(|argument| escape(argument)).collect(),
            env: escaped_environment(&environment),
            cwd: Some(escape(&command.directory)),
            show_summary: true,
            show_command: true,
            save: SaveStrategy::All,
            ..TaskTemplate::default()
        };
        let config = json!({
            "sourceLanguages": ["rust"],
            "args": program_arguments,
        });
        Ok((template, config))
    }
}

struct PythonLaunch<'a> {
    configuration: &'a RunConfiguration,
    context: &'a LaunchContext,
    python: Option<String>,
    options: Vec<String>,
    is_module: bool,
    target: String,
    parameters: Vec<String>,
}

impl<'a> PythonLaunch<'a> {
    fn new(configuration: &'a RunConfiguration, context: &'a LaunchContext) -> Result<Self> {
        let is_module = configuration.is_on("MODULE_MODE");
        let script = configuration.value("SCRIPT_NAME");
        let target = if is_module {
            Some(context.text(script.trim())?).filter(|module| !module.is_empty())
        } else {
            context.path(script)?
        };
        let own_python = if configuration.is_on("IS_MODULE_SDK") {
            None
        } else {
            context.program(configuration.value("SDK_HOME"))?
        };
        Ok(Self {
            configuration,
            context,
            python: own_python.or_else(|| context.python.clone()),
            options: context.parameters(configuration.value("INTERPRETER_OPTIONS"))?,
            is_module,
            target: target.context("No Python script or module is set.")?,
            parameters: context.parameters(configuration.value("PARAMETERS"))?,
        })
    }

    fn run(&self) -> Result<Command> {
        let default_python = if self.context.is_windows {
            "python"
        } else {
            "python3"
        };
        let mut arguments = self.options.clone();
        if self.is_module {
            arguments.push("-m".to_string());
        }
        arguments.push(self.target.clone());
        arguments.extend(self.parameters.iter().cloned());
        let directory = self
            .context
            .directory(self.configuration.value("WORKING_DIRECTORY"))?;
        let files = if self.is_module {
            Vec::new()
        } else {
            vec![self.target.clone()]
        };
        let mut command = self.context.command(
            self.configuration,
            CommandLine::Program {
                program: self
                    .python
                    .clone()
                    .unwrap_or_else(|| default_python.to_string()),
                arguments,
            },
            directory,
            Vec::new(),
            files,
        )?;
        self.add_roots(&mut command);
        Ok(command)
    }

    /// PyCharm puts the roots before what the user has in `PYTHONPATH`.
    fn add_roots(&self, command: &mut Command) {
        let mut paths = Vec::new();
        if self.configuration.is_on("ADD_CONTENT_ROOTS") {
            paths.extend(self.context.content_roots.iter().cloned());
        }
        if self.configuration.is_on("ADD_SOURCE_ROOTS") {
            paths.extend(self.context.source_roots.iter().cloned());
        }
        if paths.is_empty() {
            return;
        }
        let own_path = command.environment.remove("PYTHONPATH").or_else(|| {
            self.context
                .inherited_python_path
                .clone()
                .filter(|_| command.inherits_environment)
        });
        paths.extend(own_path.filter(|path| !path.is_empty()));
        let separator = if self.context.is_windows { ";" } else { ":" };
        command
            .environment
            .insert("PYTHONPATH".to_string(), paths.join(separator));
    }

    fn debug(&self) -> Value {
        let mut config = json!({
            "request": "launch",
            "args": self.parameters,
            "console": "integratedTerminal",
        });
        if let Some(config) = config.as_object_mut() {
            let target = if self.is_module { "module" } else { "program" };
            config.insert(target.to_string(), self.target.clone().into());
            if let Some(python) = &self.python {
                config.insert("python".to_string(), python.clone().into());
            }
            if !self.options.is_empty() {
                config.insert("pythonArgs".to_string(), self.options.clone().into());
            }
        }
        config
    }
}

struct NodeLaunch<'a> {
    configuration: &'a RunConfiguration,
    context: &'a LaunchContext,
    node: String,
    options: Vec<String>,
    directory: String,
    file: String,
    parameters: Vec<String>,
}

impl<'a> NodeLaunch<'a> {
    fn new(configuration: &'a RunConfiguration, context: &'a LaunchContext) -> Result<Self> {
        let directory = context.directory(configuration.value("working-dir"))?;
        let node = match configuration.value("path-to-node") {
            "project" => None,
            path => context.program(path)?,
        };
        Ok(Self {
            configuration,
            context,
            node: node.unwrap_or_else(|| "node".to_string()),
            options: context.parameters(configuration.value("node-parameters"))?,
            file: context
                .path_below(&directory, configuration.value("path-to-js-file"))?
                .context("No JavaScript file is set.")?,
            directory,
            parameters: context.parameters(configuration.value("application-parameters"))?,
        })
    }

    fn run(&self) -> Result<Command> {
        let mut arguments = self.options.clone();
        arguments.push(self.file.clone());
        arguments.extend(self.parameters.iter().cloned());
        // Node.js completes a name without an extension, so such a file cannot be checked.
        let is_complete = has_extension(
            &self.file,
            &["js", "cjs", "mjs", "ts", "cts", "mts", "jsx", "tsx"],
        );
        self.context.command(
            self.configuration,
            CommandLine::Program {
                program: self.node.clone(),
                arguments,
            },
            self.directory.clone(),
            Vec::new(),
            is_complete.then(|| self.file.clone()).into_iter().collect(),
        )
    }

    fn debug(&self) -> Value {
        json!({
            "type": "pwa-node",
            "request": "launch",
            "program": self.file,
            "args": self.parameters,
            "runtimeExecutable": self.node,
            "runtimeArgs": self.options,
            "console": "integratedTerminal",
        })
    }
}

fn npm_commands(configuration: &RunConfiguration, context: &LaunchContext) -> Result<Vec<Command>> {
    let package_file = context
        .path(configuration.value("package-json"))?
        .unwrap_or_else(|| {
            context.system_path(&format!("{}/package.json", context.project_directory))
        });
    let directory = package_file.rsplit_once(['/', '\\']).map_or_else(
        || context.project_directory.clone(),
        |(directory, _)| directory.to_string(),
    );
    let runs_in_bun = program_name(configuration.value("node-interpreter")) == "bun";
    let manager = match program_name(configuration.value("package-manager").trim()) {
        "" | "project" | "npm" if runs_in_bun => "bun",
        "" | "project" => "npm",
        manager => manager,
    };
    // PowerShell would start `npm.ps1`, which Windows does not allow by default.
    let program = if context.is_windows && matches!(manager, "npm" | "pnpm" | "yarn") {
        format!("{manager}.cmd")
    } else {
        manager.to_string()
    };
    let command = match configuration.value("command") {
        "" => "run",
        command => command,
    };
    let scripts = split_parameters(configuration.value("scripts"));
    let arguments = context.parameters(configuration.value("arguments"))?;
    let calls = if matches!(command, "run" | "run-script") {
        if scripts.is_empty() {
            bail!("No npm script is chosen.");
        }
        scripts
            .into_iter()
            .map(|script| vec![command.to_string(), script])
            .collect()
    } else {
        vec![vec![command.to_string()]]
    };
    let options = context.text(configuration.value("node-options").trim())?;
    let defaults = if options.is_empty() {
        Vec::new()
    } else {
        vec![("NODE_OPTIONS".to_string(), options)]
    };
    calls
        .into_iter()
        .map(|mut call| {
            call.extend(arguments.iter().cloned());
            context.command(
                configuration,
                CommandLine::Program {
                    program: program.clone(),
                    arguments: call,
                },
                directory.clone(),
                defaults.clone(),
                vec![package_file.clone()],
            )
        })
        .collect()
}

fn shell_command(configuration: &RunConfiguration, context: &LaunchContext) -> Result<Command> {
    let directory = context.directory(configuration.value("SCRIPT_WORKING_DIRECTORY"))?;
    if !configuration.is_on("EXECUTE_SCRIPT_FILE") {
        let text = context.text(configuration.value("SCRIPT_TEXT"))?;
        if text.trim().is_empty() {
            bail!("The script text is empty.");
        }
        let shell = configuration.value("SCRIPT_TEXT_SHELL").trim();
        let shell = (!shell.is_empty()).then(|| interpreter(shell, context));
        return context.command(
            configuration,
            CommandLine::Script { text, shell },
            directory,
            Vec::new(),
            Vec::new(),
        );
    }

    let script = context
        .path(configuration.value("SCRIPT_PATH"))?
        .context("No script file is set.")?;
    let mut options = context.parameters(configuration.value("INTERPRETER_OPTIONS"))?;
    let mut program = configuration.value("INTERPRETER_PATH").trim().to_string();
    if program_name(&program) == "env" && !options.is_empty() {
        program = options.remove(0);
    }
    if program.is_empty() && context.is_windows && has_extension(&script, &["sh", "bash"]) {
        program = "bash".to_string();
    }
    let (program, mut arguments) = if program.is_empty() {
        (script.clone(), Vec::new())
    } else {
        options.push(script.clone());
        let is_named = is_unix_shell(&program) && context.is_windows;
        let program = if is_named {
            interpreter(&program, context)
        } else {
            context.program(&program)?.unwrap_or(program)
        };
        (program, options)
    };
    arguments.extend(context.parameters(configuration.value("SCRIPT_OPTIONS"))?);
    context.command(
        configuration,
        CommandLine::Program { program, arguments },
        directory,
        Vec::new(),
        vec![script],
    )
}

/// `bash` and `sh`, by name or by a path that only exists on other systems.
fn is_unix_shell(program: &str) -> bool {
    matches!(program_name(program), "bash" | "sh")
        && (program.starts_with('/') || !program.contains(['/', '\\']))
}

/// The `bash` that Windows itself finds first belongs to WSL, where the project's paths do not
/// exist, so Git's is used when it is there.
fn interpreter(program: &str, context: &LaunchContext) -> String {
    match &context.bash {
        Some(bash) if context.is_windows && is_unix_shell(program) => bash.clone(),
        _ if context.is_windows && program.starts_with('/') => program_name(program).to_string(),
        _ => program.to_string(),
    }
}

struct GoLaunch<'a> {
    configuration: &'a RunConfiguration,
    context: &'a LaunchContext,
    command: &'static str,
    build_flags: Vec<String>,
    test_flags: Vec<String>,
    target: String,
    /// The target with the folders below it.
    run_target: String,
    parameters: Vec<String>,
    files: Vec<String>,
}

/// Flags of `go build` that stand alone.
const GO_BUILD_SWITCHES: &[&str] = &[
    "a",
    "n",
    "race",
    "msan",
    "asan",
    "cover",
    "work",
    "x",
    "buildvcs",
    "linkshared",
    "modcacherw",
    "trimpath",
];
/// Flags of `go build` that take a value.
const GO_BUILD_VALUES: &[&str] = &[
    "C",
    "p",
    "covermode",
    "coverpkg",
    "asmflags",
    "buildmode",
    "compiler",
    "gccgoflags",
    "gcflags",
    "installsuffix",
    "ldflags",
    "mod",
    "modfile",
    "overlay",
    "pgo",
    "pkgdir",
    "tags",
    "toolexec",
];

/// Splits the flags of `go test` into those of the build and those of the test program.
fn split_go_flags(flags: Vec<String>) -> (Vec<String>, Vec<String>) {
    let mut build = Vec::new();
    let mut test = Vec::new();
    let mut value_is_for_build = false;
    for flag in flags {
        let name = flag
            .starts_with('-')
            .then(|| flag.trim_start_matches('-').split('=').next())
            .flatten()
            .map(str::to_string);
        let Some(name) = name else {
            if value_is_for_build {
                build.push(flag);
            } else {
                test.push(flag);
            }
            value_is_for_build = false;
            continue;
        };
        let takes_value = GO_BUILD_VALUES.contains(&name.as_str());
        value_is_for_build = takes_value && !flag.contains('=');
        if takes_value || GO_BUILD_SWITCHES.contains(&name.as_str()) {
            build.push(flag);
        } else {
            test.push(flag);
        }
    }
    (build, test)
}

/// The package or file, the same with everything below it, and what has to exist.
fn go_target(
    configuration: &RunConfiguration,
    context: &LaunchContext,
) -> Result<(String, Vec<String>)> {
    match configuration.value("kind") {
        "FILE" => {
            let file = context
                .path(configuration.value("filePath"))?
                .context("No Go file is set.")?;
            Ok((file.clone(), vec![file]))
        }
        "DIRECTORY" => {
            let directory = context.directory(configuration.value("directory"))?;
            Ok((directory.clone(), vec![directory]))
        }
        _ => {
            let package = context.text(configuration.value("package").trim())?;
            let package = if package.is_empty() {
                ".".to_string()
            } else {
                package
            };
            Ok((package, Vec::new()))
        }
    }
}

fn go_build<'a>(
    configuration: &'a RunConfiguration,
    context: &'a LaunchContext,
) -> Result<GoLaunch<'a>> {
    let (target, files) = go_target(configuration, context)?;
    Ok(GoLaunch {
        configuration,
        context,
        command: "run",
        build_flags: context.parameters(configuration.value("go_parameters"))?,
        test_flags: Vec::new(),
        run_target: target.clone(),
        target,
        parameters: context.parameters(configuration.value("parameters"))?,
        files,
    })
}

fn go_test<'a>(
    configuration: &'a RunConfiguration,
    context: &'a LaunchContext,
) -> Result<GoLaunch<'a>> {
    let (mut target, files) = go_target(configuration, context)?;
    let mut pattern = configuration.value("pattern").trim().to_string();
    let kind = configuration.value("kind");
    if kind == "FILE" {
        if pattern.is_empty() {
            if context.go_tests.is_empty() {
                bail!("{target} has no tests of this kind.");
            }
            pattern = format!("^({})$", context.go_tests.join("|"));
        }
        // Go tests packages, so the pattern stands for the file.
        if let Some((directory, _)) = target.rsplit_once(['/', '\\']) {
            target = directory.to_string();
        }
    }
    let (build_flags, mut test_flags) =
        split_go_flags(context.parameters(configuration.value("go_parameters"))?);
    let mut add = |name: &str, value: Option<String>| {
        if !test_flags
            .iter()
            .any(|flag| flag.trim_start_matches('-').split('=').next() == Some(name))
        {
            test_flags.push(format!("-{name}"));
            test_flags.extend(value);
        }
    };
    add("v", None);
    let framework = configuration.value("framework");
    match framework {
        "gobench" => {
            add("run", Some("^$".to_string()));
            let pattern = if pattern.is_empty() {
                ".".to_string()
            } else {
                pattern
            };
            add("bench", Some(pattern));
        }
        "go test -fuzz" => {
            let pattern = if pattern.is_empty() {
                "Fuzz".to_string()
            } else {
                pattern
            };
            add("run", Some("^$".to_string()));
            add("fuzz", Some(pattern));
        }
        _ if !pattern.is_empty() => add("run", Some(pattern)),
        _ => {}
    }
    // GoLand tests a directory with everything below it. Fuzzing takes one package only.
    let run_target = if kind == "DIRECTORY" && framework != "go test -fuzz" {
        let separator = if context.is_windows { '\\' } else { '/' };
        format!("{}{separator}...", target.trim_end_matches(['/', '\\']))
    } else {
        target.clone()
    };
    Ok(GoLaunch {
        configuration,
        context,
        command: "test",
        build_flags,
        test_flags,
        target,
        run_target,
        parameters: context.parameters(configuration.value("parameters"))?,
        files,
    })
}

impl GoLaunch<'_> {
    fn run(&self) -> Result<Command> {
        let mut arguments = vec![self.command.to_string()];
        arguments.extend(self.build_flags.iter().cloned());
        arguments.extend(self.test_flags.iter().cloned());
        arguments.push(self.run_target.clone());
        arguments.extend(self.parameters.iter().cloned());
        let directory = self
            .context
            .directory(self.configuration.value("working_directory"))?;
        self.context.command(
            self.configuration,
            CommandLine::Program {
                program: "go".to_string(),
                arguments,
            },
            directory,
            Vec::new(),
            self.files.clone(),
        )
    }

    fn debug(&self, mode: &str) -> Value {
        let arguments = self
            .test_flags
            .iter()
            .map(|flag| match flag.strip_prefix('-') {
                // A compiled test program knows its flags by this prefix only.
                Some(name) if !name.trim_start_matches('-').starts_with("test.") => {
                    format!("-test.{}", name.trim_start_matches('-'))
                }
                _ => flag.clone(),
            })
            .chain(self.parameters.iter().cloned())
            .collect::<Vec<_>>();
        json!({
            "request": "launch",
            "mode": mode,
            "program": self.target,
            "args": arguments,
            "buildFlags": self.build_flags,
        })
    }
}

/// The configuration for a task that was started from the gutter of an editor. A task has no kind
/// of its own, so one that is not recognised becomes a shell script with the same text.
pub(crate) fn configuration_of_task(
    task: &ResolvedTask,
    project_directory: &str,
    user_home: &str,
) -> Option<RunConfiguration> {
    let resolved = &task.resolved;
    let command = resolved.command.as_deref()?.trim();
    let macros = PathMacros {
        project_directory: Some(project_directory.to_string()),
        module_directory: None,
        user_home: Some(user_home.to_string()),
    };
    let directory = resolved
        .cwd
        .as_ref()
        .map(|directory| macros.collapse(&directory.to_string_lossy()))
        .unwrap_or_default();
    let arguments = resolved
        .args
        .iter()
        .map(|argument| without_shell_quotes(argument))
        .collect::<Vec<_>>();
    let arguments = arguments.iter().map(String::as_str).collect::<Vec<_>>();
    let new = |kind| RunConfiguration::new(kind, resolved.full_label.trim());
    let is_python = program_name(command).starts_with("python");

    let mut configuration = match (program_name(command), arguments.as_slice()) {
        ("cargo", [_, ..]) => {
            let mut configuration = new(RunConfigurationKind::Cargo);
            configuration.set_value("command", join_parameters(&arguments));
            configuration.set_value("workingDirectory", directory);
            configuration
        }
        ("go", ["test", flags @ ..]) if !flags.iter().any(|flag| !is_go_flag_text(flag)) => {
            let mut configuration = new(RunConfigurationKind::GoTest);
            configuration.set_value("kind", "DIRECTORY");
            let mut rest = Vec::new();
            let mut flags = flags.iter();
            while let Some(flag) = flags.next() {
                match *flag {
                    "-run" => configuration.set_value("pattern", *flags.next()?),
                    flag => rest.push(flag),
                }
            }
            configuration.set_value("go_parameters", join_parameters(&rest));
            configuration.set_value("directory", directory.as_str());
            configuration.set_value("working_directory", directory);
            configuration
        }
        (_, ["-m", module, parameters @ ..]) if is_python => {
            let mut configuration = new(RunConfigurationKind::Python);
            configuration.set_value("MODULE_MODE", "true");
            configuration.set_value("SCRIPT_NAME", *module);
            configuration.set_value("PARAMETERS", join_parameters(parameters));
            configuration.set_value("WORKING_DIRECTORY", directory);
            configuration
        }
        (_, [script]) if is_python && !script.starts_with('-') => {
            let mut configuration = new(RunConfigurationKind::Python);
            configuration.set_value("SCRIPT_NAME", macros.collapse(script));
            configuration.set_value("WORKING_DIRECTORY", directory);
            configuration
        }
        _ => {
            let mut configuration = new(RunConfigurationKind::Shell);
            let text = std::iter::once(command)
                .chain(resolved.args.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" ");
            configuration.set_value("EXECUTE_SCRIPT_FILE", "false");
            configuration.set_value("SCRIPT_TEXT", text);
            configuration.set_value("SCRIPT_WORKING_DIRECTORY", directory);
            configuration
        }
    };
    if configuration.name.is_empty() {
        return None;
    }
    configuration.is_temporary = true;
    // The resolved environment also holds the project's own and the task variables.
    let mut names = task
        .original_task()
        .env
        .keys()
        .filter(|name| !name.starts_with(ZED_VARIABLE_NAME_PREFIX))
        .collect::<Vec<_>>();
    names.sort();
    configuration.environment.variables = names
        .into_iter()
        .filter_map(|name| Some((name.clone(), resolved.env.get(name)?.clone())))
        .collect();
    Some(configuration)
}

/// Only what the fields of a Go test configuration can say.
fn is_go_flag_text(argument: &str) -> bool {
    !argument.contains(['\\', '\'', '"']) && !argument.starts_with("./") && argument != "."
}

/// Tasks write their arguments for a shell. This undoes the forms that the built-in ones use.
fn without_shell_quotes(argument: &str) -> String {
    let argument = argument
        .strip_prefix('"')
        .and_then(|argument| argument.strip_suffix('"'))
        .unwrap_or(argument);
    argument.replace("\\^", "^").replace("\\$", "$")
}

#[cfg(test)]
mod tests {
    use super::*;
    use feather_idea::{IdeaDocument, run_configuration::run_configurations};
    use task::TaskContext;

    fn unix() -> LaunchContext {
        LaunchContext {
            project_directory: "/work/my app".into(),
            user_home: "/home/someone".into(),
            is_windows: false,
            shell: ShellKind::Posix,
            content_roots: vec!["/work/my app".into()],
            source_roots: vec!["/work/my app/src".into()],
            ..LaunchContext::default()
        }
    }

    fn windows() -> LaunchContext {
        LaunchContext {
            project_directory: "D:/work/app".into(),
            user_home: "C:/Users/someone".into(),
            is_windows: true,
            shell: ShellKind::Pwsh,
            content_roots: vec!["D:\\work\\app".into()],
            bash: Some("C:\\Program Files\\Git\\bin\\bash.exe".into()),
            ..LaunchContext::default()
        }
    }

    fn configuration(type_id: &str, attributes: &str, content: &str) -> RunConfiguration {
        let document = IdeaDocument::parse(format!(
            "<component name=\"ProjectRunConfigurationManager\">\
             <configuration name=\"It\" type=\"{type_id}\" {attributes}>{content}\
             <method v=\"2\" /></configuration></component>"
        ))
        .unwrap();
        run_configurations(&document)
            .unwrap()
            .pop()
            .unwrap()
            .configuration
    }

    fn option(name: &str, value: &str) -> String {
        format!("<option name=\"{name}\" value=\"{value}\" />")
    }

    /// The task as the terminal gets it, after the task variables were replaced.
    fn tasks(
        configuration: &RunConfiguration,
        context: &LaunchContext,
    ) -> Vec<task::SpawnInTerminal> {
        commands(configuration, context)
            .unwrap()
            .iter()
            .map(|command| {
                task_template("It", command, configuration, context)
                    .unwrap()
                    .resolve_task("test", &TaskContext::default())
                    .unwrap()
                    .resolved
            })
            .collect()
    }

    fn line(configuration: &RunConfiguration, context: &LaunchContext) -> String {
        let tasks = tasks(configuration, context);
        assert_eq!(tasks.len(), 1);
        assert!(tasks[0].args.is_empty());
        tasks[0].command.clone().unwrap()
    }

    fn error(configuration: &RunConfiguration, context: &LaunchContext) -> String {
        match commands(configuration, context) {
            Ok(_) => panic!("the configuration can run"),
            Err(error) => error.to_string(),
        }
    }

    /// The configuration that the debug adapter gets: the debugger's UI replaces variables once, in
    /// `program` and `cwd` twice, and once more after a build.
    fn debug_config(launch: &DebugLaunch) -> Value {
        fn replace(key: Option<&str>, value: &mut Value, times: usize) {
            match value {
                Value::Object(object) => object
                    .iter_mut()
                    .for_each(|(key, value)| replace(Some(key), value, times)),
                Value::Array(array) => array
                    .iter_mut()
                    .for_each(|value| replace(None, value, times)),
                Value::String(text) => {
                    let times = times + usize::from(matches!(key, Some("program" | "cwd")));
                    for _ in 0..times {
                        *text = task::substitute_variables_in_str(text, &TaskContext::default())
                            .unwrap();
                    }
                }
                _ => {}
            }
        }
        let mut config = launch.scenario.config.clone();
        let times = if launch.scenario.build.is_some() {
            2
        } else {
            1
        };
        replace(None, &mut config, times);
        config
    }

    fn cargo(command: &str, more: &str) -> RunConfiguration {
        configuration(
            "CargoCommandRunConfiguration",
            "factoryName=\"Cargo Command\"",
            &format!("{}{more}", option("command", command)),
        )
    }

    #[test]
    fn a_cargo_command_runs_with_its_channel_and_features() {
        let configuration = cargo(
            "test --package app -- --exact &quot;a b&quot;",
            &[
                option("workingDirectory", "file://$PROJECT_DIR$/crates"),
                option("channel", "NIGHTLY"),
                option("allFeatures", "true"),
                option("backtrace", "FULL"),
                "<envs><env name=\"LEVEL\" value=\"$PROJECT_DIR$ $HOME\" /></envs>".to_string(),
            ]
            .concat(),
        );
        let tasks = tasks(&configuration, &unix());
        assert_eq!(
            tasks[0].command.as_deref(),
            Some("cargo +nightly test --all-features --package app -- --exact 'a b'")
        );
        assert_eq!(
            tasks[0].cwd.as_deref(),
            Some("/work/my app/crates".as_ref())
        );
        assert_eq!(tasks[0].env["RUST_BACKTRACE"], "full");
        assert_eq!(tasks[0].env["LEVEL"], "/work/my app $HOME");
        assert_eq!(tasks[0].reveal, RevealStrategy::NoFocus);
        assert_eq!(tasks[0].save, SaveStrategy::All);
        assert!(!tasks[0].allow_concurrent_runs);
    }

    #[test]
    fn a_cargo_profile_is_added_only_when_the_command_has_none() {
        let release = option("buildProfileId", "release");
        for (command, expected) in [
            ("run -- x", "cargo run --release -- x"),
            ("run --profile dist", "cargo run --profile dist"),
            ("+beta fmt", "cargo +beta fmt"),
        ] {
            assert_eq!(line(&cargo(command, &release), &unix()), expected);
        }
        let own = option("buildProfileId", "dist");
        assert_eq!(
            line(&cargo("build", &own), &unix()),
            "cargo build --profile dist"
        );
        assert_eq!(
            tasks(&cargo("run", ""), &unix())[0].cwd.as_deref(),
            Some("/work/my app".as_ref())
        );
    }

    #[test]
    fn cargo_run_is_debugged_with_the_arguments_after_the_dashes() {
        let configuration = cargo(
            "run --bin app -- --price $5 $ZED_FILE",
            &[
                option("channel", "NIGHTLY"),
                "<envs><env name=\"COST\" value=\"$$\" /></envs>".to_string(),
            ]
            .concat(),
        );
        let launch = debug_launch("It", &configuration, &unix()).unwrap();
        assert_eq!(launch.scenario.adapter, "CodeLLDB");
        let config = debug_config(&launch);
        assert_eq!(config["args"], json!(["--price", "$5", "$ZED_FILE"]));
        assert_eq!(config["env"]["COST"], "$$");
        assert_eq!(config["cwd"], "/work/my app");
        assert!(config.get("request").is_none());

        let Some(BuildTaskDefinition::Template {
            task_template,
            locator_name,
        }) = launch.scenario.build
        else {
            panic!("there is no build");
        };
        assert_eq!(locator_name.as_deref(), Some(CARGO_LOCATOR));
        assert_eq!(task_template.command, "cargo");
        assert_eq!(task_template.args, ["build", "--bin", "app"]);
        assert_eq!(task_template.env["RUSTUP_TOOLCHAIN"], "nightly");
    }

    #[test]
    fn cargo_test_is_debugged_with_its_filter() {
        let configuration = cargo("test -p app some::test -- --test-threads 1", "");
        let launch = debug_launch("It", &configuration, &unix()).unwrap();
        assert_eq!(
            debug_config(&launch)["args"],
            json!(["some::test", "--test-threads", "1", "--nocapture"])
        );
        let Some(BuildTaskDefinition::Template { task_template, .. }) = launch.scenario.build
        else {
            panic!("there is no build");
        };
        assert_eq!(
            task_template.args,
            ["test", "-p", "app", "--no-run", "--", "some::test"]
        );
        assert!(debug_launch("It", &cargo("clippy", ""), &unix()).is_err());
    }

    fn python(content: &[String]) -> RunConfiguration {
        configuration(
            "PythonConfigurationType",
            "factoryName=\"Python\"",
            &content.concat(),
        )
    }

    #[test]
    fn a_python_script_runs_with_the_interpreter_and_the_roots() {
        let script = python(&[
            option("SCRIPT_NAME", "$PROJECT_DIR$/main.py"),
            option("PARAMETERS", "--root $PROJECT_DIR$ &quot;a b&quot;"),
            option("INTERPRETER_OPTIONS", "-X dev"),
            option("IS_MODULE_SDK", "true"),
            option("SDK_HOME", "/ignored/python"),
        ]);
        assert_eq!(
            line(&script, &unix()),
            "python3 -X dev '/work/my app/main.py' --root '/work/my app' 'a b'"
        );
        let context = LaunchContext {
            python: Some("/venv/bin/python".into()),
            inherited_python_path: Some("/lib".into()),
            ..unix()
        };
        let task = tasks(&script, &context).remove(0);
        assert!(task.command.unwrap().starts_with("/venv/bin/python -X dev"));
        assert_eq!(task.env["PYTHONPATH"], "/work/my app:/work/my app/src:/lib");

        let config = debug_config(&debug_launch("It", &script, &context).unwrap());
        assert_eq!(config["request"], "launch");
        assert_eq!(config["program"], "/work/my app/main.py");
        assert_eq!(config["python"], "/venv/bin/python");
        assert_eq!(config["pythonArgs"], json!(["-X", "dev"]));
        assert_eq!(config["args"], json!(["--root", "/work/my app", "a b"]));
        assert_eq!(config["cwd"], "/work/my app");
    }

    #[test]
    fn a_python_module_runs_with_its_own_interpreter() {
        let module = python(&[
            option("SCRIPT_NAME", "http.server"),
            option("MODULE_MODE", "true"),
            option("PARAMETERS", "80"),
            option("SDK_HOME", "$PROJECT_DIR$/.venv/bin/python"),
            option("ADD_CONTENT_ROOTS", "false"),
            option("ADD_SOURCE_ROOTS", "false"),
            option("WORKING_DIRECTORY", "$PROJECT_DIR$/site"),
        ]);
        let task = tasks(&module, &unix()).remove(0);
        assert_eq!(
            task.command.as_deref(),
            Some("'/work/my app/.venv/bin/python' -m http.server 80")
        );
        assert_eq!(task.cwd.as_deref(), Some("/work/my app/site".as_ref()));
        assert!(!task.env.contains_key("PYTHONPATH"));
        let config = debug_config(&debug_launch("It", &module, &unix()).unwrap());
        assert_eq!(config["module"], "http.server");
        assert!(config.get("program").is_none());
        assert!(error(&python(&[]), &unix()).contains("No Python script"));
    }

    #[test]
    fn a_node_file_is_found_from_its_working_directory() {
        let node = configuration(
            "NodeJSConfigurationType",
            "path-to-js-file=\"bin/server.js\" working-dir=\"$PROJECT_DIR$/web\" \
             node-parameters=\"--import tsx\" application-parameters=\"--port 80\"",
            "",
        );
        assert_eq!(
            line(&node, &unix()),
            "node --import tsx '/work/my app/web/bin/server.js' --port 80"
        );
        let config = debug_config(&debug_launch("It", &node, &unix()).unwrap());
        assert_eq!(config["type"], "pwa-node");
        assert_eq!(config["program"], "/work/my app/web/bin/server.js");
        assert_eq!(config["runtimeArgs"], json!(["--import", "tsx"]));
        assert_eq!(config["args"], json!(["--port", "80"]));
        assert_eq!(config["cwd"], "/work/my app/web");
    }

    #[test]
    fn npm_scripts_run_one_after_the_other() {
        let npm = configuration(
            "js.build_tools.npm",
            "",
            "<package-json value=\"$PROJECT_DIR$/web/package.json\" /><command value=\"run\" />\
             <scripts><script value=\"build\" /><script value=\"start:dev\" /></scripts>\
             <arguments value=\"-- --port=1.2\" /><node-options value=\"--trace-warnings\" />\
             <node-interpreter value=\"project\" /><envs />",
        );
        let on_windows = tasks(&npm, &windows());
        let lines = on_windows
            .iter()
            .map(|task| task.command.clone().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            lines,
            [
                "npm.cmd run build '--' '--port=1.2'",
                "npm.cmd run start:dev '--' '--port=1.2'",
            ]
        );
        assert_eq!(
            on_windows[0].cwd.as_deref(),
            Some("D:\\work\\app\\web".as_ref())
        );
        assert_eq!(on_windows[0].env["NODE_OPTIONS"], "--trace-warnings");

        let launch = debug_launch("It", &npm, &unix()).unwrap();
        assert_eq!(launch.first.len(), 1);
        let config = debug_config(&launch);
        assert_eq!(config["runtimeExecutable"], "npm");
        assert_eq!(
            config["runtimeArgs"],
            json!(["run", "start:dev", "--", "--port=1.2"])
        );

        let bun = configuration(
            "js.build_tools.npm",
            "",
            "<command value=\"install\" /><package-manager value=\"bun\" />",
        );
        assert_eq!(line(&bun, &windows()), "bun install");
    }

    #[test]
    fn a_shell_script_runs_with_its_interpreter() {
        let file = configuration(
            "ShConfigurationType",
            "",
            &[
                option("SCRIPT_PATH", "$PROJECT_DIR$/run.sh"),
                option("SCRIPT_OPTIONS", "a &quot;b c&quot;"),
                option("INTERPRETER_PATH", "/bin/bash"),
                option("INTERPRETER_OPTIONS", "-e"),
                option("EXECUTE_SCRIPT_FILE", "true"),
            ]
            .concat(),
        );
        assert_eq!(
            line(&file, &unix()),
            "/bin/bash -e '/work/my app/run.sh' a 'b c'"
        );
        assert_eq!(
            line(&file, &windows()),
            "&'C:\\Program Files\\Git\\bin\\bash.exe' -e D:\\work\\app\\run.sh a 'b c'"
        );
        assert_eq!(debug_adapter(RunConfigurationKind::Shell), None);
        assert!(debug_launch("It", &file, &unix()).is_err());
    }

    #[test]
    fn a_dollar_in_a_script_text_belongs_to_the_shell() {
        let script = |text: &str| {
            configuration(
                "ShConfigurationType",
                "",
                &[
                    option("SCRIPT_TEXT", text),
                    option("EXECUTE_SCRIPT_FILE", "false"),
                ]
                .concat(),
            )
        };
        let text = "echo $HOME $$ ${ZED_FILE} ${X:-y} $ZED_UNKNOWN";
        assert_eq!(line(&script(text), &unix()), text);

        let with_macro = script("cat $FilePath$ $PROJECT_DIR$/x");
        assert!(needs_open_file(&with_macro));
        assert!(!needs_open_file(&script(text)));
        assert!(error(&with_macro, &unix()).contains("$FilePath$"));
        let context = LaunchContext {
            file_variables: TaskVariables::from_iter([(
                VariableName::File,
                "/work/$x.txt".to_string(),
            )]),
            ..unix()
        };
        assert_eq!(
            line(&with_macro, &context),
            "cat /work/$x.txt /work/my app/x"
        );
    }

    #[test]
    fn go_configurations_become_go_commands() {
        let build = |content: &str| {
            configuration(
                "GoApplicationRunConfiguration",
                "factoryName=\"Go Application\"",
                content,
            )
        };
        let package = build(
            "<working_directory value=\"$PROJECT_DIR$/x\" />\
             <go_parameters value=\"-ldflags=&quot;-X main.v=1&quot; -race\" />\
             <parameters value=\"serve --all\" /><kind value=\"PACKAGE\" />\
             <package value=\"example.com/app/cmd\" /><directory value=\"$PROJECT_DIR$\" />",
        );
        assert_eq!(
            line(&package, &unix()),
            "go run '-ldflags=-X main.v=1' -race example.com/app/cmd serve --all"
        );
        let launch = debug_launch("It", &package, &unix()).unwrap();
        assert_eq!(launch.scenario.adapter, "Delve");
        let config = debug_config(&launch);
        assert_eq!(config["mode"], "debug");
        assert_eq!(config["program"], "example.com/app/cmd");
        assert_eq!(
            config["buildFlags"],
            json!(["-ldflags=-X main.v=1", "-race"])
        );
        assert_eq!(config["args"], json!(["serve", "--all"]));

        let file = build("<kind value=\"FILE\" /><filePath value=\"$PROJECT_DIR$/cmd/main.go\" />");
        assert_eq!(line(&file, &unix()), "go run '/work/my app/cmd/main.go'");
    }

    #[test]
    fn go_tests_run_with_their_pattern() {
        let test = |content: &str| {
            configuration("GoTestRunConfiguration", "factoryName=\"Go Test\"", content)
        };
        let directory = test(
            "<go_parameters value=\"-tags e2e -count=1\" /><framework value=\"gotest\" />\
             <kind value=\"DIRECTORY\" /><directory value=\"$PROJECT_DIR$/pkg\" />\
             <pattern value=\"^TestA$\" />",
        );
        assert_eq!(
            line(&directory, &unix()),
            "go test -tags e2e '-count=1' -v -run '^TestA$' '/work/my app/pkg/...'"
        );
        let config = debug_config(&debug_launch("It", &directory, &unix()).unwrap());
        assert_eq!(config["mode"], "test");
        assert_eq!(config["program"], "/work/my app/pkg");
        assert_eq!(config["buildFlags"], json!(["-tags", "e2e"]));
        assert_eq!(
            config["args"],
            json!(["-test.count=1", "-test.v", "-test.run", "^TestA$"])
        );

        let benchmark = test(
            "<framework value=\"gobench\" /><kind value=\"PACKAGE\" />\
             <package value=\"example.com/x\" />",
        );
        assert_eq!(
            line(&benchmark, &unix()),
            "go test -v -run '^$' -bench . example.com/x"
        );

        let file = test("<kind value=\"FILE\" /><filePath value=\"$PROJECT_DIR$/a_test.go\" />");
        assert_eq!(
            go_test_file(&file, &unix()).unwrap().as_deref(),
            Some("/work/my app/a_test.go")
        );
        assert!(error(&file, &unix()).contains("no tests"));
        let source = "func TestMain(m *testing.M) {}\nfunc TestA(t *testing.T) {\n\
                      func BenchmarkB(b *testing.B) {\nfunc TestC(t *testing.T) {\n";
        let context = LaunchContext {
            go_tests: go_test_names(source, "gotest"),
            ..unix()
        };
        assert_eq!(
            line(&file, &context),
            "go test -v -run '^(TestA|TestC)$' '/work/my app'"
        );
    }

    #[test]
    fn a_configuration_can_leave_out_the_systems_environment() {
        let secret =
            "<envs pass-parent-envs=\"false\"><env name=\"TOKEN\" value=\"s3cret\" /></envs>";
        let configuration = cargo("run -- 'x", secret);
        let task = tasks(&configuration, &unix()).remove(0);
        assert_eq!(
            task.command.as_deref(),
            Some(
                "env -i RUST_BACKTRACE=\"$RUST_BACKTRACE\" TOKEN=\"$TOKEN\" \
                 \"$(command -v cargo)\" run -- \"'x\""
            )
        );
        assert_eq!(task.env["TOKEN"], "s3cret");

        let line = line(&configuration, &windows());
        assert!(line.contains("-NotIn 'SystemRoot','RUST_BACKTRACE','TOKEN' | Remove-Item"));
        assert!(line.contains("-Name 'cargo'"));
        assert!(line.ends_with("& $program run '--' '''x'"));
        assert!(!line.contains("s3cret"));

        let context = LaunchContext {
            shell: ShellKind::Cmd,
            ..windows()
        };
        assert_eq!(
            tasks(&configuration, &context)[0].shell,
            Shell::Program("powershell.exe".into())
        );
    }

    #[test]
    fn what_cannot_run_says_why() {
        let sudo = cargo("run", &option("withSudo", "true"));
        assert!(error(&sudo, &unix()).contains("administrator"));
        let unknown = configuration("com.example.Server", "", "");
        assert!(error(&unknown, &unix()).contains("cannot run this type"));
        assert!(error(&cargo("", ""), &unix()).contains("empty"));
    }

    fn resolved(command: &str, args: &[&str], env: &[(&str, &str)]) -> ResolvedTask {
        TaskTemplate {
            label: "the task".into(),
            command: command.into(),
            args: args.iter().map(ToString::to_string).collect(),
            env: env
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            cwd: Some("/work/my app/sub".into()),
            ..TaskTemplate::default()
        }
        .resolve_task(
            "test",
            &TaskContext {
                project_env: HashMap::from_iter([("OTHER".to_string(), "secret".to_string())]),
                task_variables: TaskVariables::from_iter([(
                    VariableName::File,
                    "/work/my app/a.py".to_string(),
                )]),
                ..TaskContext::default()
            },
        )
        .unwrap()
    }

    fn of_task(task: &ResolvedTask) -> RunConfiguration {
        configuration_of_task(task, "/work/my app", "/home/someone").unwrap()
    }

    #[test]
    fn a_task_of_the_gutter_becomes_a_configuration() {
        let task = resolved(
            "cargo",
            &["test", "-p", "app", "--", "--nocapture", "it works"],
            &[("LEVEL", "1")],
        );
        let cargo = of_task(&task);
        assert_eq!(cargo.kind, Some(RunConfigurationKind::Cargo));
        assert_eq!(cargo.name, "the task");
        assert!(cargo.is_temporary);
        assert_eq!(
            cargo.value("command"),
            "test -p app -- --nocapture \"it works\""
        );
        assert_eq!(cargo.value("workingDirectory"), "$PROJECT_DIR$/sub");
        assert_eq!(
            cargo.environment.variables,
            [("LEVEL".to_string(), "1".to_string())]
        );

        let go = of_task(&resolved("go", &["test", "-v", "-run", "\\^TestA\\$"], &[]));
        assert_eq!(go.kind, Some(RunConfigurationKind::GoTest));
        assert_eq!(go.value("pattern"), "^TestA$");
        assert_eq!(go.value("directory"), "$PROJECT_DIR$/sub");
        assert_eq!(go.value("go_parameters"), "-v");

        let script = of_task(&resolved("/venv/bin/python3", &["\"$ZED_FILE\""], &[]));
        assert_eq!(script.kind, Some(RunConfigurationKind::Python));
        assert_eq!(script.value("SCRIPT_NAME"), "$PROJECT_DIR$/a.py");

        let module = of_task(&resolved("python", &["-m", "pytest", "a.py::b"], &[]));
        assert!(module.is_on("MODULE_MODE"));
        assert_eq!(module.value("SCRIPT_NAME"), "pytest");
        assert_eq!(module.value("PARAMETERS"), "a.py::b");

        let other = of_task(&resolved("make", &["all", "&&", "echo"], &[]));
        assert_eq!(other.kind, Some(RunConfigurationKind::Shell));
        assert_eq!(other.value("SCRIPT_TEXT"), "make all && echo");
        assert_eq!(line(&other, &unix()), "make all && echo");
    }
}
