//! Which commands run tests, what makes a framework say more about them, and the command that runs
//! only some of them again. Nothing here starts a program.

use feather_run::cargo_filter_position;
use std::path::{Path, PathBuf};
use task::ShellKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Framework {
    CargoTest,
    Nextest,
    Pytest,
    Unittest,
    NodeTest,
    Jest,
    Vitest,
    Mocha,
    BunTest,
    GoTest,
}

/// A part of a command line: as the shell gets it, and without its quotes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Token {
    raw: String,
    value: String,
}

impl Token {
    fn plain(text: &str) -> Self {
        Self {
            raw: text.to_string(),
            value: text.to_string(),
        }
    }

    fn quoted(text: &str, shell: ShellKind) -> Option<Self> {
        Some(Self {
            raw: shell.try_quote(text)?.into_owned(),
            value: text.to_string(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestCommand {
    pub framework: Framework,
    tokens: Vec<Token>,
    /// The first token after the words that name the framework, such as `cargo test`.
    arguments: usize,
    /// Set when the command starts a script of `package.json`, which runs the framework.
    script: Option<Script>,
    /// Where `bun test` writes its report.
    report_file: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Script {
    /// The first word of the command behind the name of the script.
    arguments: usize,
    /// npm takes the options behind a script for its own unless there is a `--` before them.
    needs_separator: bool,
    /// The words of the script behind those that name the framework.
    values: Vec<String>,
}

/// A command that runs a script of `package.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptCall {
    pub script: String,
    arguments: usize,
    needs_separator: bool,
}

/// `None` for a command that starts no script, or that takes the script from another package.
pub fn script_call(line: &str) -> Option<ScriptCall> {
    let values = tokenize(line)?
        .into_iter()
        .map(|token| token.value)
        .collect::<Vec<_>>();
    let start = usize::from(values.first().is_some_and(|value| value == "&"));
    let program = program_name(values.get(start)?);
    let rest = values.get(start + 1..)?;
    let (script, position) = match (program.as_str(), rest.first()?.as_str()) {
        ("npm", "test" | "t" | "tst") => ("test".to_string(), 1),
        ("npm", "run" | "run-script" | "rum" | "urn") | ("bun", "run") => (rest.get(1)?.clone(), 2),
        _ => return None,
    };
    let elsewhere = [
        "-w",
        "--workspace",
        "--workspaces",
        "--prefix",
        "--filter",
        "--cwd",
    ];
    if script.starts_with('-')
        || rest
            .iter()
            .take_while(|value| *value != "--")
            .any(|value| is_option(value, &elsewhere))
    {
        return None;
    }
    let has_separator = rest.iter().skip(position).any(|value| value == "--");
    Some(ScriptCall {
        script,
        arguments: start + 1 + position,
        needs_separator: program == "npm" && !has_separator,
    })
}

/// The test run of a command that starts a script of `package.json`, when the script is one plain
/// command of a framework that can report its tests.
pub fn detect_script(line: &str, script: &str) -> Option<TestCommand> {
    let call = script_call(line)?;
    let inner = detect(script)?;
    if !matches!(
        inner.framework,
        Framework::Jest
            | Framework::Vitest
            | Framework::Mocha
            | Framework::NodeTest
            | Framework::BunTest
    ) {
        return None;
    }
    let tokens = tokenize(line)?;
    let command = TestCommand {
        framework: inner.framework,
        arguments: tokens.len(),
        script: Some(Script {
            arguments: call.arguments,
            needs_separator: call.needs_separator,
            values: inner.values().map(str::to_string).collect(),
        }),
        report_file: None,
        tokens,
    };
    command.is_readable().then_some(command)
}

/// `None` for a command that does not run tests, or not in a form whose output Feather can read.
/// Such a command keeps its plain console.
pub fn detect(line: &str) -> Option<TestCommand> {
    let tokens = tokenize(line)?;
    let values = tokens
        .iter()
        .map(|token| token.value.as_str())
        .collect::<Vec<_>>();
    // PowerShell writes `& 'C:\…\python.exe'`.
    let start = usize::from(values.first() == Some(&"&"));
    let program = program_name(values.get(start)?);
    let rest = values.get(start + 1..)?;
    let (framework, length) = match program.as_str() {
        "cargo" => cargo_framework(rest)?,
        "pytest" | "py.test" => (Framework::Pytest, 0),
        "go" if rest.first() == Some(&"test") => (Framework::GoTest, 1),
        "bun" if rest.first() == Some(&"test") => (Framework::BunTest, 1),
        "node" => {
            let position = rest.iter().position(|value| *value == "--test")?;
            // Before a file it is an option of Node.js, and behind one it belongs to the program.
            if rest
                .get(..position)?
                .iter()
                .any(|value| !value.starts_with('-'))
            {
                return None;
            }
            (Framework::NodeTest, position + 1)
        }
        name if is_python(name) => {
            let position = rest.iter().position(|value| *value == "-m")?;
            if rest
                .get(..position)?
                .iter()
                .any(|value| !value.starts_with('-'))
            {
                return None;
            }
            match *rest.get(position + 1)? {
                "pytest" => (Framework::Pytest, position + 2),
                "unittest" => (Framework::Unittest, position + 2),
                _ => return None,
            }
        }
        _ => javascript_framework(&program, rest)?,
    };
    let command = TestCommand {
        framework,
        arguments: start + 1 + length,
        tokens,
        script: None,
        report_file: None,
    };
    command.is_readable().then_some(command)
}

fn is_python(name: &str) -> bool {
    name == "py"
        || name.strip_prefix("python").is_some_and(|version| {
            version
                .chars()
                .all(|character| character.is_ascii_digit() || character == '.')
        })
}

fn cargo_framework(values: &[&str]) -> Option<(Framework, usize)> {
    let position = values
        .iter()
        .position(|value| !value.starts_with(['-', '+']))?;
    match *values.get(position)? {
        "test" | "t" => Some((Framework::CargoTest, position + 1)),
        "nextest" if matches!(values.get(position + 1), Some(&("run" | "r"))) => {
            Some((Framework::Nextest, position + 2))
        }
        _ => None,
    }
}

/// Jest, Vitest and Mocha by their own names or behind a package manager.
fn javascript_framework(program: &str, values: &[&str]) -> Option<(Framework, usize)> {
    let framework = |name: &str| match program_name(name).as_str() {
        "jest" => Some(Framework::Jest),
        "vitest" => Some(Framework::Vitest),
        "mocha" => Some(Framework::Mocha),
        _ => None,
    };
    if let Some(framework) = framework(program) {
        return Some((framework, 0));
    }
    if !matches!(program, "npm" | "npx" | "pnpm" | "pnpx" | "yarn" | "bunx") {
        return None;
    }
    let position = values.iter().position(|value| framework(value).is_some())?;
    let before = values.get(..position)?;
    let is_launcher = before
        .iter()
        .all(|value| matches!(*value, "exec" | "dlx" | "x" | "run" | "--" | "--yes" | "-y"));
    // npm takes the options behind a program for its own unless there is a `--` before it.
    if !is_launcher || (program == "npm" && before.last() != Some(&"--")) {
        return None;
    }
    Some((framework(values.get(position)?)?, position + 1))
}

fn program_name(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let name = name.to_ascii_lowercase();
    for extension in [".exe", ".cmd", ".bat", ".ps1"] {
        if let Some(stem) = name.strip_suffix(extension) {
            return stem.to_string();
        }
    }
    name
}

/// Splits at white space outside quotes. `None` for a text that is more than one plain command.
fn tokenize(line: &str) -> Option<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut raw = String::new();
    let mut value = String::new();
    let mut quote: Option<char> = None;
    let mut characters = line.trim().chars().peekable();
    while let Some(character) = characters.next() {
        match quote {
            Some(mark) => {
                raw.push(character);
                if character == mark {
                    // Two marks stand for one inside of quotes, as in PowerShell and SQL.
                    if characters.peek() == Some(&mark) && mark == '\'' {
                        raw.push(mark);
                        value.push(mark);
                        characters.next();
                    } else {
                        quote = None;
                    }
                } else if matches!(character, '\\' | '`')
                    && mark == '"'
                    && characters.peek() == Some(&'"')
                {
                    raw.push('"');
                    value.push('"');
                    characters.next();
                } else {
                    value.push(character);
                }
            }
            None if character == '\\' && matches!(characters.peek(), Some('\'' | '"')) => {
                raw.push(character);
                if let Some(mark) = characters.next() {
                    raw.push(mark);
                    value.push(mark);
                }
            }
            None if character == '\'' || character == '"' => {
                raw.push(character);
                quote = Some(character);
            }
            None if character == '\n' => return None,
            None if character.is_whitespace() => {
                if !raw.is_empty() {
                    tokens.push(Token {
                        raw: std::mem::take(&mut raw),
                        value: std::mem::take(&mut value),
                    });
                }
            }
            None if matches!(character, ';' | '|' | '<' | '>') => return None,
            None if character == '&' && !(tokens.is_empty() && raw.is_empty()) => return None,
            None => {
                raw.push(character);
                value.push(character);
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    if !raw.is_empty() {
        tokens.push(Token { raw, value });
    }
    Some(tokens)
}

/// Whether the text is one program with its arguments, and no script.
pub fn is_plain_command(line: &str) -> bool {
    tokenize(line).is_some_and(|tokens| {
        tokens
            .first()
            .is_some_and(|token| !token.value.starts_with(['$', '(', '{', '@']))
    })
}

/// Whether an argument is an option, also in the form with a value behind `=`.
fn is_option(value: &str, names: &[&str]) -> bool {
    let name = value.split('=').next().unwrap_or(value);
    names.contains(&name)
}

/// The text as a regular expression that matches it. JavaScript and Go take the same.
fn escape_pattern(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        // Package managers go through `cmd.exe` on Windows, where these mean something in quotes.
        if matches!(character, '"' | '%' | '`') {
            escaped.push('.');
            continue;
        }
        if r"\.+*?()|[]{}^$/".contains(character) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// Removes the names of tests and leaves the options.
fn remove_filters(tokens: &mut Vec<Token>, are_for_program: bool) {
    loop {
        let values = tokens
            .iter()
            .map(|token| token.value.clone())
            .collect::<Vec<_>>();
        let Some(position) = cargo_filter_position(&values, are_for_program) else {
            return;
        };
        tokens.remove(position);
    }
}

impl TestCommand {
    /// The arguments of the framework, also those in the script and behind its name.
    fn values(&self) -> impl Iterator<Item = &str> {
        let in_script = self.script.iter().flat_map(|script| &script.values);
        // The words that call the script are not the framework's.
        let start = self
            .script
            .as_ref()
            .map_or(self.arguments, |script| script.arguments);
        in_script.map(String::as_str).chain(
            self.tokens
                .iter()
                .skip(start)
                .map(|token| token.value.as_str())
                .filter(|value| *value != "--"),
        )
    }

    fn has(&self, names: &[&str]) -> bool {
        self.values().any(|value| is_option(value, names))
    }

    /// An option that lists, watches or writes in a form of its own leaves nothing to read.
    fn is_readable(&self) -> bool {
        !match self.framework {
            Framework::CargoTest => self.has(&[
                "--no-run",
                "--list",
                "--help",
                "-h",
                "--quiet",
                "-q",
                "--format",
                "--logfile",
                "--bench",
                "--benches",
            ]),
            Framework::Nextest => self.has(&["--no-run", "--help", "-h", "--message-format"]),
            Framework::Pytest => self.has(&[
                "--collect-only",
                "--co",
                "--help",
                "-h",
                "--version",
                "--fixtures",
                "--markers",
                "--pdb",
                "--trace",
            ]),
            Framework::Unittest => self.has(&["--help", "-h", "-q", "--quiet"]),
            Framework::NodeTest => self.has(&["--watch", "--test-reporter"]),
            Framework::Jest => self.has(&[
                "--watch",
                "--watchAll",
                "--json",
                "--listTests",
                "--reporters",
                "--silent",
                "--showConfig",
                "--help",
            ]),
            Framework::Vitest => {
                self.has(&["--watch", "-w", "--ui", "--reporter", "--help", "-h"])
                    || self.values().next().is_some_and(|value| {
                        matches!(value, "watch" | "dev" | "bench" | "list" | "init")
                    })
            }
            Framework::Mocha => {
                self.has(&[
                    "--watch",
                    "-w",
                    "--reporter",
                    "-R",
                    "--help",
                    "-h",
                    "--dry-run",
                ]) || self.values().next() == Some("init")
            }
            Framework::BunTest => self.has(&[
                "--watch",
                "--hot",
                "--reporter",
                "--reporter-outfile",
                "--help",
                "-h",
            ]),
            Framework::GoTest => self.has(&[
                "-c", "-n", "-list", "--list", "-bench", "--bench", "-fuzz", "--fuzz", "-exec",
            ]),
        }
    }

    /// Whether some of the tests can be run again by their names.
    pub fn can_select_tests(&self) -> bool {
        match (&self.script, self.framework) {
            (_, Framework::BunTest) => false,
            // Its options go into a variable of the environment, which takes no such names, and a
            // filter in the script cannot be taken out of it.
            (Some(_), Framework::NodeTest) => false,
            (Some(script), _) => !script.values.iter().any(|value| {
                is_option(
                    value,
                    &["-t", "--testNamePattern", "-g", "--grep", "-f", "--fgrep"],
                )
            }),
            (None, _) => true,
        }
    }

    /// Where `bun test` is to write its report.
    pub fn set_report_file(&mut self, file: &Path) {
        self.report_file = Some(file.to_path_buf());
    }

    pub fn report_file(&self) -> Option<&Path> {
        self.report_file.as_deref()
    }

    /// The words that a script of `package.json` gets behind its own.
    fn add_to_script(&mut self, added: Vec<Token>, shell: ShellKind) {
        if added.is_empty() {
            return;
        }
        if self
            .script
            .as_ref()
            .is_some_and(|script| script.needs_separator)
        {
            let mut separator = Token::plain("--");
            // The script that starts npm would lose a bare one.
            if matches!(shell, ShellKind::PowerShell | ShellKind::Pwsh) {
                separator.raw = "'--'".to_string();
            }
            self.tokens.push(separator);
            if let Some(script) = &mut self.script {
                script.needs_separator = false;
            }
        }
        self.tokens.extend(added);
    }

    /// The options that make the framework report its tests, for a script of `package.json`.
    fn script_reporting_options(&self, shell: ShellKind) -> Vec<Token> {
        match self.framework {
            Framework::Jest if !self.has(&["--verbose"]) => vec![Token::plain("--verbose")],
            Framework::Vitest => {
                let mut options = Vec::new();
                // Without this it can go on to watch the files.
                if !self.has(&["--run"])
                    && !self
                        .values()
                        .any(|value| matches!(value, "run" | "related"))
                {
                    options.push(Token::plain("--run"));
                }
                options.push(Token::plain("--reporter=verbose"));
                options
            }
            // `json-stream` does not work in parallel, which a file of settings can ask for.
            Framework::Mocha => vec![
                Token::plain("--reporter=json-stream"),
                Token::plain("--no-parallel"),
            ],
            Framework::BunTest => self.bun_report_options(shell),
            _ => Vec::new(),
        }
    }

    fn bun_report_options(&self, shell: ShellKind) -> Vec<Token> {
        let Some(option) = self.report_file.as_ref().and_then(|file| {
            let option = format!("--reporter-outfile={}", file.to_string_lossy());
            Token::quoted(&option, shell)
        }) else {
            return Vec::new();
        };
        vec![Token::plain("--reporter=junit"), option]
    }

    fn insert(&mut self, position: usize, arguments: &[&str]) {
        let position = position.min(self.tokens.len());
        self.tokens.splice(
            position..position,
            arguments.iter().map(|argument| Token::plain(argument)),
        );
    }

    /// Removes an option with its value.
    fn remove_option(&mut self, names: &[&str]) {
        let mut index = self.arguments;
        while let Some(token) = self.tokens.get(index) {
            if is_option(&token.value, names) {
                let has_value = !token.value.contains('=');
                self.tokens.remove(index);
                if has_value && index < self.tokens.len() {
                    self.tokens.remove(index);
                }
            } else {
                index += 1;
            }
        }
    }

    /// The command that names each test. It changes nothing in the project, and the options stand in
    /// the documentation of the frameworks.
    pub fn reporting_line(&self, shell: ShellKind) -> String {
        let mut command = self.clone();
        if command.script.is_some() {
            if matches!(shell, ShellKind::PowerShell | ShellKind::Pwsh) {
                // As below, for a `--` that the user wrote.
                for token in &mut command.tokens {
                    if token.value == "--" {
                        token.raw = "'--'".to_string();
                    }
                }
            }
            let options = command.script_reporting_options(shell);
            command.add_to_script(options, shell);
            return command.line();
        }
        let start = command.arguments;
        if matches!(shell, ShellKind::PowerShell | ShellKind::Pwsh) {
            // The script that starts npm would lose a bare one, and npm take the options for its own.
            for token in command.tokens.iter_mut().take(start) {
                if token.value == "--" {
                    token.raw = "'--'".to_string();
                }
            }
        }
        match self.framework {
            Framework::CargoTest => {
                // Shows the output of each test under its name, where `--nocapture` mixes them.
                for token in command.tokens.iter_mut().skip(start) {
                    if matches!(token.value.as_str(), "--nocapture" | "--no-capture") {
                        *token = Token::plain("--show-output");
                    }
                }
            }
            Framework::Nextest => {}
            Framework::Pytest => command.insert(start, &["-vv", "--durations=0"]),
            Framework::Unittest => {
                let is_discovery = command.values().next() == Some("discover");
                if !command.has(&["-v", "--verbose"]) {
                    command.insert(start + usize::from(is_discovery), &["-v"]);
                }
            }
            Framework::NodeTest => command.insert(start, &["--test-reporter=tap"]),
            Framework::Jest => {
                if !command.has(&["--verbose"]) {
                    command.insert(start, &["--verbose"]);
                }
            }
            Framework::Mocha => command.insert(start, &["--reporter=json-stream", "--no-parallel"]),
            Framework::BunTest => {
                let options = command.bun_report_options(shell);
                command.tokens.splice(start..start, options);
            }
            Framework::Vitest => {
                let has_subcommand = command
                    .values()
                    .next()
                    .is_some_and(|value| matches!(value, "run" | "related"));
                if has_subcommand {
                    command.insert(start + 1, &["--reporter=verbose"]);
                } else {
                    // Without a subcommand it can go on to watch the files.
                    command.insert(start, &["run", "--reporter=verbose"]);
                }
            }
            Framework::GoTest => {
                if !command.has(&["-json", "--json"]) {
                    command.insert(start, &["-json"]);
                }
            }
        }
        command.line()
    }

    /// Variables for the test program, for each that the user has not set.
    pub fn environment(&self) -> &'static [(&'static str, &'static str)] {
        match self.framework {
            Framework::CargoTest | Framework::Nextest => &[("CARGO_TERM_COLOR", "always")],
            // Without them Python writes into a pipe in blocks, and in the code page of Windows.
            Framework::Pytest | Framework::Unittest => {
                &[("PYTHONUNBUFFERED", "1"), ("PYTHONIOENCODING", "utf-8")]
            }
            Framework::NodeTest
            | Framework::Jest
            | Framework::Vitest
            | Framework::Mocha
            | Framework::BunTest
            | Framework::GoTest => &[],
        }
    }

    /// What `NODE_OPTIONS` has to hold as well. A script of `package.json` takes no options of
    /// Node.js behind its files.
    pub fn node_options(&self) -> Option<&'static str> {
        (self.script.is_some() && self.framework == Framework::NodeTest)
            .then_some("--test-reporter=tap")
    }

    /// The command that runs only these tests, given by their places in the tree. `None` when there
    /// is none, or when a name holds what the shell cannot take.
    pub fn for_tests(&self, tests: &[Vec<String>], shell: ShellKind) -> Option<Self> {
        let names = tests
            .iter()
            .filter_map(|path| self.framework.test_name(path))
            .collect::<Vec<_>>();
        if names.is_empty() || !self.can_select_tests() {
            return None;
        }
        let mut command = self.clone();
        let start = command.arguments;
        let mut added = Vec::new();
        if command.script.is_some() {
            let option = match command.framework {
                Framework::Mocha => "--grep",
                _ => "--testNamePattern",
            };
            let pattern = format!("{option}=^(?! )({})$", alternatives(&names));
            added.push(Token::quoted(&pattern, shell)?);
            command.add_to_script(added, shell);
            return Some(command);
        }
        match self.framework {
            Framework::CargoTest => {
                let mut program_arguments = command.remove_cargo_filters();
                command.tokens.push(Token::plain("--"));
                if !program_arguments
                    .iter()
                    .any(|token| token.value == "--exact")
                {
                    program_arguments.push(Token::plain("--exact"));
                }
                command.tokens.extend(program_arguments);
                for name in &names {
                    command.tokens.push(Token::quoted(name, shell)?);
                }
                return Some(command);
            }
            Framework::Nextest => {
                command.remove_option(&["-E", "--filterset", "--filter-expr"]);
                let program_arguments = command.remove_cargo_filters();
                if !program_arguments.is_empty() {
                    command.tokens.push(Token::plain("--"));
                    command.tokens.extend(program_arguments);
                }
                let filter = names
                    .iter()
                    .map(|name| format!("test(={name})"))
                    .collect::<Vec<_>>()
                    .join(" or ");
                added.extend([Token::plain("-E"), Token::quoted(&filter, shell)?]);
            }
            // pytest remembers them itself. Names of tests are relative to a folder it chooses.
            Framework::Pytest => {
                if !command.has(&["--lf", "--last-failed"]) {
                    added.push(Token::plain("--lf"));
                }
            }
            Framework::Unittest => {
                command.remove_option(&["-k"]);
                for name in &names {
                    added.extend([Token::plain("-k"), Token::quoted(name, shell)?]);
                }
                let is_discovery = command.values().next() == Some("discover");
                let position = start + usize::from(is_discovery);
                command.tokens.splice(position..position, added);
                return Some(command);
            }
            Framework::NodeTest => {
                command.remove_option(&["--test-name-pattern"]);
                for name in &names {
                    // Older versions compare only the last name, newer ones that of the parents too.
                    let pattern = format!("--test-name-pattern=(^| ){}$", escape_pattern(name));
                    added.push(Token::quoted(&pattern, shell)?);
                }
            }
            Framework::Jest | Framework::Vitest => {
                command.remove_option(&["-t", "--testNamePattern"]);
                let position =
                    start + usize::from(matches!(command.values().next(), Some("run" | "related")));
                // The space makes the shell put it in quotes, without which `cmd.exe` would take the
                // bar for one of its own. No name starts with a space.
                let pattern = format!("--testNamePattern=^(?! )({})$", alternatives(&names));
                added.push(Token::quoted(&pattern, shell)?);
                command.tokens.splice(position..position, added);
                return Some(command);
            }
            Framework::Mocha => {
                command.remove_option(&["-g", "--grep", "-f", "--fgrep"]);
                // As for Jest, the space makes the shell put it in quotes.
                let pattern = format!("--grep=^(?! )({})$", alternatives(&names));
                added.push(Token::quoted(&pattern, shell)?);
            }
            // It has no filter that takes the full name of a test.
            Framework::BunTest => return None,
            Framework::GoTest => {
                command.remove_option(&["-run", "--run"]);
                added.extend([
                    Token::plain("-run"),
                    Token::quoted(&format!("^({})$", alternatives(&names)), shell)?,
                ]);
            }
        }
        command.tokens.splice(start..start, added);
        Some(command)
    }

    /// Leaves the options of Cargo and gives those of the test program behind `--`.
    fn remove_cargo_filters(&mut self) -> Vec<Token> {
        let start = self.arguments.min(self.tokens.len());
        let mut arguments = self.tokens.split_off(start);
        let mut program_arguments = Vec::new();
        if let Some(position) = arguments.iter().position(|token| token.value == "--") {
            program_arguments.extend(arguments.drain(position..).skip(1));
        }
        remove_filters(&mut arguments, false);
        remove_filters(&mut program_arguments, true);
        self.tokens.extend(arguments);
        program_arguments
    }

    pub fn line(&self) -> String {
        self.tokens
            .iter()
            .map(|token| token.raw.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn alternatives(names: &[String]) -> String {
    let mut patterns = Vec::new();
    for name in names {
        let pattern = escape_pattern(name);
        if !patterns.contains(&pattern) {
            patterns.push(pattern);
        }
    }
    patterns.join("|")
}

impl Framework {
    /// The name by which the framework knows the test at a place in the tree. The first part of the
    /// place is the program, the package or the file.
    fn test_name(self, path: &[String]) -> Option<String> {
        let names = path.get(1..).filter(|names| !names.is_empty())?;
        Some(match self {
            Self::CargoTest | Self::Nextest => names.join("::"),
            // Behind the method can be the parameters of a subtest.
            Self::Unittest => path.get(..3)?.join("."),
            // Go starts a subtest through its test.
            Self::GoTest => names.first()?.clone(),
            Self::Pytest => names.last()?.clone(),
            Self::NodeTest => names.last()?.clone(),
            Self::Jest | Self::Vitest | Self::Mocha | Self::BunTest => names.join(" "),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn framework(line: &str) -> Option<Framework> {
        detect(line).map(|command| command.framework)
    }

    fn reporting(line: &str) -> String {
        detect(line)
            .expect("it runs tests")
            .reporting_line(ShellKind::Posix)
    }

    fn rerun(line: &str, tests: &[&[&str]]) -> String {
        let tests = tests
            .iter()
            .map(|path| path.iter().map(|name| name.to_string()).collect())
            .collect::<Vec<Vec<String>>>();
        detect(line)
            .expect("it runs tests")
            .for_tests(&tests, ShellKind::Pwsh)
            .expect("there is something to run")
            .line()
    }

    #[test]
    fn finds_the_framework_of_a_command() {
        for (line, expected) in [
            ("cargo test", Framework::CargoTest),
            ("cargo +nightly --locked t -p demo", Framework::CargoTest),
            ("cargo nextest run", Framework::Nextest),
            ("pytest tests", Framework::Pytest),
            (
                r"& 'C:\Program Files\Python\python.exe' -m pytest",
                Framework::Pytest,
            ),
            ("python3.12 -m unittest", Framework::Unittest),
            ("node --test", Framework::NodeTest),
            ("npx jest", Framework::Jest),
            ("npm exec -- jest --runInBand a.test.js", Framework::Jest),
            ("npm.cmd exec -- vitest run", Framework::Vitest),
            ("pnpm vitest", Framework::Vitest),
            ("go test ./...", Framework::GoTest),
            ("npx mocha test", Framework::Mocha),
            ("mocha --recursive", Framework::Mocha),
            ("bun test", Framework::BunTest),
        ] {
            assert_eq!(framework(line), Some(expected), "{line}");
        }
    }

    #[test]
    fn other_commands_keep_their_plain_console() {
        for line in [
            "",
            "cargo run",
            "cargo test --no-run",
            "cargo test -- --list",
            "cargo build && cargo test",
            "cargo test; exit",
            "cargo test > log.txt",
            "python -m http.server",
            "python tests.py -m pytest",
            "node server.js --test",
            "node --test --test-reporter=dot",
            "npm test",
            // npm would keep the options for itself.
            "npm exec jest",
            "vitest watch",
            "jest --watch",
            "go run .",
            "go test -bench .",
            "go build",
            "echo 'cargo test",
            "mocha --watch",
            "mocha -R dot",
            "bun test --reporter=dots",
            "bun run build",
        ] {
            assert_eq!(framework(line), None, "{line}");
        }
    }

    #[test]
    fn asks_for_the_name_of_each_test() {
        assert_eq!(
            reporting("cargo test -p demo -- --nocapture --include-ignored works"),
            "cargo test -p demo -- --show-output --include-ignored works"
        );
        assert_eq!(reporting("cargo test"), "cargo test");
        assert_eq!(
            reporting("python -m pytest 'a b.py'"),
            "python -m pytest -vv --durations=0 'a b.py'"
        );
        assert_eq!(
            reporting("python -m unittest discover -s tests"),
            "python -m unittest discover -v -s tests"
        );
        assert_eq!(
            reporting("node --test a.test.js"),
            "node --test --test-reporter=tap a.test.js"
        );
        assert_eq!(
            reporting("npm exec -- jest --runInBand a.test.js"),
            "npm exec -- jest --verbose --runInBand a.test.js"
        );
        assert_eq!(
            reporting("npx vitest run a.test.ts"),
            "npx vitest run --reporter=verbose a.test.ts"
        );
        assert_eq!(
            reporting("vitest a.test.ts"),
            "vitest run --reporter=verbose a.test.ts"
        );
        assert_eq!(
            reporting(r"go test -run \^TestA\$"),
            r"go test -json -run \^TestA\$"
        );
        assert_eq!(reporting("go test -json"), "go test -json");
        assert_eq!(
            detect("npm exec -- jest a.test.js")
                .expect("it runs tests")
                .reporting_line(ShellKind::Pwsh),
            "npm exec '--' jest --verbose a.test.js"
        );
    }

    #[test]
    fn runs_only_the_failed_tests_again() {
        assert_eq!(
            rerun(
                "cargo test -p demo works -- --test-threads 1 other",
                &[
                    &["demo (src/lib.rs)", "tests", "one"],
                    &["demo (src/lib.rs)", "two"]
                ]
            ),
            "cargo test -p demo -- --test-threads 1 --exact tests::one two"
        );
        assert_eq!(
            rerun(
                "cargo test --doc",
                &[&["Doc-tests demo", "src/lib.rs - add (line 3)"]]
            ),
            "cargo test --doc -- --exact 'src/lib.rs - add (line 3)'"
        );
        assert_eq!(
            rerun("cargo nextest run works", &[&["demo", "a", "b"]]),
            "cargo nextest run -E 'test(=a::b)'"
        );
        assert_eq!(
            rerun("pytest tests", &[&["tests/a.py", "test_x"]]),
            "pytest --lf tests"
        );
        assert_eq!(
            rerun(
                "python -m unittest discover -s tests",
                &[&["test_a", "TestA", "test_x"]]
            ),
            "python -m unittest discover -k test_a.TestA.test_x -s tests"
        );
        assert_eq!(
            rerun(
                "npx jest -t old a.test.js",
                &[&["a.test.js", "sum", "adds 1.5"], &["a.test.js", "fails"]]
            ),
            r"npx jest '--testNamePattern=^(?! )(sum adds 1\.5|fails)$' a.test.js"
        );
        assert_eq!(
            rerun(
                "go test -run=TestOld ./...",
                &[&["demo", "TestA", "sub"], &["demo", "TestA"]]
            ),
            "go test -run '^(TestA)$' ./..."
        );
    }

    #[test]
    fn nothing_failed_gives_nothing_to_run() {
        let command = detect("cargo test").expect("it runs tests");
        assert_eq!(command.for_tests(&[], ShellKind::Pwsh), None);
        // A program that did not even start its tests has no name to run.
        assert_eq!(
            command.for_tests(&[vec!["demo (src/lib.rs)".to_string()]], ShellKind::Pwsh),
            None
        );
    }

    #[test]
    fn reads_the_tests_of_a_script() {
        let reporting = |line: &str, script: &str, shell: ShellKind| {
            detect_script(line, script).map(|command| command.reporting_line(shell))
        };
        for (line, script, expected) in [
            ("npm run test", "jest", "npm run test -- --verbose"),
            ("npm.cmd test", "jest --ci", "npm.cmd test -- --verbose"),
            (
                "npm run test -- a.test.js",
                "vitest",
                "npm run test -- a.test.js --run --reporter=verbose",
            ),
            (
                "npm run unit",
                "vitest run",
                "npm run unit -- --reporter=verbose",
            ),
            (
                "bun run test",
                "mocha test",
                "bun run test --reporter=json-stream --no-parallel",
            ),
            ("npm run test", "node --test", "npm run test"),
        ] {
            assert_eq!(
                reporting(line, script, ShellKind::Posix).as_deref(),
                Some(expected),
                "{line}: {script}"
            );
        }
        assert_eq!(
            reporting("npm.cmd run test", "jest", ShellKind::Pwsh).as_deref(),
            Some("npm.cmd run test '--' --verbose")
        );
        let node = detect_script("npm test", "node --test a.test.js").expect("it runs tests");
        assert_eq!(node.node_options(), Some("--test-reporter=tap"));
        assert!(!node.can_select_tests());

        for (line, script) in [
            ("npm run test", "jest && eslint ."),
            ("npm run test", "jest --watch"),
            ("npm run test -- --watch", "jest"),
            ("npm run test", "tsc"),
            ("npm run test", "cargo test"),
            ("npm run test", "node --test --test-reporter=dot"),
            ("npm run test --workspace a", "jest"),
            ("npm install", "jest"),
            ("yarn run test", "jest"),
        ] {
            assert_eq!(detect_script(line, script), None, "{line}: {script}");
        }
        assert_eq!(
            script_call("npm run build").expect("a script").script,
            "build"
        );

        let only = vec![vec![
            "a.test.js".to_string(),
            "sum".to_string(),
            "adds".to_string(),
        ]];
        let selected = |line: &str, script: &str| {
            detect_script(line, script)
                .expect("it runs tests")
                .for_tests(&only, ShellKind::Pwsh)
                .map(|command| command.line())
        };
        assert_eq!(
            selected("npm run test", "jest").as_deref(),
            Some("npm run test '--' '--testNamePattern=^(?! )(sum adds)$'")
        );
        assert_eq!(selected("npm run test", "jest -t other"), None);
        assert_eq!(
            rerun("npx mocha --fgrep old", &[&["a.js", "sum", "adds"]]),
            "npx mocha '--grep=^(?! )(sum adds)$'"
        );
    }

    #[test]
    fn bun_writes_its_report_into_a_file() {
        let mut command = detect("bun test unit").expect("it runs tests");
        command.set_report_file(Path::new("report file.xml"));
        assert_eq!(
            command.reporting_line(ShellKind::Pwsh),
            "bun test --reporter=junit '--reporter-outfile=report file.xml' unit"
        );
        assert!(!command.can_select_tests());
    }

    #[test]
    fn keeps_what_a_shell_reads_in_quotes() {
        let line = r#"npm exec -- jest --testNamePattern "\"adds 1\"" "C:/a b/a.test.js""#;
        let command = detect(line).expect("it runs tests");
        assert_eq!(command.line(), line);
    }
}
