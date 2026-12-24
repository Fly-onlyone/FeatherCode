//! Feather: takes a command line of PowerShell or Bash apart, up to the cursor, and writes a word
//! back into it the way the shell wants it.

use terminal::CommandShell;

/// Commands that run the command behind them.
const WRAPPERS: [&str; 9] = [
    "sudo", "gsudo", "winpty", "time", "nohup", "command", "exec", "env", "builtin",
];
const BASH_KEYWORDS: [&str; 9] = [
    "if", "then", "elif", "else", "while", "until", "do", "!", "coproc",
];

/// The command at the cursor. Pipes and separators before it are gone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ParsedLine {
    /// The words before the one at the cursor, without their quotes.
    pub(crate) words: Vec<String>,
    pub(crate) current: CurrentWord,
    /// Whether the word is the file of a redirection.
    pub(crate) is_redirection: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CurrentWord {
    /// Where it starts in the line, with its quote.
    pub(crate) start: usize,
    /// Without quotes.
    pub(crate) text: String,
    /// The quote that is still open.
    pub(crate) quote: Option<char>,
}

#[derive(Default)]
struct Parser {
    words: Vec<String>,
    word: Option<CurrentWord>,
    /// What the word looks like before its quotes are gone.
    is_plain: bool,
    has_variable: bool,
    is_redirection: bool,
    /// Behind a closed bracket nobody can say what a word means.
    is_unclear: bool,
}

impl Parser {
    fn push(&mut self, character: char, offset: usize) {
        let word = self.word.get_or_insert_with(|| {
            self.is_plain = true;
            self.has_variable = false;
            CurrentWord {
                start: offset,
                ..CurrentWord::default()
            }
        });
        word.text.push(character);
    }

    fn open_quote(&mut self, quote: char, offset: usize) {
        let word = self.word.get_or_insert_with(|| {
            self.has_variable = false;
            CurrentWord {
                start: offset,
                ..CurrentWord::default()
            }
        });
        word.quote = Some(quote);
        self.is_plain = false;
    }

    fn quote(&self) -> Option<char> {
        self.word.as_ref()?.quote
    }

    fn close_quote(&mut self) {
        if let Some(word) = &mut self.word {
            word.quote = None;
        }
    }

    fn end_word(&mut self, shell: CommandShell) {
        let Some(word) = self.word.take() else {
            return;
        };
        if std::mem::take(&mut self.is_redirection) {
            return;
        }
        // The value of an assignment can have quotes, a keyword can't.
        if (self.is_plain || word.text.contains('=')) && self.is_before_command(&word.text, shell) {
            return;
        }
        // `$x = command`
        if shell == CommandShell::PowerShell
            && word.text == "="
            && matches!(self.words.as_slice(), [variable] if variable.starts_with('$'))
        {
            self.words.clear();
            return;
        }
        self.words.push(word.text);
    }

    /// Whether a word leaves the next one the place of the command.
    fn is_before_command(&self, word: &str, shell: CommandShell) -> bool {
        if !self.words.is_empty() {
            return false;
        }
        let is_assignment = || {
            word.split_once('=').is_some_and(|(name, _)| {
                !name.is_empty()
                    && name
                        .chars()
                        .all(|character| character.is_alphanumeric() || character == '_')
            })
        };
        WRAPPERS.contains(&word)
            || shell == CommandShell::Bash && (BASH_KEYWORDS.contains(&word) || is_assignment())
    }

    fn end_command(&mut self) {
        *self = Self::default();
    }
}

