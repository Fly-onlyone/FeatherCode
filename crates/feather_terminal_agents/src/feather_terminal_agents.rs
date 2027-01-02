//! The coding agents that run in a terminal: how they are found, how they start, how they continue
//! a conversation, and how they tell Feather what they do.

pub mod claude_jobs;
pub mod claude_sessions;
mod find;
mod report;
mod usage_limit;

pub use find::{candidates, is_below, program_extensions};
pub use report::{AgentReport, REPORT_PATH_VARIABLE, ReportedState, run_if_invoked};

use anyhow::{Context as _, Result, bail, ensure};
use icons::IconName;
use report::REPORT_ARGUMENT;
use serde_json::json;
use std::path::{Path, PathBuf};
use util::shell::ShellKind;

const PROGRAM_VARIABLE: &str = "FEATHER_AGENT_PROGRAM";
/// Seconds. Writing a report takes much less, and an agent waits for it.
const REPORT_TIMEOUT: u64 = 5;
const LONGEST_CONVERSATION_ID: usize = 128;
const PROMPT_VARIABLE: &str = "FEATHER_AGENT_PROMPT";
/// Windows takes 32,767 UTF-16 units for the whole command line.
const LONGEST_PROMPT_ARGUMENT: usize = 28_000;

/// https://code.claude.com/docs/en/hooks. Claude Code warns at each start about an event that its
/// version does not know, so only old events are here. A kind of notification that it does not know
/// only never comes. `ExitPlanMode` is not named on purpose: naming it in a matcher changes what
/// `/plan` does.
const CLAUDE_EVENTS: [ClaudeEvent; 10] = [
    ClaudeEvent::new("SessionStart"),
    ClaudeEvent::new("UserPromptSubmit"),
    ClaudeEvent::for_matcher("PreToolUse", "AskUserQuestion"),
    ClaudeEvent::new("PermissionRequest"),
    ClaudeEvent::in_background("PostToolUse"),
    ClaudeEvent::in_background("PostToolUseFailure"),
    ClaudeEvent::for_matcher(
        "Notification",
        "permission_prompt|elicitation_dialog|elicitation_url_dialog|idle_prompt|\
         quota_auto_resume_fired|quota_auto_resume_stale|quota_auto_resume_disabled",
    ),
    ClaudeEvent::new("Stop"),
    ClaudeEvent::new("StopFailure"),
    ClaudeEvent::new("SessionEnd"),
];

/// https://developers.openai.com/codex/hooks. The user reviews each of them once.
const CODEX_EVENTS: [&str; 4] = [
    "UserPromptSubmit",
    "PermissionRequest",
    "PostToolUse",
    "Stop",
];

static AGENTS: [TerminalAgent; 5] = [
    TerminalAgent {
        id: "claude",
        name: "Claude Code",
        icon: IconName::AiClaude,
        command: "claude",
        kind: Kind::Claude,
    },
    TerminalAgent {
        id: "codex",
        name: "Codex",
        icon: IconName::AiOpenAi,
        command: "codex",
        kind: Kind::Codex,
    },
    TerminalAgent {
        id: "gemini",
        name: "Gemini CLI",
        icon: IconName::AiGemini,
        command: "gemini",
        kind: Kind::Gemini,
    },
    TerminalAgent {
        id: "copilot",
        name: "GitHub Copilot CLI",
        icon: IconName::Copilot,
        command: "copilot",
        kind: Kind::Copilot,
    },
    TerminalAgent {
        id: "opencode",
        name: "OpenCode",
        icon: IconName::AiOpenCode,
        command: "opencode",
        kind: Kind::OpenCode,
    },
];

struct ClaudeEvent {
    name: &'static str,
    matcher: Option<&'static str>,
    in_background: bool,
}

impl ClaudeEvent {
    const fn new(name: &'static str) -> Self {
        Self {
            name,
            matcher: None,
            in_background: false,
        }
    }

    const fn for_matcher(name: &'static str, matcher: &'static str) -> Self {
        Self {
            matcher: Some(matcher),
            ..Self::new(name)
        }
    }

    /// For events of every tool call, which must not slow the agent down.
    const fn in_background(name: &'static str) -> Self {
        Self {
            in_background: true,
            ..Self::new(name)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Claude,
    Codex,
    Copilot,
    Gemini,
    OpenCode,
}

#[derive(Debug, PartialEq, Eq)]
pub struct TerminalAgent {
    /// Saved with the terminal, so it must not change.
    pub id: &'static str,
    pub name: &'static str,
    pub icon: IconName,
    pub command: &'static str,
    kind: Kind,
}

/// What a preset or a command chooses for an agent in a terminal. The agent knows the names of the
/// models, efforts and modes, not Feather.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalAgentOptions {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<String>,
    /// The name under which the agent itself knows the session.
    pub name: Option<String>,
    /// Folders beside the project that the agent may use.
    pub more_folders: Vec<PathBuf>,
}

/// A prompt on the command line of an agent.
#[derive(Debug, PartialEq, Eq)]
pub struct PromptArgument {
    /// The variable that the terminal needs, with its value.
    pub variable: (String, String),
    /// Comes after all other arguments, and is not quoted.
    pub text: String,
}

impl TerminalAgent {
    pub fn all() -> &'static [TerminalAgent] {
        &AGENTS
    }

