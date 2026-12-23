//! Feather: what can follow on a command line. No program is started to find it: commands come from
//! the folders of the search path, subcommands and options from the table beside this file, files
//! from their folder, branches from the repository that Feather has open, and earlier commands from
//! this shell. All of it happens away from the window.

use crate::feather_command_line::{CurrentWord, ParsedLine, parse};
use collections::{HashMap, HashSet};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};
use terminal::{CommandShell, to_windows_path};

const MOST_SUGGESTIONS: usize = 100;
const MOST_HISTORY: usize = 5;
/// The rest of a larger folder is not looked at.
const MOST_ENTRIES: usize = 20_000;
/// So long the letters of one word are answered from the same look at the folder.
const FOLDER_LASTS: Duration = Duration::from_secs(3);
const COMMANDS_LAST: Duration = Duration::from_secs(60);

const FOLDER_COMMANDS: [&str; 13] = [
    "cd",
    "chdir",
    "sl",
    "set-location",
    "pushd",
    "push-location",
    "mkdir",
    "md",
    "rmdir",
    "rd",
    "z",
    "ls",
    "dir",
];
/// What stands behind these is a text, a name or an address.
const COMMANDS_WITHOUT_FILES: [&str; 34] = [
    "echo",
    "printf",
    "write-host",
    "write-output",
    "write",
    "write-error",
    "write-warning",
    "kill",
    "taskkill",
    "stop-process",
    "spps",
    "get-process",
    "ps",
    "gps",
    "ssh",
    "ping",
    "curl",
    "wget",
    "export",
    "set",
    "unset",
    "alias",
    "unalias",
    "exit",
    "sleep",
    "start-sleep",
    "read",
    "read-host",
    "which",
    "where",
    "man",
    "help",
    "history",
    "type",
];

/// The table of the tools. Its names come from the help texts of the tools themselves.
#[derive(Deserialize)]
struct Table {
    power_shell: Vec<String>,
    bash: Vec<String>,
    tools: HashMap<String, Tool>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Tool {
    about: String,
    arguments: Vec<ValueKind>,
    /// With the name of the value behind it, when it has one: `--branch <name>`.
    options: Vec<String>,
    commands: HashMap<String, Tool>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ValueKind {
    File,
    Folder,
    Branch,
}

impl ValueKind {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "file" | "path" | "manifest" | "config-file" | "output-file" | "requirements"
            | "script" | "path1" => Self::File,
            "dir" | "directory" | "folder" | "output-dir" | "artifacts-dir" | "cache-dir"
            | "install-dir" => Self::Folder,
            "branch" | "commit" | "commit-ish" | "tree" | "tree-ish" | "revision" | "rev"
            | "object" | "upstream" => Self::Branch,
            _ => return None,
        })
    }
}

