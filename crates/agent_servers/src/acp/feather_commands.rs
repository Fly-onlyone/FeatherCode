//! Which programs below the process of an agent are commands that the agent ran, such as a server
//! it left running, and which are its own parts and its tool servers.

use acp_thread::RunningCommand;
use collections::{HashMap, HashSet};
use gpui::{App, Task};
use std::sync::{Arc, Mutex, PoisonError};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

const MAX_NAME_CHARACTERS: usize = 80;
const SHELLS: [&str; 15] = [
    "ash",
    "bash",
    "busybox",
    "cmd",
    "csh",
    "dash",
    "elvish",
    "fish",
    "ksh",
    "nu",
    "powershell",
    "pwsh",
    "sh",
    "tcsh",
    "zsh",
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ProcessInfo {
    pub id: u32,
    pub parent: Option<u32>,
    /// Seconds since 1970, or 0 when the system does not tell it.
    pub started: u64,
    pub name: String,
    pub command: Vec<String>,
}

/// Windows gives the id of an ended process to a new one, so an id alone names no process.
type ProcessKey = (u32, u64);

impl ProcessInfo {
    fn key(&self) -> ProcessKey {
        (self.id, self.started)
    }

    fn program(&self) -> &str {
        program_name(&self.name)
    }

    fn is_shell(&self) -> bool {
        is_shell(&self.name)
    }

    /// Windows starts one for every program that has a console of its own.
    fn is_console_host(&self) -> bool {
        matches!(
            self.program().to_lowercase().as_str(),
            "conhost" | "openconsole"
        )
    }

    /// What the process was asked to do, without the shell around it.
    fn script(&self) -> Option<String> {
        self.is_shell()
            .then(|| shell_script(&self.command))
            .flatten()
    }

    fn is_command_tool_server(&self) -> bool {
        let script = self.script();
        let words = match &script {
            Some(script) => script.split_whitespace().map(str::to_owned).collect(),
            None => self.command.clone(),
        };
        words.iter().any(|word| word.to_lowercase().contains("mcp")) || runs_package(&words)
    }

    /// Like `is_command_tool_server` for a program that is no shell. The agent itself gets options
    /// such as `--mcp-config`, and everything it runs would be below a tool server then.
    fn is_program_tool_server(&self) -> bool {
        let mut follows_option = false;
        for word in &self.command {
            let is_option = word.starts_with('-');
            let names_program =
                !is_option && !follows_option && !word.contains(|c: char| c == '{' || c == '\n');
            if names_program && word.to_lowercase().contains("mcp") {
                return true;
            }
            follows_option = word.starts_with("--") && !word.contains('=');
        }
        false
    }

    fn command_line(&self) -> Option<String> {
        let (program, arguments) = self.command.split_first()?;
        Some(
            std::iter::once(program_name(program))
                .chain(arguments.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" "),
        )
    }
}

/// `C:\Program Files\nodejs\node.exe` becomes `node`.
fn program_name(path: &str) -> &str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match name
        .len()
        .checked_sub(4)
        .and_then(|end| name.split_at_checked(end))
    {
        Some((stem, extension)) if extension.eq_ignore_ascii_case(".exe") => stem,
        _ => name,
    }
}

fn is_shell(name: &str) -> bool {
    let program = program_name(name).trim_start_matches('-').to_lowercase();
    SHELLS.contains(&program.as_str())
}

/// `npx -y package` and `uvx package` are how tool servers are usually started.
fn runs_package(words: &[String]) -> bool {
    let programs = words.iter().take(3).map(|word| {
        program_name(word.trim_matches(['"', '\'']))
            .trim_end_matches(".cmd")
            .trim_end_matches("-cli.js")
            .to_lowercase()
    });
    let accepts_download = words.iter().any(|word| word == "-y" || word == "--yes");
    for program in programs {
        if program == "uvx" || (program == "npx" && accepts_download) {
            return true;
        }
    }
    false
}