    pub fn by_id(id: &str) -> Option<&'static TerminalAgent> {
        AGENTS.iter().find(|agent| agent.id == id)
    }

    pub fn name_in_terminal(&self) -> String {
        format!("{} in Terminal", self.name)
    }

    /// The title that the agent gave its terminal, without the spinner or star in front of it.
    /// `None` for what says nothing about the conversation: a shell puts its own program or path
    /// there before the agent does.
    pub fn title_from_agent<'a>(&self, title: &'a str) -> Option<&'a str> {
        let title = without_leading_signs(title.trim());
        let is_from_agent = !title.is_empty()
            && title != "Terminal"
            && title != self.name_in_terminal()
            && !is_title_of_shell(title);
        is_from_agent.then_some(title)
    }

    /// Whether a report comes as soon as the agent takes text, after its questions about the folder.
    pub fn says_when_ready(&self) -> bool {
        self.kind == Kind::Claude
    }

    /// Whether the agent asks the user first whether the reports may run. Text that is put into its
    /// terminal meanwhile is lost.
    pub fn asks_before_reporting(&self) -> bool {
        self.kind == Kind::Codex
    }

    /// Whether Feather gives a new conversation its id, a UUID, instead of learning it from a
    /// report.
    pub fn takes_new_conversation_id(&self) -> bool {
        self.kind == Kind::Copilot
    }

    /// Whether the agent tells Feather when it works, waits and is done.
    pub fn reports_state(&self) -> bool {
        matches!(self.kind, Kind::Claude | Kind::Codex)
    }

    /// Whether the agent can be given the tools of Feather when it starts.
    pub fn takes_code_tools(&self) -> bool {
        self.kind == Kind::Claude
    }

    /// Whether the agent can plan work for later, which it brings back with its conversation.
    pub fn plans_jobs(&self) -> bool {
        self.kind == Kind::Claude
    }

    /// The settings file for one run. The settings and hooks of the user stay in force, because
    /// Claude Code merges the hooks and the permissions of all its settings. `allowed_tools` are
    /// the rules for what the agent may use without a question.
    pub fn settings(&self, reporter: &Path, allowed_tools: &[String]) -> Result<Option<String>> {
        if self.kind != Kind::Claude {
            return Ok(None);
        }
        let reporter = text_of(reporter)?;
        let mut hooks = serde_json::Map::new();
        for event in &CLAUDE_EVENTS {
            // With `args`, no shell is involved, so the path needs no quoting.
            let mut handler = json!({
                "type": "command",
                "command": reporter,
                "args": [REPORT_ARGUMENT],
                "timeout": REPORT_TIMEOUT,
            });
            if event.in_background {
                handler["async"] = json!(true);
            }
            let mut group = json!({ "hooks": [handler] });
            if let Some(matcher) = event.matcher {
                group["matcher"] = json!(matcher);
            }
            hooks.insert(event.name.to_string(), json!([group]));
        }
        let mut settings = json!({ "hooks": hooks });
        if !allowed_tools.is_empty() {
            settings["permissions"] = json!({ "allow": allowed_tools });
        }
        Ok(Some(serde_json::to_string_pretty(&settings)?))
    }

    /// `settings_path` is the file with the text of `settings`, and `tools_path` the one that names
    /// the tools of Feather.
    pub fn arguments(
        &self,
        conversation: Option<&str>,
        settings_path: &Path,
        tools_path: Option<&Path>,
    ) -> Result<Vec<String>> {
        if let Some(conversation) = conversation {
            ensure!(
                is_conversation_id(conversation),
                "The saved id of the conversation is not valid."
            );
        }
        let conversation = conversation.map(str::to_string);
        Ok(match self.kind {
            Kind::Claude => {
                // This option takes every value up to the next option, so it is never the last one.
                let tools_path = tools_path.map(text_of).transpose()?;
                let mut arguments = flag("--mcp-config", tools_path).collect::<Vec<_>>();
                arguments.extend(flag("--settings", Some(text_of(settings_path)?)));
                if let Some(conversation) = conversation {
                    arguments.extend(["--resume".to_string(), conversation]);
                }
                arguments
            }
            Kind::Codex => {
                let mut arguments = vec!["-c".to_string(), codex_hooks()];
                if let Some(conversation) = conversation {
                    arguments.extend(["resume".to_string(), conversation]);
                }
                arguments
            }
            Kind::Copilot => conversation
                .map(|conversation| vec!["--session-id".to_string(), conversation])
                .unwrap_or_default(),
            Kind::Gemini | Kind::OpenCode => Vec::new(),
        })
    }

    /// Whether the agent can go on by itself in the background, where a terminal joins it.
    pub fn runs_in_background(&self) -> bool {
        self.kind == Kind::Claude
    }

    /// The arguments that join a session which the agent runs in the background as this job. It
    /// keeps the settings and tools with which it began.
    /// https://code.claude.com/docs/en/agent-view#attach-to-a-session
    pub fn join_arguments(&self, job: &str) -> Result<Vec<String>> {
        ensure!(
            self.runs_in_background() && is_conversation_id(job),
            "The session in the background cannot be opened."
        );
        Ok(vec!["attach".to_string(), job.to_string()])
    }

    /// The arguments for what a preset chooses. They come before those of `arguments`. The names
    /// of models and efforts are the agent's own, and it says itself when one is wrong.
    pub fn option_arguments(&self, options: &TerminalAgentOptions) -> Result<Vec<String>> {
        let model = self.option_value("model", options.model.as_deref())?;
        let effort = self.option_value("effort", options.effort.as_deref())?;
        let mode = self.option_value("mode", options.mode.as_deref())?;
        let name = self.option_value("name", options.name.as_deref())?;
        ensure!(
            self.kind == Kind::Claude || (name.is_none() && options.more_folders.is_empty()),
            "{} cannot take a name or more folders when it starts in a terminal.",
            self.name
        );
        let mut arguments = Vec::new();
        match self.kind {
            // https://code.claude.com/docs/en/cli-reference
            Kind::Claude => {
                arguments.extend(flag("--model", model));
                arguments.extend(flag("--effort", effort));
                arguments.extend(flag("--permission-mode", mode));
                arguments.extend(flag("--name", name));
                for folder in &options.more_folders {
                    arguments.extend(flag("--add-dir", Some(text_of(folder)?)));
                }
            }
            // https://developers.openai.com/codex/cli/reference and
            // https://developers.openai.com/codex/config-reference
            Kind::Codex => {
                arguments.extend(flag("--model", model));
                let effort = effort.map(|effort| format!("model_reasoning_effort={effort}"));
                arguments.extend(flag("-c", effort.as_deref()));
                // Codex has no one mode: what it may do and when it asks are two options.
                let option = match mode {
                    None => None,
                    Some("read-only" | "workspace-write" | "danger-full-access") => {
                        Some("--sandbox")
                    }
                    Some("on-request" | "never") => Some("--ask-for-approval"),
                    Some(mode) => bail!(
                        "{} has no mode {mode:?}. Use read-only, workspace-write, \
                         danger-full-access, on-request or never.",
                        self.name
                    ),
                };
                if let Some(option) = option {
                    arguments.extend(flag(option, mode));
                }
            }
            // https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-command-reference
            Kind::Copilot => {
                arguments.extend(model.map(|model| format!("--model={model}")));
                arguments.extend(effort.map(|effort| format!("--effort={effort}")));
                arguments.extend(mode.map(|mode| format!("--mode={mode}")));
            }
            // https://github.com/google-gemini/gemini-cli/blob/main/docs/cli/cli-reference.md
            Kind::Gemini => {
                ensure!(effort.is_none(), self.cannot_choose("effort"));
                arguments.extend(flag("--model", model));
                arguments.extend(flag("--approval-mode", mode));
            }
            // Its interactive command takes none of them since version 2.
            // https://github.com/anomalyco/opencode/blob/dev/packages/cli/src/commands/commands.ts
            Kind::OpenCode => {
                for (what, value) in [("model", model), ("effort", effort), ("mode", mode)] {
                    ensure!(value.is_none(), self.cannot_choose(what));
                }
            }
        }
        Ok(arguments)
    }

    /// `None` for what a preset leaves out or leaves empty.
    fn option_value<'a>(&self, what: &str, value: Option<&'a str>) -> Result<Option<&'a str>> {
        let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
            return Ok(None);
        };
        // It goes onto a command line, where this would be read as an option of its own.
        ensure!(
            !value.starts_with('-'),
            "{value:?} cannot be the {what} of {}.",
            self.name
        );
        Ok(Some(value))
    }

    fn cannot_choose(&self, what: &str) -> String {
        format!(
            "{} cannot take the {what} when it starts in a terminal. Remove it from the preset.",
            self.name
        )
    }

    /// Hands the first prompt to the agent when it starts, which then sends it by itself. `None`
    /// when the prompt would not arrive as it is, and has to be typed.
    /// https://code.claude.com/docs/en/cli-reference
    pub fn prompt_argument(
        &self,
        prompt: &str,
        shell: ShellKind,
        program: &Path,
    ) -> Option<PromptArgument> {
        // Batch files and scripts read their arguments once more.
        let is_executable = program
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"));
        // Claude Code runs a single word such as "doctor" as a command of its own.
        let is_sentence = prompt.trim().contains(char::is_whitespace);
        if self.kind != Kind::Claude || !is_executable || !is_sentence || prompt.contains('\0') {
            return None;
        }
        let value = match shell {
            ShellKind::Pwsh => prompt.to_string(),
            ShellKind::PowerShell => with_escaped_quotes(prompt),
            _ => return None,
        };
        (value.encode_utf16().count() <= LONGEST_PROMPT_ARGUMENT).then(|| PromptArgument {
            variable: (PROMPT_VARIABLE.to_string(), value),
            // What follows the dashes is no option, whatever it looks like.
            text: format!("-- $env:{PROMPT_VARIABLE}"),
        })
    }

    /// The variables that the hooks of the agent inherit from the terminal.
    pub fn environment(&self, report: &Path, reporter: &Path) -> Result<Vec<(String, String)>> {
        if !self.reports_state() {
            return Ok(Vec::new());
        }
        let reporter = text_of(reporter)?;
        let program = if cfg!(windows) {
            format!("\"{reporter}\"")
        } else {
            reporter.to_string()
        };
        Ok(vec![
            (
                REPORT_PATH_VARIABLE.to_string(),
                text_of(report)?.to_string(),
            ),
            (PROGRAM_VARIABLE.to_string(), program),
        ])
    }
}

