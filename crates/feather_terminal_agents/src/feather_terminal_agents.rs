//! The coding agents that run in a terminal: how they are found, how they start, how they continue
//! a conversation, and how they tell Feather what they do.

mod find;
mod report;

pub use find::{candidates, is_below, program_extensions};
pub use report::{AgentReport, REPORT_PATH_VARIABLE, ReportedState, run_if_invoked};

use anyhow::{Context as _, Result, ensure};
use icons::IconName;
use report::REPORT_ARGUMENT;
use serde_json::json;
use std::path::Path;
use util::shell::ShellKind;

const PROGRAM_VARIABLE: &str = "FEATHER_AGENT_PROGRAM";
/// Seconds. Writing a report takes much less, and an agent waits for it.
const REPORT_TIMEOUT: u64 = 5;
const LONGEST_CONVERSATION_ID: usize = 128;

/// https://code.claude.com/docs/en/hooks. Claude Code warns at each start about an event that its
/// version does not know, so only old events are here. `ExitPlanMode` is not named on purpose:
/// naming it in a matcher changes what `/plan` does.
const CLAUDE_EVENTS: [ClaudeEvent; 10] = [
    ClaudeEvent::new("SessionStart"),
    ClaudeEvent::new("UserPromptSubmit"),
    ClaudeEvent::for_matcher("PreToolUse", "AskUserQuestion"),
    ClaudeEvent::new("PermissionRequest"),
    ClaudeEvent::in_background("PostToolUse"),
    ClaudeEvent::in_background("PostToolUseFailure"),
    ClaudeEvent::for_matcher(
        "Notification",
        "permission_prompt|elicitation_dialog|elicitation_url_dialog|idle_prompt",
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
        kind: Kind::OnlyStarts,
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
        kind: Kind::OnlyStarts,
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
    OnlyStarts,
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

/// What a preset chooses for an agent in a terminal. The agent knows the names, not Feather.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalAgentOptions {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<String>,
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

    /// The settings file for one run. The settings and hooks of the user stay in force, because
    /// Claude Code merges the hooks of all its settings.
    pub fn settings(&self, reporter: &Path) -> Result<Option<String>> {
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
        Ok(Some(serde_json::to_string_pretty(
            &json!({ "hooks": hooks }),
        )?))
    }

    /// `settings_path` is the file with the text of `settings`.
    pub fn arguments(
        &self,
        conversation: Option<&str>,
        settings_path: &Path,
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
                let mut arguments = vec![
                    "--settings".to_string(),
                    text_of(settings_path)?.to_string(),
                ];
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
            Kind::OnlyStarts => Vec::new(),
        })
    }

    /// The arguments for what a preset chooses. They come before those of `arguments`.
    pub fn option_arguments(&self, options: &TerminalAgentOptions) -> Result<Vec<String>> {
        ensure!(
            *options == TerminalAgentOptions::default(),
            "Feather cannot choose the model, the effort or the mode of {} in a terminal yet.",
            self.name
        );
        Ok(Vec::new())
    }

    /// The variables that the hooks of the agent inherit from the terminal.
    pub fn environment(&self, report: &Path, reporter: &Path) -> Result<Vec<(String, String)>> {
        if !matches!(self.kind, Kind::Claude | Kind::Codex) {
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

fn quote(shell: ShellKind, word: &str) -> Result<String> {
    ensure!(
        !word.chars().any(char::is_control),
        "A command line cannot have control characters."
    );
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
    Ok(if is_plain {
        word.to_string()
    } else {
        format!("\"{word}\"")
    })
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
        let arguments = agent.arguments(conversation, settings).unwrap();
        command_line(shell, Path::new(program), &arguments).unwrap()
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
        let arguments = agent("codex").arguments(Some(ID), Path::new("")).unwrap();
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
            agent("codex").arguments(None, Path::new("other")).unwrap()[1],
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
    fn test_the_settings_of_claude_code_only_add_hooks() {
        let reporter = Path::new(r"C:\Program Files\Feather IDE\feathercode.exe");
        let settings = agent("claude").settings(reporter).unwrap().unwrap();
        let settings: serde_json::Value = serde_json::from_str(&settings).unwrap();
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
        assert!(agent("codex").settings(reporter).unwrap().is_none());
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
                        .arguments(Some(id), Path::new("settings"))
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
    fn test_ids_and_commands_are_different() {
        for (index, agent) in AGENTS.iter().enumerate() {
            for other in &AGENTS[index + 1..] {
                assert_ne!(agent.id, other.id);
                assert_ne!(agent.command, other.command);
            }
        }
    }
}