/// `None` where nothing can be offered: in a comment, in the name of a variable, and behind
/// something that only the shell can work out.
pub(crate) fn parse(line: &str, shell: CommandShell) -> Option<ParsedLine> {
    let is_power_shell = shell == CommandShell::PowerShell;
    let escape = if is_power_shell { '`' } else { '\\' };
    let mut parser = Parser::default();
    let mut characters = line.char_indices().peekable();
    let mut previous = None;
    while let Some((offset, character)) = characters.next() {
        let before = previous.replace(character);
        match parser.quote() {
            Some('\'') => {
                if character != '\'' {
                    parser.push(character, offset);
                } else if is_power_shell && characters.next_if(|(_, next)| *next == '\'').is_some()
                {
                    parser.push('\'', offset);
                } else {
                    parser.close_quote();
                }
                continue;
            }
            Some(_) => {
                if character == escape {
                    match characters.next_if(|(_, next)| {
                        is_power_shell || matches!(next, '"' | '\\' | '$' | '`')
                    }) {
                        Some((_, next)) => parser.push(next, offset),
                        None => parser.push(character, offset),
                    }
                } else if character != '"' {
                    parser.has_variable |= character == '$' || character == '`' && !is_power_shell;
                    parser.push(character, offset);
                } else if is_power_shell && characters.next_if(|(_, next)| *next == '"').is_some() {
                    parser.push('"', offset);
                } else {
                    parser.close_quote();
                }
                continue;
            }
            None => {}
        }
        let is_at_start = parser.word.is_none();
        match character {
            _ if character == escape => match characters.next() {
                // The line goes on behind the break.
                Some((_, '\n')) => parser.end_word(shell),
                Some((_, next)) => {
                    parser.push(next, offset);
                    parser.is_plain = false;
                }
                // The next character decides what this one means.
                None => return None,
            },
            '\'' | '"' => parser.open_quote(character, offset),
            '\n' | ';' | '|' => parser.end_command(),
            // `2>&1`
            '&' if before == Some('>') => parser.push(character, offset),
            '&' => parser.end_command(),
            '#' if is_at_start => return None,
            '(' if is_at_start || before == Some('$') => parser.end_command(),
            '{' if is_at_start => parser.end_command(),
            '(' => {
                parser.end_word(shell);
                parser.is_unclear = true;
            }
            ')' => {
                parser.end_word(shell);
                parser.is_unclear = true;
            }
            '}' if is_at_start => parser.is_unclear = true,
            '>' | '<' => {
                // The number of a stream, as in `2>`.
                let is_stream = parser.is_plain
                    && parser.word.as_ref().is_some_and(|word| {
                        word.text
                            .chars()
                            .all(|character| character.is_ascii_digit() || character == '*')
                    });
                if is_stream {
                    parser.word = None;
                }
                parser.end_word(shell);
                parser.is_redirection = true;
            }
            _ if character.is_whitespace() => parser.end_word(shell),
            _ => {
                parser.push(character, offset);
                parser.has_variable |= character == '$' || character == '`' && !is_power_shell;
            }
        }
    }
    let has_word = parser.word.is_some();
    if parser.is_unclear || has_word && parser.has_variable {
        return None;
    }
    let is_redirection = parser.is_redirection;
    let current = parser.word.unwrap_or_else(|| CurrentWord {
        start: line.len(),
        ..CurrentWord::default()
    });
    Some(ParsedLine {
        words: parser.words,
        current,
        is_redirection,
    })
}

/// PowerShell takes the typographic marks for quotes as well, so a name with one of them could end
/// its own quotes and have the rest of it run.
const POWER_SHELL_SINGLE_QUOTES: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}'];
const POWER_SHELL_DOUBLE_QUOTES: [char; 4] = ['"', '\u{201c}', '\u{201d}', '\u{201e}'];

/// What a word becomes in the line, and how many characters before its end the cursor belongs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WrittenWord {
    pub(crate) text: String,
    pub(crate) cells_back: usize,
}