/// Feather shows what an agent does with its own icon.
fn without_leading_signs(title: &str) -> &str {
    let is_sign = |character: char| {
        matches!(
            character,
            '*' | '·' | '•' | '∗' | '⋆' | '○' | '●' | '★' | '☆' | '⏺'
                | '◐'..='◓'
                | '✢'..='❋'
                | '\u{2800}'..='\u{28FF}'
                | '\u{FE0F}'
        )
    };
    let rest =
        title.trim_start_matches(|character: char| character.is_whitespace() || is_sign(character));
    // Without a space after it, a sign is part of a word, as in "*.rs".
    let cut = title.strip_suffix(rest).unwrap_or_default();
    if rest.is_empty() || cut.ends_with(char::is_whitespace) {
        rest
    } else {
        title
    }
}

const SHELL_PROGRAMS: [&str; 9] = [
    "bash",
    "cmd",
    "dash",
    "fish",
    "nu",
    "powershell",
    "pwsh",
    "sh",
    "zsh",
];

fn is_shell_program(program: &str) -> bool {
    let name = program
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    SHELL_PROGRAMS.contains(&name)
}

fn is_path(title: &str) -> bool {
    let mut characters = title.chars();
    let has_drive = characters
        .next()
        .is_some_and(|character| character.is_ascii_alphabetic())
        && characters.next() == Some(':')
        && matches!(characters.next(), Some('\\' | '/'));
    has_drive
        || title.starts_with(r"\\")
        || title == "~"
        || title.starts_with("~/")
        || title.starts_with(r"~\")
        // A command of an agent such as "/plan the change" is not a path.
        || (title.starts_with('/') && title.len() > 1 && !title.contains(char::is_whitespace))
}

fn is_title_of_shell(title: &str) -> bool {
    let title = title.strip_prefix("Administrator: ").unwrap_or(title);
    let is_name = matches!(
        title,
        "Windows PowerShell" | "PowerShell" | "Command Prompt"
    ) || (!title.contains(char::is_whitespace) && is_shell_program(title));
    // Git Bash writes these before its folder.
    let is_git_bash = ["MINGW32:", "MINGW64:", "MSYS:", "UCRT64:", "CLANG64:"]
        .iter()
        .any(|prefix| title.starts_with(prefix));
    // The line of a process, as Feather saved it before: "folder — powershell.exe".
    let is_process_line = title.split_once(" — ").is_some_and(|(_, process)| {
        process
            .split_whitespace()
            .next()
            .is_some_and(is_shell_program)
    });
    // A path covers "C:\...\cmd.exe - claude", which cmd shows while it runs a batch file.
    is_name || is_git_bash || is_process_line || is_path(title)
}

/// Windows PowerShell puts quotes around an argument and leaves those in it as they are, which would
/// end the argument there.
fn with_escaped_quotes(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    let mut backslashes = 0;
    for character in text.chars() {
        if character == '"' {
            escaped.extend(std::iter::repeat_n('\\', backslashes + 1));
        }
        backslashes = if character == '\\' {
            backslashes + 1
        } else {
            0
        };
        escaped.push(character);
    }
    escaped.extend(std::iter::repeat_n('\\', backslashes));
    escaped
}

/// An option with its value, or nothing.
fn flag(name: &str, value: Option<&str>) -> impl Iterator<Item = String> {
    value
        .into_iter()
        .flat_map(move |value| [name.to_string(), value.to_string()])
}

/// Codex runs a hook only after the user trusted its exact text, so the text is the same for every
/// terminal and version of Feather. What differs is in variables.
fn codex_hooks() -> String {
    let command = if cfg!(windows) {
        // Codex hands this to PowerShell or to cmd. `!NAME!` works in both, needs no quotes, and is
        // not replaced before Codex sees it. The full path keeps out a `cmd.exe` in the project.
        let windows = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        format!(r"{windows}\System32\cmd.exe /D /V:ON /C !{PROGRAM_VARIABLE}! {REPORT_ARGUMENT}")
    } else {
        format!("\"${PROGRAM_VARIABLE}\" {REPORT_ARGUMENT}")
    };
    // The values are TOML. Double quotes in an argument do not survive Windows PowerShell.
    let events = CODEX_EVENTS
        .map(|event| {
            format!(
                "{event}=[{{hooks=[{{type='command',command='{command}',timeout={REPORT_TIMEOUT}}}]}}]"
            )
        })
        .join(",");
    format!("hooks={{{events}}}")
}

fn text_of(path: &Path) -> Result<&str> {
    path.to_str()
        .with_context(|| format!("The path {} is not valid Unicode.", path.display()))
}

/// Ids come from files and go into a command line, so nothing else gets through.
pub fn is_conversation_id(id: &str) -> bool {
    id.len() <= LONGEST_CONVERSATION_ID
        && id.starts_with(|character: char| character.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
}

/// The line that starts a program in a shell that waits for input.
pub fn command_line(shell: ShellKind, program: &Path, arguments: &[String]) -> Result<String> {
    // Another shell than cmd hands the arguments of a batch file to cmd without quotes that hold
    // there, and cmd would run what stands behind such a character.
    let is_batch_file = program.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat")
    });
    if is_batch_file && shell != ShellKind::Cmd {
        for argument in arguments {
            ensure!(
                !argument.contains(['"', '%', '&', '|', '<', '>', '^']),
                "{} is a batch file, which cannot take {argument:?} as an argument.",
                program.display()
            );
        }
    }
    let mut line = String::new();
    // PowerShell takes a quoted path for a text otherwise.
    line.extend(shell.command_prefix());
    line.push_str(&quote(shell, text_of(program)?)?);
    for argument in arguments {
        line.push(' ');
        line.push_str(&quote(shell, argument)?);
    }
    Ok(line)
}