/// The script in the arguments of a shell. `None` when the shell gets it another way, for example
/// in a variable or encoded.
fn shell_script(command: &[String]) -> Option<String> {
    let (program, arguments) = command.split_first()?;
    let program = program_name(program).trim_start_matches('-').to_lowercase();
    let is_powershell = matches!(program.as_str(), "powershell" | "pwsh");
    let position = arguments.iter().position(|argument| {
        let argument = argument.to_lowercase();
        if program == "cmd" {
            argument == "/c" || argument == "/k"
        } else if is_powershell {
            matches!(argument.as_str(), "-c" | "-command" | "-f" | "-file")
        } else {
            // `-lc` and `-ic` give a script as well.
            argument.starts_with('-') && !argument.starts_with("--") && argument.ends_with('c')
        }
    })?;
    let script = if program == "cmd" || is_powershell {
        arguments.get(position + 1..)?.join(" ")
    } else {
        arguments.get(position + 1)?.clone()
    };

    // Claude Code hands its PowerShell scripts over in a variable and starts this instead.
    if script.contains("$__claudeCodeScript") {
        return None;
    }
    // It wraps a Bash command as `source <snapshot> && … && { eval '<command>' < /dev/null; }`.
    if let Some((_, quoted)) = script.split_once("eval '") {
        return non_empty(unquote(&format!("'{quoted}")));
    }
    let script = script.trim();
    // Codex sets the output encoding of PowerShell first.
    let script = match script.strip_prefix("[Console]::OutputEncoding") {
        Some(rest) => rest.split_once(';').map_or(script, |(_, rest)| rest),
        None => script,
    };
    non_empty(script.trim().trim_matches('"').to_owned())
}

/// Reads one word of a POSIX shell that starts with a quote.
fn unquote(text: &str) -> String {
    let mut word = String::new();
    let mut quote = None;
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        match (quote, character) {
            (Some(open), character) if character == open => quote = None,
            (Some('\''), character) => word.push(character),
            (_, '\\') => word.extend(characters.next()),
            (Some(_), character) => word.push(character),
            (None, '\'' | '"') => quote = Some(character),
            (None, character) if character.is_whitespace() || character == ';' => break,
            (None, character) => word.push(character),
        }
    }
    word
}

fn non_empty(text: String) -> Option<String> {
    (!text.trim().is_empty()).then_some(text)
}

fn shorten(name: &str) -> String {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    // The ellipsis is a character too.
    util::truncate_and_trailoff(&name, MAX_NAME_CHARACTERS - 1)
}

/// Remembers which processes belong to the agent itself.
#[derive(Default)]
pub(super) struct CommandTracker {
    had_turn: bool,
    helpers: HashSet<ProcessKey>,
}

/// The process of an agent. `members` are the processes that the system counts to it, where the
/// system can tell: they include programs whose parent has ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct AgentRoot {
    pub id: u32,
    pub members: Vec<u32>,
}

impl CommandTracker {
    /// Call it with the processes at the start of a turn: what is there now was not started by the
    /// turn. Commands of earlier turns stay commands. `last_turn_ended` is the time when no turn
    /// was left running, and `None` while another one still runs.
    pub fn turn_started(
        &mut self,
        root: &AgentRoot,
        processes: &[ProcessInfo],
        last_turn_ended: Option<u64>,
    ) {
        let tree = ProcessTree::new(processes);
        let mut commands = HashSet::default();
        if self.had_turn {
            for command in self.top_processes(root, &tree) {
                // A tool server of a session that was opened between two turns can be started
                // through a shell. The times have whole seconds.
                let started_between_turns =
                    last_turn_ended.is_some_and(|ended| command.started > ended + 1);
                if !started_between_turns {
                    commands.insert(command.key());
                    commands.extend(tree.below(command).iter().map(|process| process.key()));
                }
            }
        }
        self.had_turn = true;
        self.helpers = processes
            .iter()
            .map(ProcessInfo::key)
            .filter(|key| !commands.contains(key))
            .collect();
    }

    pub fn commands(&self, root: &AgentRoot, processes: &[ProcessInfo]) -> Vec<RunningCommand> {
        if !self.had_turn {
            return Vec::new();
        }
        let tree = ProcessTree::new(processes);
        self.top_processes(root, &tree)
            .into_iter()
            .map(|process| RunningCommand {
                process_id: process.id,
                name: shorten(&command_name(process, &tree)).into(),
            })
            .collect()
    }