/// Writes a value in place of the word at the cursor. The end of a folder stays open for what
/// comes behind it.
pub(crate) fn written(
    value: &str,
    current: &CurrentWord,
    is_command: bool,
    next: char,
    shell: CommandShell,
) -> WrittenWord {
    let is_folder = value.ends_with(['/', '\\']);
    let plain = |text: String| WrittenWord {
        text,
        cells_back: 0,
    };
    if let Some(quote) = current.quote {
        let escaped = match (shell, quote) {
            (CommandShell::PowerShell, '\'') => with_quotes_doubled(value),
            (CommandShell::PowerShell, _) => {
                let mut special = vec!['`', '$'];
                special.extend(POWER_SHELL_DOUBLE_QUOTES);
                escaped(value, &special, '`')
            }
            // Bash knows no way to write this one between them.
            (CommandShell::Bash, '\'') => value.replace('\'', r"'\''"),
            (CommandShell::Bash, _) => escaped(value, &['\\', '"', '$', '`'], '\\'),
        };
        let end = if is_folder || next == quote {
            String::new()
        } else {
            quote.to_string()
        };
        return plain(format!("{quote}{escaped}{end}"));
    }
    let needs_care = |character: char| {
        character.is_whitespace()
            || matches!(
                character,
                '\'' | '"' | '`' | '$' | '&' | '|' | ';' | '(' | ')' | '<' | '>' | '{' | '}'
            )
            || shell == CommandShell::PowerShell
                && (character == ','
                    || POWER_SHELL_SINGLE_QUOTES.contains(&character)
                    || POWER_SHELL_DOUBLE_QUOTES.contains(&character))
            || shell == CommandShell::Bash
                && matches!(character, '\\' | '*' | '?' | '[' | ']' | '!' | '#')
    };
    let has_special_start = value.starts_with(['@', '#']) && shell == CommandShell::PowerShell;
    if !value.contains(needs_care) && !has_special_start {
        return plain(value.to_string());
    }
    match shell {
        CommandShell::PowerShell => {
            let call = if is_command { "& " } else { "" };
            WrittenWord {
                text: format!("{call}'{}'", with_quotes_doubled(value)),
                cells_back: usize::from(is_folder),
            }
        }
        CommandShell::Bash => {
            let mut text = String::new();
            for character in value.chars() {
                if needs_care(character) {
                    text.push('\\');
                }
                text.push(character);
            }
            plain(text)
        }
    }
}

/// Inside single quotes PowerShell reads two of them as one.
fn with_quotes_doubled(value: &str) -> String {
    let mut text = String::new();
    for character in value.chars() {
        if POWER_SHELL_SINGLE_QUOTES.contains(&character) {
            text.push(character);
        }
        text.push(character);
    }
    text
}

fn escaped(value: &str, special: &[char], escape: char) -> String {
    let mut text = String::new();
    for character in value.chars() {
        if special.contains(&character) {
            text.push(escape);
        }
        text.push(character);
    }
    text
}