static TABLE: LazyLock<Table> = LazyLock::new(|| {
    serde_json::from_str(include_str!("feather_command_tools.json")).unwrap_or_else(|error| {
        log::error!("the table of the tools can't be read: {error}");
        Table {
            power_shell: Vec::new(),
            bash: Vec::new(),
            tools: HashMap::default(),
        }
    })
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SuggestionKind {
    Command,
    Subcommand,
    Option,
    Folder,
    File,
    Branch,
    History,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Suggestion {
    pub(crate) kind: SuggestionKind,
    /// The word without quotes. For an earlier command the whole line as it was typed.
    pub(crate) value: String,
    /// What the list shows in place of the value.
    pub(crate) label: String,
    pub(crate) detail: String,
}

/// The branches are only read when they are needed.
pub(crate) type Branches = Box<dyn FnOnce() -> Vec<String> + Send>;

pub(crate) struct Request {
    pub(crate) line: String,
    pub(crate) shell: CommandShell,
    pub(crate) root: Option<PathBuf>,
    pub(crate) folder: Option<PathBuf>,
    pub(crate) home: Option<PathBuf>,
    pub(crate) search_path: Arc<Vec<PathBuf>>,
    pub(crate) history: Arc<Vec<String>>,
    pub(crate) branches: Branches,
    /// Whether the user asked for the list. Then it comes also where nothing is typed yet.
    pub(crate) is_asked_for: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Suggestions {
    pub(crate) current: CurrentWord,
    /// Whether the word stands where the command does.
    pub(crate) is_command: bool,
    /// Whether the word means something as it is. Then Enter runs it.
    pub(crate) is_complete: bool,
    pub(crate) list: Vec<Suggestion>,
}

struct Listing {
    folder: PathBuf,
    read_at: Instant,
    /// The name, and whether it is a folder.
    entries: Arc<Vec<(String, bool)>>,
}

struct Commands {
    search_path: Arc<Vec<PathBuf>>,
    shell: CommandShell,
    read_at: Instant,
    names: Arc<Vec<String>>,
}

/// What was read for the last word, so that not every letter reads it again.
#[derive(Default)]
pub(crate) struct SuggestionCache {
    listing: Mutex<Option<Listing>>,
    commands: Mutex<Option<Commands>>,
}

impl SuggestionCache {
    fn entries(&self, folder: &Path) -> Arc<Vec<(String, bool)>> {
        // Nothing can panic while one of these locks is held.
        let mut listing = self.listing.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(listing) = listing.as_ref()
            && listing.folder == folder
            && listing.read_at.elapsed() < FOLDER_LASTS
        {
            return listing.entries.clone();
        }
        let entries = Arc::new(read_folder(folder));
        *listing = Some(Listing {
            folder: folder.to_path_buf(),
            read_at: Instant::now(),
            entries: entries.clone(),
        });
        entries
    }

    fn commands(&self, search_path: &Arc<Vec<PathBuf>>, shell: CommandShell) -> Arc<Vec<String>> {
        let mut commands = self.commands.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(commands) = commands.as_ref()
            && commands.shell == shell
            && commands.search_path == *search_path
            && commands.read_at.elapsed() < COMMANDS_LAST
        {
            return commands.names.clone();
        }
        let names = Arc::new(read_commands(search_path, shell));
        *commands = Some(Commands {
            search_path: search_path.clone(),
            shell,
            read_at: Instant::now(),
            names: names.clone(),
        });
        names
    }
}

fn read_folder(folder: &Path) -> Vec<(String, bool)> {
    // A folder that is gone, or that may not be read, has nothing to offer.
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut entries: Vec<(String, bool)> = entries
        .take(MOST_ENTRIES)
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            if name.contains(char::is_control) {
                return None;
            }
            let kind = entry.file_type().ok()?;
            let is_folder = kind.is_dir() || kind.is_symlink() && entry.path().is_dir();
            Some((name, is_folder))
        })
        .collect();
    entries.sort_by_cached_key(|(name, is_folder)| (!is_folder, name.to_lowercase()));
    entries
}

fn read_commands(search_path: &[PathBuf], shell: CommandShell) -> Vec<String> {
    let mut names = HashSet::default();
    for folder in search_path {
        // A computer in the network may take long to answer, and nobody knows where a relative
        // folder starts.
        if is_in_network(&folder.to_string_lossy()) || !folder.is_absolute() {
            continue;
        }
        for (name, is_folder) in read_folder(folder) {
            if is_folder {
                continue;
            }
            let (stem, extension) = name.rsplit_once('.').unwrap_or((name.as_str(), ""));
            let is_program = match extension.to_ascii_lowercase().as_str() {
                "exe" | "com" => true,
                "cmd" | "bat" | "ps1" => shell == CommandShell::PowerShell,
                "" => shell == CommandShell::Bash,
                _ => false,
            };
            if is_program && !stem.is_empty() {
                names.insert(stem.to_string());
            }
        }
    }
    let mut names: Vec<String> = names.into_iter().collect();
    names.sort_by_cached_key(|name| name.to_lowercase());
    names
}

fn is_in_network(path: &str) -> bool {
    path.starts_with(r"\\") || path.starts_with("//")
}

fn starts_with(value: &str, typed: &str) -> bool {
    let mut value = value.chars().flat_map(char::to_lowercase);
    typed
        .chars()
        .flat_map(char::to_lowercase)
        .all(|character| value.next() == Some(character))
}

/// `None` when there is nothing to offer.
pub(crate) fn suggestions(request: Request, cache: &SuggestionCache) -> Option<Suggestions> {
    let parsed = parse(&request.line, request.shell)?;
    let is_command = parsed.words.is_empty() && !parsed.is_redirection;
    let typed = parsed.current.text.clone();
    if typed.is_empty() && !request.is_asked_for && is_command {
        return None;
    }
    let mut finder = Finder {
        request: &request,
        cache,
        typed: &typed,
        list: Vec::new(),
        is_complete: false,
    };
    let wants_branches = if parsed.is_redirection {
        finder.files(&typed, false);
        false
    } else if is_command {
        finder.commands();
        false
    } else {
        finder.arguments(&parsed)
    };
    let Finder {
        mut list,
        mut is_complete,
        ..
    } = finder;
    if wants_branches {
        let mut branches: Vec<Suggestion> = Vec::new();
        for branch in (request.branches)() {
            if branch == typed {
                is_complete = true;
            } else if starts_with(&branch, &typed) && branches.len() < MOST_SUGGESTIONS {
                branches.push(Suggestion {
                    kind: SuggestionKind::Branch,
                    label: branch.clone(),
                    value: branch,
                    detail: String::new(),
                });
            }
        }
        branches.append(&mut list);
        list = branches;
    }
    let line = request.line.trim_start();
    if request
        .history
        .iter()
        .any(|command| command == line.trim_end())
    {
        is_complete = true;
    }
    list.truncate(MOST_SUGGESTIONS);
    if !line.is_empty() && !line.contains('\n') || request.is_asked_for && line.is_empty() {
        let before = request.line.get(..parsed.current.start).unwrap_or_default();
        let known: HashSet<String> = list
            .iter()
            .map(|suggestion| format!("{}{}", before.trim_start(), suggestion.value))
            .collect();
        let earlier = request
            .history
            .iter()
            .filter(|command| {
                command.starts_with(line) && command.as_str() != line && !known.contains(*command)
            })
            .take(MOST_HISTORY)
            .map(|command| Suggestion {
                kind: SuggestionKind::History,
                value: command.clone(),
                label: command.clone(),
                detail: String::new(),
            });
        list.extend(earlier);
    }
    (!list.is_empty()).then_some(Suggestions {
        current: parsed.current,
        is_command,
        is_complete,
        list,
    })
}

struct Finder<'a> {
    request: &'a Request,
    cache: &'a SuggestionCache,
    typed: &'a str,
    list: Vec<Suggestion>,
    is_complete: bool,
}

impl Finder<'_> {
    fn add(&mut self, kind: SuggestionKind, value: &str, detail: &str) {
        if value.eq_ignore_ascii_case(self.typed) {
            self.is_complete = true;
        } else if starts_with(value, self.typed) {
            self.list.push(Suggestion {
                kind,
                value: value.to_string(),
                label: value.to_string(),
                detail: detail.to_string(),
            });
        }
    }

    fn commands(&mut self) {
        let typed = self.typed;
        if typed.starts_with(['-', '[', '.', '~']) && !typed.contains(['/', '\\']) {
            return;
        }
        if typed.contains(['/', '\\']) {
            return self.files(typed, false);
        }
        let shell = self.request.shell;
        let own = match shell {
            CommandShell::PowerShell => &TABLE.power_shell,
            CommandShell::Bash => &TABLE.bash,
        };
        let used: HashSet<&str> = self
            .request
            .history
            .iter()
            .filter_map(|command| command.split_whitespace().next())
            .collect();
        let names = self.cache.commands(&self.request.search_path, shell);
        for name in own {
            self.add(SuggestionKind::Command, name, "");
        }
        let own: HashSet<&str> = own.iter().map(String::as_str).collect();
        for name in names.iter().filter(|name| !own.contains(name.as_str())) {
            let about = TABLE.tools.get(name).map_or("", |tool| tool.about.as_str());
            self.add(SuggestionKind::Command, name, about);
        }
        self.list.sort_by_cached_key(|suggestion| {
            let name = suggestion.value.as_str();
            let rank = if used.contains(name) {
                0
            } else if TABLE.tools.contains_key(name) {
                1
            } else if own.contains(name) {
                2
            } else {
                3
            };
            (rank, name.to_lowercase())
        });
    }

    /// Whether branches belong into the list as well.
    fn arguments(&mut self, parsed: &ParsedLine) -> bool {
        let Some((command, words)) = parsed.words.split_first() else {
            return false;
        };
        let command = command
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let command = [".exe", ".cmd", ".bat", ".com"]
            .iter()
            .find_map(|extension| command.strip_suffix(extension))
            .unwrap_or(&command);
        let Some(tool) = TABLE.tools.get(command) else {
            let is_text = COMMANDS_WITHOUT_FILES.contains(&command);
            let typed = self.typed;
            let wants_folder = FOLDER_COMMANDS.contains(&command);
            // Without a letter only the commands that surely want a folder get a list.
            let is_wanted = !typed.is_empty() || wants_folder || self.request.is_asked_for;
            if !is_text && is_wanted && !typed.starts_with('-') {
                let only_folders = wants_folder && !matches!(command, "ls" | "dir");
                self.files(typed, only_folders);
            }
            return false;
        };
        self.tool_arguments(tool, words)
    }

    fn tool_arguments(&mut self, tool: &Tool, words: &[String]) -> bool {
        let mut path = vec![tool];
        let mut value_of = None;
        let mut has_argument = false;
        let mut has_separator = false;
        for word in words {
            if value_of.take().is_some() || has_separator {
                continue;
            }
            let current = path.last().copied().unwrap_or(tool);
            if word == "--" {
                has_separator = true;
            } else if word.starts_with('-') {
                value_of = value_name(&path, word);
            } else if !has_argument && let Some(command) = current.commands.get(word) {
                path.push(command);
            } else if !word.starts_with('+') {
                has_argument = true;
            }
        }
        let current = path.last().copied().unwrap_or(tool);
        if let Some(name) = value_of {
            return self.value(ValueKind::named(name), self.typed);
        }
        if self.typed.starts_with('-') && !has_separator {
            if let Some((option, value)) = self.typed.split_once('=') {
                let kind = value_name(&path, option).and_then(ValueKind::named);
                return self.option_value(option, value, kind);
            }
            let mut names = HashSet::default();
            for tool in path.iter().rev() {
                for option in &tool.options {
                    let (name, value) = option.split_once(' ').unwrap_or((option.as_str(), ""));
                    if names.insert(name) {
                        self.option(name, value);
                    }
                }
            }
            return false;
        }
        let has_commands = !current.commands.is_empty();
        if has_commands && !has_argument && !has_separator {
            let mut commands: Vec<(&String, &Tool)> = current.commands.iter().collect();
            commands.sort_by(|(left, _), (right, _)| left.cmp(right));
            for (name, command) in commands {
                self.add(SuggestionKind::Subcommand, name, &command.about);
            }
        }
        // `git stash` has both, and there a file is rarely what is meant.
        if has_commands && self.typed.is_empty() {
            return false;
        }
        let mut wants_branches = false;
        for kind in &current.arguments {
            // Behind `--` are only files.
            if has_separator && *kind == ValueKind::Branch {
                continue;
            }
            // The files would hide the branches as long as nothing is typed.
            let is_beside_branches = current.arguments.contains(&ValueKind::Branch);
            if *kind == ValueKind::File
                && is_beside_branches
                && !has_separator
                && self.typed.is_empty()
            {
                continue;
            }
            wants_branches |= self.value(Some(*kind), self.typed);
        }
        wants_branches
    }

    /// Options differ by the case of their letters.
    fn option(&mut self, name: &str, value: &str) {
        if name == self.typed {
            self.is_complete = true;
        } else if name.starts_with(self.typed) {
            self.list.push(Suggestion {
                kind: SuggestionKind::Option,
                value: name.to_string(),
                label: name.to_string(),
                detail: value.to_string(),
            });
        }
    }

    fn value(&mut self, kind: Option<ValueKind>, typed: &str) -> bool {
        match kind {
            Some(ValueKind::File) => self.files(typed, false),
            Some(ValueKind::Folder) => self.files(typed, true),
            Some(ValueKind::Branch) => return true,
            None => {}
        }
        false
    }

    /// `--file=src/m`
    fn option_value(&mut self, option: &str, value: &str, kind: Option<ValueKind>) -> bool {
        self.value(kind.filter(|kind| *kind != ValueKind::Branch), value);
        for suggestion in &mut self.list {
            suggestion.value = format!("{option}={}", suggestion.value);
        }
        false
    }

    fn files(&mut self, typed: &str, only_folders: bool) {
        // Looking there would ask another computer, and say who the user is.
        if is_in_network(typed) {
            return;
        }
        let Request { shell, folder, .. } = self.request;
        let is_power_shell = *shell == CommandShell::PowerShell;
        let is_separator =
            |character: char| character == '/' || is_power_shell && character == '\\';
        let split = typed.rfind(is_separator).map_or(0, |index| index + 1);
        let (parent, name) = typed.split_at(split);
        // `C:` alone means the folder in which the drive was left.
        if parent.is_empty() && name.contains(':') {
            return;
        }
        // `.` and `..` are complete, and nobody means a hidden file with them.
        if matches!(name, "." | "..") {
            self.is_complete = true;
            return;
        }
        // So is a folder. What is in it is offered, but Enter runs the line.
        self.is_complete |= name.is_empty() && !parent.is_empty();
        let Some(folder) = self.folder_of(parent, folder.as_deref()) else {
            return;
        };
        let separator = match parent.chars().next_back() {
            Some(separator) => separator,
            None if is_power_shell => '\\',
            None => '/',
        };
        for (entry, is_folder) in self.cache.entries(&folder).iter() {
            if only_folders && !is_folder
                || !starts_with(entry, name)
                || entry.starts_with('.') && !name.starts_with('.')
            {
                continue;
            }
            if entry.eq_ignore_ascii_case(name) {
                self.is_complete = true;
                continue;
            }
            if self.list.len() >= MOST_SUGGESTIONS {
                break;
            }
            let (kind, end) = if *is_folder {
                (SuggestionKind::Folder, separator.to_string())
            } else {
                (SuggestionKind::File, String::new())
            };
            self.list.push(Suggestion {
                kind,
                value: format!("{parent}{entry}{end}"),
                label: format!("{entry}{end}"),
                detail: String::new(),
            });
        }
    }

    fn folder_of(&self, parent: &str, folder: Option<&Path>) -> Option<PathBuf> {
        let root = self.request.root.as_deref();
        if parent.is_empty() {
            return folder.map(Path::to_path_buf);
        }
        if let Some(rest) = parent.strip_prefix('~') {
            // `~name` is the home of somebody else.
            let rest = rest.strip_prefix(['/', '\\'])?;
            return Some(self.request.home.as_ref()?.join(rest));
        }
        let parent = to_windows_path(parent, root)?;
        if parent.is_absolute() {
            Some(parent)
        } else {
            Some(folder?.join(parent))
        }
    }
}