    /// The topmost process of each command.
    fn top_processes<'a>(&self, root: &AgentRoot, tree: &ProcessTree<'a>) -> Vec<&'a ProcessInfo> {
        let Some(root_process) = tree.by_id.get(&root.id).copied() else {
            return Vec::new();
        };
        let mut found = Vec::new();
        let mut seen = HashSet::from_iter([root_process.id]);
        let mut remaining = vec![(root_process, false)];
        while let Some((parent, below_tool_server)) = remaining.pop() {
            for child in tree.children_of(parent).iter().copied() {
                if !seen.insert(child.id) {
                    continue;
                }
                if child.is_shell() && !self.helpers.contains(&child.key()) {
                    if !below_tool_server && !child.is_command_tool_server() {
                        found.push(child);
                    }
                    seen.extend(tree.below(child).iter().map(|process| process.id));
                    continue;
                }
                let below_tool_server =
                    below_tool_server || (!child.is_shell() && child.is_program_tool_server());
                remaining.push((child, below_tool_server));
            }
        }

        // A shell that ends leaves its background programs without a parent. While a command that
        // is older still runs, such a program is a part of it: Git Bash replaces its processes.
        let oldest = found.iter().map(|process| process.started).min();
        for id in &root.members {
            let Some(process) = tree.by_id.get(id).copied() else {
                continue;
            };
            if tree.parent_of(process).is_some()
                || seen.contains(&process.id)
                || self.helpers.contains(&process.key())
                || process.is_console_host()
                || process.is_command_tool_server()
                || oldest.is_some_and(|oldest| oldest <= process.started)
            {
                continue;
            }
            found.push(process);
        }
        found.sort_by_key(|process| process.key());
        found
    }
}

/// A tracker for a connection that talks to its process directly.
#[derive(Clone, Default)]
pub(super) struct CommandWatch(Arc<Mutex<CommandTracker>>);

impl CommandWatch {
    pub fn turn_starts(&self, root: Option<AgentRoot>, cx: &App) {
        let Some(root) = root else {
            return;
        };
        let tracker = self.0.clone();
        cx.background_executor()
            .spawn(async move {
                let processes = processes_of(&root);
                tracker
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .turn_started(&root, &processes, None);
            })
            .detach();
    }

    pub fn running(&self, root: Option<AgentRoot>, cx: &App) -> Task<Vec<RunningCommand>> {
        let Some(root) = root else {
            return Task::ready(Vec::new());
        };
        let tracker = self.0.clone();
        cx.background_executor().spawn(async move {
            let processes = processes_of(&root);
            tracker
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .commands(&root, &processes)
        })
    }
}

/// The commands of an agent that runs in a terminal, below the shell of the terminal.
#[derive(Clone, Default)]
pub struct TerminalCommands(CommandWatch);

impl TerminalCommands {
    pub fn turn_starts(&self, shell_process_id: Option<u32>, cx: &App) {
        self.0.turn_starts(root_of(shell_process_id), cx);
    }

    pub fn running(&self, shell_process_id: Option<u32>, cx: &App) -> Task<Vec<RunningCommand>> {
        self.0.running(root_of(shell_process_id), cx)
    }
}

fn root_of(process_id: Option<u32>) -> Option<AgentRoot> {
    process_id.map(|id| AgentRoot {
        id,
        members: Vec::new(),
    })
}

fn command_name(process: &ProcessInfo, tree: &ProcessTree) -> String {
    if let Some(script) = process.script() {
        return script;
    }
    if !process.is_shell() {
        return process
            .command_line()
            .unwrap_or_else(|| process.program().to_owned());
    }
    let mut below = tree.below(process);
    below.retain(|child| !child.is_console_host());
    below
        .iter()
        .find_map(|child| {
            if child.is_shell() {
                child.script()
            } else {
                child.command_line()
            }
        })
        .unwrap_or_else(|| {
            below
                .iter()
                .rfind(|child| child.is_shell())
                .copied()
                .unwrap_or(process)
                .program()
                .to_owned()
        })
}

struct ProcessTree<'a> {
    by_id: HashMap<u32, &'a ProcessInfo>,
    children: HashMap<u32, Vec<&'a ProcessInfo>>,
}

impl<'a> ProcessTree<'a> {
    fn new(processes: &'a [ProcessInfo]) -> Self {
        let mut tree = Self {
            by_id: processes
                .iter()
                .map(|process| (process.id, process))
                .collect(),
            children: HashMap::default(),
        };
        for process in processes {
            if let Some(parent) = tree.parent_of(process) {
                tree.children.entry(parent.id).or_default().push(process);
            }
        }
        tree
    }