/// What to type so that a word becomes another one: how many characters to remove, and the text.
pub(crate) fn difference(typed: &str, wanted: &str) -> (usize, String) {
    let same = typed
        .chars()
        .zip(wanted.chars())
        .take_while(|(typed, wanted)| typed == wanted)
        .count();
    (
        typed.chars().count() - same,
        wanted.chars().skip(same).collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use CommandShell::{Bash, PowerShell};

    fn parsed(line: &str, shell: CommandShell) -> Option<(Vec<String>, String)> {
        let parsed = parse(line, shell)?;
        Some((parsed.words, parsed.current.text))
    }

    fn words(words: &[&str], current: &str) -> Option<(Vec<String>, String)> {
        Some((
            words.iter().map(ToString::to_string).collect(),
            current.to_string(),
        ))
    }

    #[test]
    fn the_command_at_the_cursor_counts() {
        for shell in [PowerShell, Bash] {
            for (line, expected) in [
                ("", words(&[], "")),
                ("  gi", words(&[], "gi")),
                ("git ", words(&["git"], "")),
                ("git  checkout ma", words(&["git", "checkout"], "ma")),
                ("cat a | gre", words(&[], "gre")),
                ("cd a; git s", words(&["git"], "s")),
                ("cd a && git s", words(&["git"], "s")),
                ("cd a || git s", words(&["git"], "s")),
                ("cd a\ngit s", words(&["git"], "s")),
                ("echo $(git s", words(&["git"], "s")),
                ("sudo git s", words(&["git"], "s")),
                ("git log 2>&1 | mor", words(&[], "mor")),
                ("git log 2>&1 --one", words(&["git", "log"], "--one")),
                (
                    "git log HEAD@{1} --one",
                    words(&["git", "log", "HEAD@{1}"], "--one"),
                ),
                ("git show 'a; b' c", words(&["git", "show", "a; b"], "c")),
                ("echo # git s", None),
                ("echo $HO", None),
                ("echo \"$HO", None),
                ("$(git log) s", None),
            ] {
                assert_eq!(parsed(line, shell), expected, "{shell:?} {line:?}");
            }
        }
    }

    #[test]
    fn each_shell_has_its_own_rules() {
        for (line, shell, expected) in [
            (
                "& 'C:\\Program Files\\a.exe' b",
                PowerShell,
                words(&["C:\\Program Files\\a.exe"], "b"),
            ),
            ("$x = git s", PowerShell, words(&["git"], "s")),
            ("if ($y) { git s", PowerShell, words(&["git"], "s")),
            ("ls | % { git s", PowerShell, words(&["git"], "s")),
            ("cd 'it''s", PowerShell, words(&["cd"], "it's")),
            ("cd a` b", PowerShell, words(&["cd"], "a b")),
            ("cd C:\\Users\\", PowerShell, words(&["cd"], "C:\\Users\\")),
            ("[Math]::Max(a", PowerShell, None),
            ("A=1 B='2 3' git s", Bash, words(&["git"], "s")),
            ("if git s", Bash, words(&["git"], "s")),
            ("cd a\\ b/", Bash, words(&["cd"], "a b/")),
            ("cd a\\", Bash, None),
            ("cd \"a b", Bash, words(&["cd"], "a b")),
            (
                "git config a=b s",
                Bash,
                words(&["git", "config", "a=b"], "s"),
            ),
        ] {
            assert_eq!(parsed(line, shell), expected, "{line:?}");
        }
        let line = parse("cat a > \"my f", Bash).unwrap();
        assert!(line.is_redirection);
        assert_eq!(
            line.current,
            CurrentWord {
                start: 8,
                text: "my f".to_string(),
                quote: Some('"'),
            }
        );
        let line = parse("cat a > b c", Bash).unwrap();
        assert!(!line.is_redirection);
        assert_eq!(line.words, ["cat", "a"]);
    }

    #[test]
    fn a_word_is_written_the_way_the_shell_reads_it() {
        let write = |value: &str, line: &str, is_command: bool, next: char, shell| {
            let current = parse(line, shell).unwrap().current;
            let written = written(value, &current, is_command, next, shell);
            (written.text, written.cells_back)
        };
        let plain = |text: &str| (text.to_string(), 0);
        for (value, line, shell, expected) in [
            ("src\\", "cd s", PowerShell, plain("src\\")),
            (
                "Program Files\\",
                "cd p",
                PowerShell,
                ("'Program Files\\'".to_string(), 1),
            ),
            ("it's.txt", "cat i", PowerShell, plain("'it''s.txt'")),
            ("a b\\", "cd 'a", PowerShell, plain("'a b\\")),
            ("a $b.txt", "cat \"a", PowerShell, plain("\"a `$b.txt\"")),
            ("@scope", "npm i @", PowerShell, plain("'@scope'")),
            (
                "a\u{2019};b.txt",
                "cat a",
                PowerShell,
                plain("'a\u{2019}\u{2019};b.txt'"),
            ),
            (
                "a\u{2018}b.txt",
                "cat 'a",
                PowerShell,
                plain("'a\u{2018}\u{2018}b.txt'"),
            ),
            (
                "a\u{201d};b.txt",
                "cat \"a",
                PowerShell,
                plain("\"a`\u{201d};b.txt\""),
            ),
            ("Program Files/", "cd p", Bash, plain("Program\\ Files/")),
            ("it's.txt", "cat i", Bash, plain("it\\'s.txt")),
            ("a b.txt", "cat \"a", Bash, plain("\"a b.txt\"")),
            ("feature/a#1", "git switch f", Bash, plain("feature/a\\#1")),
        ] {
            assert_eq!(write(value, line, false, ' ', shell), expected, "{line}");
        }
        assert_eq!(
            write("a b.txt", "cat 'a", false, '\'', PowerShell),
            plain("'a b.txt"),
            "the quote is there already"
        );
        assert_eq!(
            write(".\\my tool.exe", ".\\m", true, ' ', PowerShell),
            plain("& '.\\my tool.exe'")
        );
    }

    #[test]
    fn only_what_differs_is_typed() {
        assert_eq!(difference("chec", "checkout"), (0, "kout".to_string()));
        assert_eq!(difference("DOC", "docs"), (3, "docs".to_string()));
        assert_eq!(difference("Dä", "D'x"), (1, "'x".to_string()));
        assert_eq!(difference("same", "same"), (0, String::new()));
    }
}