/// Clears the screen first, so that what the agent writes stands at the top. The shell does it
/// itself, because the console that Windows keeps for a terminal would write the old lines again
/// otherwise. What the shell says about a program that cannot start comes after it, and stays.
pub fn after_clearing_the_screen(shell: ShellKind, line: &str) -> String {
    let clear = match shell {
        ShellKind::PowerShell | ShellKind::Pwsh => "Clear-Host; ",
        ShellKind::Cmd => "cls & ",
        ShellKind::Nushell | ShellKind::Elvish | ShellKind::Xonsh => "clear; ",
        // Built into these shells, so it works without the programs of a system, as in Git Bash.
        ShellKind::Posix | ShellKind::Fish | ShellKind::Rc | ShellKind::Csh | ShellKind::Tcsh => {
            r"printf '\033[H\033[2J\033[3J'; "
        }
    };
    format!("{clear}{line}")
}

fn quote(shell: ShellKind, word: &str) -> Result<String> {
    ensure!(
        !word.chars().any(char::is_control),
        "A command line cannot have control characters."
    );
    if matches!(shell, ShellKind::PowerShell | ShellKind::Pwsh) && word.starts_with('~') {
        // PowerShell 7 would put the home folder there. A task may want that, and a name does not.
        return Ok(ShellKind::powershell_literal(word));
    }
    if shell != ShellKind::Cmd {
        return shell
            .try_quote(word)
            .map(|word| word.into_owned())
            .with_context(|| format!("The shell cannot take {word:?} as an argument."));
    }
    // `ShellKind::quote_cmd` is for a line that another program hands to cmd. In a line that is
    // typed, its `^"` would end the path of a program at the first space.
    ensure!(
        !word.contains(['"', '%']),
        "The shell cannot take {word:?} as an argument."
    );
    let is_plain = word.chars().all(|character| {
        character.is_alphanumeric() || matches!(character, '\\' | '/' | ':' | '.' | '-' | '_')
    });
    if is_plain {
        return Ok(word.to_string());
    }
    // One backslash before the closing quote would make it a part of the word.
    let backslashes = word.len() - word.trim_end_matches('\\').len();
    Ok(format!("\"{word}{}\"", "\\".repeat(backslashes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0b7f1c5e-3a52-4d0e-9d0a-2f6f1f8f6a11";

    fn agent(id: &str) -> &'static TerminalAgent {
        TerminalAgent::by_id(id).unwrap()
    }

    fn line(
        shell: ShellKind,
        program: &str,
        agent: &TerminalAgent,
        conversation: Option<&str>,
    ) -> String {
        let settings = Path::new(r"C:\Users\Ann Lee\terminal_agents\1.settings.json");
        let arguments = agent.arguments(conversation, settings, None).unwrap();
        command_line(shell, Path::new(program), &arguments).unwrap()
    }

    #[test]
    fn test_the_tools_come_before_the_settings_and_only_for_claude_code() {
        let settings = Path::new("1.settings.json");
        let tools = Path::new("1.mcp.json");
        assert_eq!(
            agent("claude")
                .arguments(Some(ID), settings, Some(tools))
                .unwrap(),
            [
                "--mcp-config",
                "1.mcp.json",
                "--settings",
                "1.settings.json",
                "--resume",
                ID
            ]
        );
        for agent in TerminalAgent::all() {
            let without = agent.arguments(Some(ID), settings, None).unwrap();
            let with = agent.arguments(Some(ID), settings, Some(tools)).unwrap();
            assert_eq!(with != without, agent.takes_code_tools(), "{}", agent.id);
        }
    }

    #[test]
    fn test_only_claude_code_has_sessions_in_the_background_to_join() {
        for agent in TerminalAgent::all() {
            match agent.join_arguments("671f77ee") {
                Ok(arguments) => {
                    assert_eq!(agent.id, "claude");
                    assert_eq!(arguments, ["attach", "671f77ee"]);
                }
                Err(_) => assert_ne!(agent.id, "claude"),
            }
        }
        assert!(agent("claude").join_arguments("--help").is_err());
    }

    #[test]
    fn test_the_line_of_claude_code_is_quoted_for_each_shell() {
        let program = r"C:\Users\Ann Lee\claude.exe";
        for shell in [ShellKind::PowerShell, ShellKind::Pwsh] {
            assert_eq!(
                line(shell, program, agent("claude"), Some(ID)),
                format!(
                    r"&'C:\Users\Ann Lee\claude.exe' --settings 'C:\Users\Ann Lee\terminal_agents\1.settings.json' --resume {ID}"
                )
            );
        }
        assert_eq!(
            line(ShellKind::Cmd, program, agent("claude"), None),
            r#""C:\Users\Ann Lee\claude.exe" --settings "C:\Users\Ann Lee\terminal_agents\1.settings.json""#
        );
        assert_eq!(
            line(ShellKind::Posix, "/opt/claude", agent("claude"), None),
            r#"/opt/claude --settings "C:\\Users\\Ann Lee\\terminal_agents\\1.settings.json""#
        );
    }

    #[test]
    fn test_a_plain_path_needs_no_quotes() {
        assert_eq!(
            line(
                ShellKind::Pwsh,
                r"C:\tools\gemini.cmd",
                agent("gemini"),
                None
            ),
            r"&C:\tools\gemini.cmd"
        );
        assert_eq!(
            line(
                ShellKind::Cmd,
                r"C:\tools (x86)\copilot.exe",
                agent("copilot"),
                Some(ID)
            ),
            format!(r#""C:\tools (x86)\copilot.exe" --session-id {ID}"#)
        );
    }

    #[test]
    fn test_codex_gets_its_hooks_before_the_conversation() {
        let arguments = agent("codex")
            .arguments(Some(ID), Path::new(""), None)
            .unwrap();
        assert_eq!(arguments.len(), 4);
        assert_eq!(arguments[0], "-c");
        assert_eq!(arguments[2..], ["resume".to_string(), ID.to_string()]);
        let hooks = &arguments[1];
        assert!(hooks.starts_with("hooks={UserPromptSubmit=[{hooks=[{type='command',command='"));
        assert_eq!(hooks.matches(REPORT_ARGUMENT).count(), CODEX_EVENTS.len());
        assert_eq!(hooks.matches('{').count(), hooks.matches('}').count());
        assert_eq!(hooks.matches('[').count(), hooks.matches(']').count());
        if cfg!(windows) {
            // These do not get through PowerShell and the `codex.cmd` of npm unchanged.
            assert!(!hooks.contains(['"', '%', '&', '^', '|', '<', '>']));
        }
        // The user trusts this text once.
        assert_eq!(
            agent("codex")
                .arguments(None, Path::new("other"), None)
                .unwrap()[1],
            *hooks
        );
    }

    #[test]
    fn test_an_agent_without_chosen_options_starts_as_before() {
        for agent in TerminalAgent::all() {
            let arguments = agent
                .option_arguments(&TerminalAgentOptions::default())
                .unwrap();
            assert!(arguments.is_empty());
        }
    }

    fn options(model: &str, effort: &str, mode: &str) -> TerminalAgentOptions {
        let option = |value: &str| (!value.is_empty()).then(|| value.to_string());
        TerminalAgentOptions {
            model: option(model),
            effort: option(effort),
            mode: option(mode),
            ..TerminalAgentOptions::default()
        }
    }

    #[test]
    fn test_each_agent_gets_the_options_in_its_own_words() {
        for (id, chosen, expected) in [
            (
                "claude",
                options("opus", "high", "plan"),
                "--model opus --effort high --permission-mode plan",
            ),
            (
                "codex",
                options("gpt-5", "high", "workspace-write"),
                "--model gpt-5 -c model_reasoning_effort=high --sandbox workspace-write",
            ),
            (
                "codex",
                options("", "", "never"),
                "--ask-for-approval never",
            ),
            (
                "copilot",
                options("auto", "low", "autopilot"),
                "--model=auto --effort=low --mode=autopilot",
            ),
            (
                "gemini",
                options("flash", "", "auto_edit"),
                "--model flash --approval-mode auto_edit",
            ),
        ] {
            let arguments = agent(id).option_arguments(&chosen).unwrap();
            assert_eq!(arguments.join(" "), expected, "{id}");
        }
    }

    #[test]
    fn test_an_option_that_an_agent_does_not_have_is_said() {
        for (id, chosen, part) in [
            ("gemini", options("", "high", ""), "the effort"),
            ("opencode", options("some/model", "", ""), "the model"),
            ("opencode", options("", "", "plan"), "the mode"),
            ("codex", options("", "", "plan"), "no mode \"plan\""),
            (
                "claude",
                options("--dangerously-skip-permissions", "", ""),
                "cannot be the model",
            ),
        ] {
            let error = agent(id).option_arguments(&chosen).unwrap_err();
            let error = error.to_string();
            assert!(error.contains(part), "{id}: {error}");
        }
        let empty = TerminalAgentOptions {
            model: Some(" ".to_string()),
            ..TerminalAgentOptions::default()
        };
        for agent in TerminalAgent::all() {
            assert!(agent.option_arguments(&empty).unwrap().is_empty());
        }
    }

    #[test]
    fn test_only_claude_code_takes_a_name_and_more_folders() {
        let named = TerminalAgentOptions {
            name: Some("Fix the login".to_string()),
            ..options("opus", "", "plan")
        };
        let with_folders = TerminalAgentOptions {
            more_folders: vec![PathBuf::from("/tasks"), PathBuf::from("/more notes")],
            ..TerminalAgentOptions::default()
        };
        assert_eq!(
            agent("claude").option_arguments(&named).unwrap(),
            [
                "--model",
                "opus",
                "--permission-mode",
                "plan",
                "--name",
                "Fix the login"
            ]
        );
        assert_eq!(
            agent("claude").option_arguments(&with_folders).unwrap(),
            ["--add-dir", "/tasks", "--add-dir", "/more notes"]
        );
        for agent in TerminalAgent::all()
            .iter()
            .filter(|agent| agent.id != "claude")
        {
            for options in [&named, &with_folders] {
                assert!(agent.option_arguments(options).is_err(), "{}", agent.id);
            }
        }
        let named_like_an_option = TerminalAgentOptions {
            name: Some("--dangerously-skip-permissions".to_string()),
            ..TerminalAgentOptions::default()
        };
        assert!(
            agent("claude")
                .option_arguments(&named_like_an_option)
                .is_err()
        );
    }

    #[test]
    fn test_free_text_stays_one_argument() {
        let line = |shell, program: &str, name: &str, folder: &str| {
            let options = TerminalAgentOptions {
                name: Some(name.to_string()),
                more_folders: vec![PathBuf::from(folder)],
                ..TerminalAgentOptions::default()
            };
            let mut arguments = agent("claude").option_arguments(&options).unwrap();
            arguments.extend(["--settings".to_string(), "s.json".to_string()]);
            command_line(shell, Path::new(program), &arguments)
        };
        for shell in [ShellKind::Pwsh, ShellKind::PowerShell] {
            assert_eq!(
                line(
                    shell,
                    "claude.exe",
                    "x\u{2019}; calc; \u{2019}y",
                    "D:\\R\u{2019}D"
                )
                .unwrap(),
                "&claude.exe --name 'x\u{2019}\u{2019}; calc; \u{2019}\u{2019}y' --add-dir \
                 'D:\\R\u{2019}\u{2019}D' --settings s.json"
            );
            assert_eq!(
                line(shell, "claude.exe", "#12", "D:\\tasks").unwrap(),
                "&claude.exe --name '#12' --add-dir D:\\tasks --settings s.json"
            );
        }
        for (name, folder, expected) in [
            ("~", "D:\\tasks", "--name '~' --add-dir D:\\tasks"),
            ("~/x", "~\\it's", "--name '~/x' --add-dir '~\\it''s'"),
        ] {
            assert_eq!(
                line(ShellKind::Pwsh, "claude.exe", name, folder).unwrap(),
                format!("&claude.exe {expected} --settings s.json")
            );
        }
        for name in ["x&calc", "%PATH%", "a \" b", "a|b", "a>b", "a^b"] {
            for program in ["claude.cmd", "claude.BAT"] {
                let error = line(ShellKind::Pwsh, program, name, "D:\\tasks").unwrap_err();
                assert!(error.to_string().contains("batch file"), "{error}");
            }
            assert!(line(ShellKind::Pwsh, "claude.exe", name, "D:\\tasks").is_ok());
        }
        assert_eq!(
            line(ShellKind::Cmd, "claude.cmd", "x&calc \\", "D:\\a b\\").unwrap(),
            "claude.cmd --name \"x&calc \\\\\" --add-dir \"D:\\a b\\\\\" --settings s.json"
        );
    }

    #[test]
    fn test_a_prompt_is_an_argument_only_where_it_arrives_unchanged() {
        let program = Path::new("/tools/claude.exe");
        let prompt = "--fix \"C:\\my dir\\\"\nand look in C:\\logs\\";
        let argument =
            |shell, prompt: &str| agent("claude").prompt_argument(prompt, shell, program);

        let pwsh = argument(ShellKind::Pwsh, prompt).unwrap();
        assert_eq!(pwsh.text, "-- $env:FEATHER_AGENT_PROMPT");
        assert_eq!(
            pwsh.variable,
            ("FEATHER_AGENT_PROMPT".to_string(), prompt.to_string())
        );
        // As `CommandLineToArgvW` reads it back.
        assert_eq!(
            argument(ShellKind::PowerShell, prompt).unwrap().variable.1,
            "--fix \\\"C:\\my dir\\\\\\\"\nand look in C:\\logs\\\\"
        );

        assert_eq!(argument(ShellKind::Cmd, prompt), None);
        assert_eq!(argument(ShellKind::Posix, prompt), None);
        assert_eq!(argument(ShellKind::Pwsh, " doctor "), None);
        let long = "long ".repeat(LONGEST_PROMPT_ARGUMENT);
        assert_eq!(argument(ShellKind::Pwsh, &long), None);
        for script in ["/npm/claude.cmd", "/npm/claude.ps1"] {
            assert_eq!(
                agent("claude").prompt_argument(prompt, ShellKind::Pwsh, Path::new(script)),
                None
            );
        }
        assert_eq!(
            agent("codex").prompt_argument(prompt, ShellKind::Pwsh, program),
            None
        );
    }

    #[test]
    fn test_the_quotes_of_the_codex_hooks_are_kept() {
        let arguments = ["hooks={Stop=[{command='a b'}]}".to_string()];
        let line = |shell| command_line(shell, Path::new("codex"), &arguments).unwrap();
        assert_eq!(
            line(ShellKind::PowerShell),
            "&codex 'hooks={Stop=[{command=''a b''}]}'"
        );
        assert_eq!(
            line(ShellKind::Cmd),
            "codex \"hooks={Stop=[{command='a b'}]}\""
        );
    }

    #[test]
    fn test_the_settings_of_claude_code_only_add_hooks_and_the_given_rules() {
        let reporter = Path::new(r"C:\Program Files\Feather IDE\feathercode.exe");
        let settings = |allowed_tools: &[String]| -> serde_json::Value {
            let settings = agent("claude").settings(reporter, allowed_tools);
            serde_json::from_str(&settings.unwrap().unwrap()).unwrap()
        };
        let rules = ["mcp__feather__get_file_problems".to_string()];
        let with_rules = settings(&rules);
        assert_eq!(with_rules.as_object().unwrap().len(), 2);
        assert_eq!(with_rules["permissions"], json!({ "allow": rules }));
        let settings = settings(&[]);
        assert_eq!(with_rules["hooks"], settings["hooks"]);
        assert_eq!(settings.as_object().unwrap().len(), 1);
        let hooks = settings["hooks"].as_object().unwrap();
        assert_eq!(hooks.len(), CLAUDE_EVENTS.len());
        for groups in hooks.values() {
            let handler = &groups[0]["hooks"][0];
            assert_eq!(handler["command"], reporter.to_str().unwrap());
            assert_eq!(handler["args"], json!([REPORT_ARGUMENT]));
        }
        assert_eq!(hooks["PreToolUse"][0]["matcher"], "AskUserQuestion");
        assert_eq!(hooks["PostToolUse"][0]["hooks"][0]["async"], true);
        assert!(hooks["Stop"][0]["hooks"][0].get("async").is_none());
        assert!(agent("codex").settings(reporter, &rules).unwrap().is_none());
    }

    #[test]
    fn test_an_id_that_is_no_id_never_reaches_a_command_line() {
        for id in [
            "",
            "--dangerously-skip-permissions",
            "a b",
            "a;b",
            "a\rb",
            "$(x)",
        ] {
            assert!(!is_conversation_id(id), "{id:?}");
            for agent in ["claude", "codex", "copilot"] {
                assert!(
                    TerminalAgent::by_id(agent)
                        .unwrap()
                        .arguments(Some(id), Path::new("settings"), None)
                        .is_err()
                );
            }
        }
        assert!(is_conversation_id(ID));
        for shell in [ShellKind::Pwsh, ShellKind::Cmd, ShellKind::Posix] {
            assert!(command_line(shell, Path::new("claude"), &["a\rb".to_string()]).is_err());
        }
        assert!(command_line(ShellKind::Cmd, Path::new(r"C:\%x%\claude.exe"), &[]).is_err());
    }

    #[test]
    fn test_the_screen_is_cleared_before_the_agent_in_each_shell() {
        for (shell, expected) in [
            (ShellKind::PowerShell, "Clear-Host; &claude"),
            (ShellKind::Pwsh, "Clear-Host; &claude"),
            (ShellKind::Cmd, "cls & claude"),
            (ShellKind::Posix, r"printf '\033[H\033[2J\033[3J'; claude"),
        ] {
            let line = command_line(shell, Path::new("claude"), &[]).unwrap();
            assert_eq!(after_clearing_the_screen(shell, &line), expected);
        }
    }

    #[test]
    fn test_what_a_shell_says_is_no_title_of_an_agent() {
        let agent = agent("claude");
        for title in [
            "",
            "Terminal",
            "Claude Code in Terminal",
            "powershell.exe",
            "pwsh",
            "Windows PowerShell",
            "Administrator: Windows PowerShell",
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            r"C:\WINDOWS\system32\cmd.exe",
            r#"C:\WINDOWS\system32\cmd.exe - claude.cmd  --settings "C:\a.json""#,
            r"Administrator: C:\WINDOWS\system32\cmd.exe",
            r"C:\Users\Ann Lee\shop",
            "MINGW64:/c/Users/Ann/shop",
            "/usr/bin/bash",
            "~/shop",
            "shop — powershell.exe",
            "shop — bash --login -i",
        ] {
            assert_eq!(agent.title_from_agent(title), None, "{title:?}");
        }
        for (title, shown) in [
            ("✳ Claude Code", "Claude Code"),
            ("⠋ Fix the login", "Fix the login"),
            ("✳️ Ready", "Ready"),
            ("· ✶ Refactor", "Refactor"),
            ("*.rs cleanup", "*.rs cleanup"),
        ] {
            assert_eq!(agent.title_from_agent(title), Some(shown), "{title:?}");
        }
        assert_eq!(agent.title_from_agent("✳ "), None);
        for title in [
            "Fix the bash script",
            "/plan the change",
            "shop — fix the tests",
            "Update cmd.exe handling",
        ] {
            assert_eq!(agent.title_from_agent(title), Some(title));
        }
        assert_eq!(agent.title_from_agent(" Fix it "), Some("Fix it"));
    }

    #[test]
    fn test_ids_and_commands_are_different() {
        for (index, agent) in AGENTS.iter().enumerate() {
            for other in &AGENTS[index + 1..] {
                assert_ne!(agent.id, other.id);
                assert_ne!(agent.command, other.command);
            }
        }
    }
}