    /// The recorded parent, unless it has ended and its id belongs to a younger process now.
    fn parent_of(&self, process: &ProcessInfo) -> Option<&'a ProcessInfo> {
        let parent = self.by_id.get(&process.parent?).copied()?;
        let is_older =
            parent.started == 0 || process.started == 0 || parent.started <= process.started;
        (is_older && parent.id != process.id).then_some(parent)
    }

    fn children_of(&self, process: &ProcessInfo) -> &[&'a ProcessInfo] {
        self.children.get(&process.id).map_or(&[], Vec::as_slice)
    }

    fn below(&self, process: &ProcessInfo) -> Vec<&'a ProcessInfo> {
        let mut below: Vec<&'a ProcessInfo> = Vec::new();
        let mut seen = HashSet::from_iter([process.id]);
        let mut remaining = self.children_of(process).to_vec();
        while let Some(child) = remaining.pop() {
            if seen.insert(child.id) {
                below.push(child);
                remaining.extend(self.children_of(child));
            }
        }
        below
    }
}

/// Lists the processes of an agent. It asks the system about every process and can take tens of
/// milliseconds, so call it on a background thread.
pub(super) fn processes_of(root: &AgentRoot) -> Vec<ProcessInfo> {
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().without_tasks(),
    );
    let read = |system: &System, id: Pid| {
        let process = system.process(id)?;
        Some(ProcessInfo {
            id: id.as_u32(),
            parent: process.parent().map(Pid::as_u32),
            started: process.start_time(),
            name: process.name().to_string_lossy().into_owned(),
            command: process
                .cmd()
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect(),
        })
    };
    let all = system
        .processes()
        .keys()
        .filter_map(|id| read(&system, *id))
        .collect::<Vec<_>>();
    let tree = ProcessTree::new(&all);
    let mut related = root
        .members
        .iter()
        .filter_map(|id| tree.by_id.get(id).copied())
        .chain(tree.by_id.get(&root.id).copied())
        .flat_map(|process| {
            std::iter::once(process.id).chain(tree.below(process).into_iter().map(|child| child.id))
        })
        .collect::<Vec<_>>();
    related.sort_unstable();
    related.dedup();

    let related = related.into_iter().map(Pid::from_u32).collect::<Vec<_>>();
    // The command lines come from the memory of each process, so only the few that matter are read.
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&related),
        true,
        ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .without_tasks(),
    );
    related
        .into_iter()
        .filter_map(|id| read(&system, id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASH: &str = r"C:\Program Files\Git\bin\bash.exe";

    fn process(id: u32, parent: u32, started: u64, command: &[&str]) -> ProcessInfo {
        ProcessInfo {
            id,
            parent: Some(parent),
            started,
            name: command[0]
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or_default()
                .to_owned(),
            command: command.iter().map(|word| word.to_string()).collect(),
        }
    }

    fn root() -> AgentRoot {
        AgentRoot {
            id: 10,
            members: Vec::new(),
        }
    }

    /// The shell wrapper, npx with a shell of its own, the adapter, and Claude Code.
    fn agent() -> Vec<ProcessInfo> {
        vec![
            process(10, 1, 100, &["cmd.exe", "/C", "npx -y @example/agent-acp"]),
            process(
                11,
                10,
                100,
                &["node.exe", "npx-cli.js", "-y", "@example/agent-acp"],
            ),
            process(12, 11, 101, &["cmd.exe", "/d", "/s", "/c", "agent-acp"]),
            process(13, 12, 101, &["node.exe", "agent-acp/dist/index.js"]),
            process(
                14,
                13,
                102,
                &["claude.exe", "--mcp-config", "{\"mcpServers\":{}}"],
            ),
            process(15, 14, 103, &["cmd.exe", "/c", "tools.cmd"]),
        ]
    }

    fn started() -> CommandTracker {
        let mut tracker = CommandTracker::default();
        tracker.turn_started(&root(), &agent(), None);
        tracker
    }

    fn with(more: Vec<ProcessInfo>) -> Vec<ProcessInfo> {
        agent().into_iter().chain(more).collect()
    }

    fn names(tracker: &CommandTracker, processes: &[ProcessInfo]) -> Vec<(u32, String)> {
        tracker
            .commands(&root(), processes)
            .into_iter()
            .map(|command| (command.process_id, command.name.to_string()))
            .collect()
    }

    fn dev_server() -> Vec<ProcessInfo> {
        let script = "source /c/Users/me/.claude/shell-snapshots/snapshot.sh 2>/dev/null || true \
            && { eval 'npm run dev -- --title '\"'\"'my app'\"'\"'' < /dev/null; } \
            && pwd -P >| /tmp/claude-cwd";
        vec![
            process(20, 14, 200, &[BASH, "-c", script]),
            process(21, 20, 200, &["bash.exe", "-c", script]),
            process(22, 21, 201, &["node.exe", "npm-cli.js", "run", "dev"]),
            process(23, 22, 202, &["cmd.exe", "/d", "/s", "/c", "vite"]),
            process(24, 23, 202, &["node.exe", "vite.js"]),
        ]
    }

    #[test]
    fn a_dev_server_is_one_command() {
        let tracker = started();
        assert!(names(&tracker, &agent()).is_empty());
        assert_eq!(
            names(&tracker, &with(dev_server())),
            [(20, "npm run dev -- --title 'my app'".to_owned())]
        );
        // The command ended.
        assert!(names(&tracker, &agent()).is_empty());
    }

    #[test]
    fn a_command_stays_one_in_later_turns() {
        let mut tracker = started();
        let processes = with(dev_server());
        tracker.turn_started(&root(), &processes, Some(250));
        tracker.turn_started(&root(), &processes, None);
        assert_eq!(names(&tracker, &processes).len(), 1);
    }

    #[test]
    fn nothing_is_a_command_before_the_first_turn() {
        assert!(names(&CommandTracker::default(), &with(dev_server())).is_empty());
    }

    #[test]
    fn a_tool_server_that_starts_late_is_no_command() {
        let tracker = started();
        let processes = with(vec![
            process(
                30,
                14,
                200,
                &["cmd.exe", "/c", "npx", "-y", "@example/files"],
            ),
            process(31, 30, 200, &["node.exe", "files.js"]),
            process(32, 14, 200, &["cmd.exe", "/c", "node", "my-mcp-server.js"]),
            process(
                33,
                14,
                200,
                &["cmd.exe", "/d", "/s", "/c", "\"uvx browser-tools\""],
            ),
            process(34, 14, 200, &["node.exe", "C:/tools/mcp/server.js"]),
            process(35, 34, 210, &["cmd.exe", "/c", "dir"]),
            process(36, 14, 200, &["python.exe", "tools.py"]),
        ]);
        assert!(names(&tracker, &processes).is_empty());
    }

    #[test]
    fn a_second_session_is_no_command_but_its_commands_are() {
        let mut tracker = started();
        let second_session = with(vec![
            process(40, 13, 300, &["claude.exe"]),
            process(41, 40, 301, &["cmd.exe", "/c", "notes.cmd"]),
        ]);
        // The session was opened after the first turn had ended, and its tool server with it.
        tracker.turn_started(&root(), &second_session, Some(250));
        assert!(names(&tracker, &second_session).is_empty());

        let mut processes = second_session;
        processes.push(process(
            42,
            40,
            320,
            &["pwsh.exe", "-NoProfile", "-Command", "cargo watch"],
        ));
        assert_eq!(
            names(&tracker, &processes),
            [(42, "cargo watch".to_owned())]
        );
    }

    #[test]
    fn a_reused_process_id_is_another_process() {
        let mut tracker = started();
        let mut processes = agent();
        // The id of a tool server now belongs to a command.
        processes.retain(|process| process.id != 15);
        processes.push(process(15, 14, 400, &["bash", "-lc", "make serve"]));
        assert_eq!(names(&tracker, &processes), [(15, "make serve".to_owned())]);

        // A program whose parent had the id of the agent before the agent did is not its child.
        processes.pop();
        processes.push(process(50, 14, 50, &["bash", "-c", "somebody else"]));
        assert!(names(&tracker, &processes).is_empty());
        tracker.turn_started(&root(), &processes, None);
        assert!(names(&tracker, &processes).is_empty());
    }

    #[test]
    fn a_server_whose_shell_ended_is_found() {
        let tracker = started();
        let root = AgentRoot {
            id: 10,
            members: vec![10, 11, 12, 13, 14, 15, 60, 61, 62],
        };
        let mut processes = with(vec![
            process(60, 9_999, 200, &[r"C:\nodejs\node.exe", "server.js"]),
            process(61, 60, 201, &["cmd.exe", "/c", "vite"]),
            process(62, 9_998, 200, &["conhost.exe", "0xffffffff"]),
        ]);
        let commands = tracker.commands(&root, &processes);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].process_id, 60);
        assert_eq!(commands[0].name.as_ref(), "node server.js");

        // While the shell that may have started it still runs, the shell is the command.
        processes.push(process(
            59,
            14,
            199,
            &[BASH, "-c", "eval 'npm start &'; wait"],
        ));
        let commands = tracker.commands(&root, &processes);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].name.as_ref(), "npm start &");
    }

    #[test]
    fn an_agent_that_is_a_shell_script_is_no_command() {
        let agent = vec![
            process(10, 1, 100, &["powershell.exe", "-Command", "agent.ps1"]),
            // The first turn can start in the second in which the agent started.
            process(
                11,
                10,
                100,
                &["powershell.exe", "-File", "made-up-agent.ps1"],
            ),
        ];
        let mut tracker = CommandTracker::default();
        tracker.turn_started(&root(), &agent, None);
        assert!(names(&tracker, &agent).is_empty());

        let mut processes = agent.clone();
        processes.push(process(
            12,
            11,
            100,
            &["powershell.exe", "-File", "serve.ps1", "-Port", "80"],
        ));
        assert_eq!(
            names(&tracker, &processes),
            [(12, "serve.ps1 -Port 80".to_owned())]
        );
        tracker.turn_started(&root(), &agent, Some(100));
        assert!(names(&tracker, &agent).is_empty());
    }

    #[test]
    fn a_console_host_is_no_command() {
        let tracker = started();
        // The options of the shell hide its script, so the name has to come from below it.
        let command = process(20, 14, 200, &["cmd.exe"]);
        let program = process(21, 20, 200, &["node.exe", "watch.js"]);
        let beside = process(22, 14, 200, &["conhost.exe", "0xffffffff"]);
        let below = process(23, 20, 200, &["conhost.exe", "0xffffffff"]);
        let left_behind = process(24, 9_999, 200, &["conhost.exe", "0xffffffff"]);

        for console_first in [true, false] {
            let mut more = vec![command.clone(), program.clone(), beside.clone()];
            more.insert(if console_first { 1 } else { 2 }, below.clone());
            assert_eq!(
                names(&tracker, &with(more)),
                [(20, "node watch.js".to_owned())]
            );
        }
        assert_eq!(
            names(&tracker, &with(vec![command, below])),
            [(20, "cmd".to_owned())]
        );

        // Nothing but console hosts is left: the agent is not busy.
        let root = AgentRoot {
            id: 10,
            members: vec![10, 11, 12, 13, 14, 15, 22, 24],
        };
        let processes = with(vec![beside, left_behind]);
        assert!(tracker.commands(&root, &processes).is_empty());
    }

    #[test]
    fn names_are_short_and_without_the_shell() {
        let tracker = started();
        let hidden =
            "$__claudeCodeScript = $env:CLAUDE_CODE_SHELL_LAUNCHER_SCRIPT; Invoke-Expression";
        let processes = with(vec![
            process(
                20,
                14,
                200,
                &[
                    "cmd.exe",
                    "/d",
                    "/s",
                    "/c",
                    "chcp.com 65001 >nul & pwsh.exe $__claudeCodeScript",
                ],
            ),
            process(21, 20, 200, &["pwsh.exe", "-NoProfile", "-Command", hidden]),
            process(
                22,
                21,
                201,
                &[r"C:\nodejs\node.exe", "watch.js", "--port", "1"],
            ),
        ]);
        assert_eq!(
            names(&tracker, &processes),
            [(20, "node watch.js --port 1".to_owned())]
        );
        assert_eq!(names(&tracker, &processes[..8]), [(20, "pwsh".to_owned())]);

        let long = "echo ".repeat(40);
        let processes = with(vec![process(20, 14, 200, &["bash", "-c", &long])]);
        let name = names(&tracker, &processes)[0].1.clone();
        assert_eq!(name.chars().count(), MAX_NAME_CHARACTERS);
        assert!(name.ends_with('…'));

        let processes = with(vec![process(
            20,
            14,
            200,
            &[
                "powershell.exe",
                "-NoProfile",
                "-Command",
                "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8;\nnpm\n test",
            ],
        )]);
        assert_eq!(names(&tracker, &processes)[0].1, "npm test");
    }

    #[test]
    fn the_system_lists_the_processes_of_a_root() {
        let own_id = std::process::id();
        let processes = processes_of(&AgentRoot {
            id: own_id,
            members: Vec::new(),
        });
        let own = processes
            .iter()
            .find(|process| process.id == own_id)
            .expect("the test itself runs");
        assert!(!own.command.is_empty());
        assert!(own.started > 0);
    }
}