/// The name of the value that an option takes from the next word.
fn value_name<'a>(path: &[&'a Tool], option: &str) -> Option<&'a str> {
    if option.contains('=') {
        return None;
    }
    path.iter()
        .rev()
        .flat_map(|tool| &tool.options)
        .find_map(|known| {
            let (name, value) = known.split_once(' ').unwrap_or((known.as_str(), ""));
            (name == option).then_some(value)
        })
        .filter(|value| !value.is_empty())
        .map(|value| value.trim_start_matches('<').trim_end_matches('>'))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        directory: tempfile::TempDir,
        cache: SuggestionCache,
        shell: CommandShell,
        history: Vec<String>,
    }

    impl Fixture {
        fn new(shell: CommandShell) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            for folder in ["bin", "src/deep", "Program Files", "scripts"] {
                std::fs::create_dir_all(root.join(folder)).unwrap();
            }
            for file in [
                "bin/git.exe",
                "bin/gifsicle.exe",
                "bin/gitk.cmd",
                "bin/library.dll",
                "bin/awk",
                "src/main.rs",
                "settings.toml",
                ".gitignore",
            ] {
                std::fs::write(root.join(file), "").unwrap();
            }
            Self {
                directory,
                cache: SuggestionCache::default(),
                shell,
                history: Vec::new(),
            }
        }

        fn find(&self, line: &str, is_asked_for: bool) -> Option<Suggestions> {
            let root = self.directory.path();
            suggestions(
                Request {
                    line: line.to_string(),
                    shell: self.shell,
                    root: None,
                    folder: Some(root.to_path_buf()),
                    home: Some(root.join("src")),
                    search_path: Arc::new(vec![root.join("bin"), root.join("missing")]),
                    history: Arc::new(self.history.clone()),
                    branches: Box::new(|| vec!["main".to_string(), "feature/a".to_string()]),
                    is_asked_for,
                },
                &self.cache,
            )
        }

        fn is_complete(&self, line: &str) -> bool {
            self.find(line, false).unwrap().is_complete
        }

        fn values(&self, line: &str) -> Vec<String> {
            self.find(line, false)
                .into_iter()
                .flat_map(|found| found.list)
                .map(|suggestion| suggestion.value)
                .collect()
        }
    }

    #[test]
    fn the_table_is_read_and_its_values_are_known() {
        for tool in [
            "git", "cargo", "npm", "docker", "dotnet", "python", "gh", "uv", "go", "kubectl",
        ] {
            assert!(TABLE.tools.contains_key(tool), "{tool}");
        }
        assert!(TABLE.power_shell.contains(&"Get-ChildItem".to_string()));
        assert!(TABLE.bash.contains(&"cd".to_string()));
        let git = &TABLE.tools["git"];
        let path = [git, &git.commands["switch"]];
        assert_eq!(value_name(&path, "-c"), Some("new-branch"));
        assert_eq!(value_name(&path, "--quiet"), None);
        assert_eq!(value_name(&path, "--git-dir"), Some("path"));
    }

    #[test]
    fn commands_come_from_the_search_path() {
        let fixture = Fixture::new(CommandShell::PowerShell);
        let found = fixture.values("gi");
        assert_eq!(found[0], "git", "a known tool stands before other programs");
        assert!(found.contains(&"gitk".to_string()));
        assert!(found.contains(&"gifsicle".to_string()));
        assert!(fixture.values("lib").is_empty(), "this is no program");
        assert!(fixture.values("cat a | aw").is_empty());
        assert!(fixture.is_complete("git"), "Enter runs it");
        assert!(!fixture.is_complete("gif"));
        assert!(fixture.values("").is_empty());
        assert!(fixture.find("", true).is_some());

        let fixture = Fixture::new(CommandShell::Bash);
        assert_eq!(fixture.values("cat a | aw"), ["awk"]);
        assert!(!fixture.values("gi").contains(&"gitk".to_string()));
    }

    #[test]
    fn subcommands_options_and_branches() {
        let fixture = Fixture::new(CommandShell::PowerShell);
        let found = fixture.values("git st");
        assert_eq!(found, ["stash", "status"]);
        assert!(fixture.values("git ").contains(&"commit".to_string()));
        assert!(
            fixture
                .values("git -C src st")
                .contains(&"stash".to_string())
        );
        let found = fixture.values("git restore --s");
        assert!(found.contains(&"--staged".to_string()) && found.contains(&"--source".to_string()));
        assert_eq!(fixture.values("git switch "), ["main", "feature/a"]);
        assert_eq!(fixture.values("git switch f"), ["feature/a"]);
        assert!(fixture.values("git switch main").is_empty());
        assert!(
            fixture.values("git switch -c f").is_empty(),
            "nobody knows the name of a new branch"
        );
        assert!(fixture.values("git commit -m s").is_empty());
        assert_eq!(
            fixture.values("git checkout -- s"),
            ["scripts\\", "src\\", "settings.toml"]
        );
        assert_eq!(fixture.values("git stash po"), ["pop"]);
        assert_eq!(fixture.values("cd a && git.exe stash po"), ["pop"]);
        assert!(fixture.is_complete("cargo t"), "the short name is complete");
        assert_eq!(fixture.values("npm install s"), ["scripts\\", "src\\"]);
    }

    #[test]
    fn files_and_folders() {
        let fixture = Fixture::new(CommandShell::PowerShell);
        assert_eq!(
            fixture.values("cat s"),
            ["scripts\\", "src\\", "settings.toml"]
        );
        assert_eq!(fixture.values("cd s"), ["scripts\\", "src\\"]);
        assert_eq!(fixture.values("cat src/"), ["src/deep/", "src/main.rs"]);
        assert_eq!(fixture.values("cat .\\src\\m"), [".\\src\\main.rs"]);
        assert_eq!(fixture.values("cat ~\\m"), ["~\\main.rs"]);
        assert_eq!(fixture.values("cat \"prog"), ["Program Files\\"]);
        assert_eq!(fixture.values("cat a > se"), ["settings.toml"]);
        assert_eq!(fixture.values("code --goto x; cat .g"), [".gitignore"]);
        assert_eq!(
            fixture.values("tool -x .\\scripts\\..\\src\\d"),
            [".\\scripts\\..\\src\\deep\\"]
        );
        let absolute = format!("cat '{}\\se", fixture.directory.path().display());
        assert_eq!(fixture.values(&absolute).len(), 1);
        for nothing in [
            "cat settings.toml",
            "cd src",
            "git add .",
            "cd ..",
            "cat \\\\server\\share\\a",
            "cat //server/a",
            "cat missing\\a",
            "echo s",
            "cat ",
        ] {
            assert!(fixture.values(nothing).is_empty(), "{nothing}");
        }

        let fixture = Fixture::new(CommandShell::Bash);
        assert_eq!(fixture.values("cat src/m"), ["src/main.rs"]);
        assert_eq!(fixture.values("cd pro"), ["Program Files/"]);
    }

    #[test]
    fn earlier_commands_stand_at_the_end() {
        let mut fixture = Fixture::new(CommandShell::PowerShell);
        fixture.history = ["git stash", "git status --short", "gifsicle a", "tool run"]
            .map(str::to_string)
            .to_vec();
        assert_eq!(
            fixture.values("git st"),
            ["stash", "status", "git status --short"]
        );
        assert_eq!(fixture.values("gi")[0], "gifsicle", "it was used already");
        assert_eq!(fixture.values("tool r"), ["tool run"]);
        assert!(
            fixture.values("tool run").is_empty(),
            "a line that ran before is complete"
        );
        assert_eq!(
            fixture.find("tool r", false).unwrap().list[0].kind,
            SuggestionKind::History
        );
    }

    #[test]
    fn a_folder_is_read_once_for_a_word() {
        let fixture = Fixture::new(CommandShell::PowerShell);
        assert_eq!(fixture.values("cat se"), ["settings.toml"]);
        std::fs::write(fixture.directory.path().join("second.txt"), "").unwrap();
        assert_eq!(fixture.values("cat sec"), Vec::<String>::new());
    }
}
