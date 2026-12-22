use std::path::{Path, PathBuf};

use feather_http::{Place, ScriptSource};

/// The code that runs in one engine, for the places of errors.
#[derive(Default)]
pub(crate) struct Sources {
    /// The first one is the script itself, the others are the modules it imports.
    entries: Vec<Entry>,
}

struct Entry {
    /// How QuickJS calls it. This stands in the stack of an error.
    label: String,
    path: PathBuf,
    pieces: Vec<Piece>,
}

/// QuickJS runs the common scripts and the script as one text.
struct Piece {
    source: ScriptSource,
    /// The line of the text where the piece starts, from 1.
    first_line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Location {
    pub place: Place,
    line: usize,
    column: usize,
}

impl Location {
    /// Adds the place to a sentence.
    pub fn describe(&self, text: &str) -> String {
        let file = self
            .place
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        format!(
            "{} ({file}, line {}, column {})",
            text.trim_end_matches('.'),
            self.line,
            self.column
        )
    }
}

impl Sources {
    /// Puts pieces of code together and returns the label and the text for QuickJS.
    pub fn add(&mut self, path: &Path, sources: Vec<ScriptSource>) -> (String, String) {
        let mut label = path.to_string_lossy().replace('\0', "");
        while self.entries.iter().any(|entry| entry.label == label) {
            label.push('*');
        }
        // QuickJS counts the columns of the first line in another way than those of the others.
        let mut text = "\n".to_string();
        let mut line = 2;
        let mut pieces = Vec::new();
        for source in sources {
            text.push_str(&source.code);
            text.push('\n');
            let first_line = line;
            line += line_ends(&source.code).count() + 1;
            pieces.push(Piece { source, first_line });
        }
        self.entries.push(Entry {
            label: label.clone(),
            path: path.to_path_buf(),
            pieces,
        });
        (label, text)
    }

    pub fn path(&self, label: &str) -> Option<&Path> {
        self.entries
            .iter()
            .find(|entry| entry.label == label)
            .or_else(|| self.entries.first())
            .map(|entry| entry.path.as_path())
    }

    /// The innermost place of a stack that is not in the code of this crate.
    pub fn find_in_stack(&self, stack: &str) -> Option<Location> {
        stack.lines().find_map(|frame| {
            let frame = frame.trim();
            let frame = frame.strip_suffix(')').unwrap_or(frame);
            let (rest, column) = frame.rsplit_once(':')?;
            let (rest, line) = rest.rsplit_once(':')?;
            let entry = self
                .entries
                .iter()
                .filter(|entry| {
                    rest.strip_suffix(entry.label.as_str())
                        .is_some_and(|before| before.ends_with([' ', '(']))
                })
                .max_by_key(|entry| entry.label.len())?;
            entry.locate(line.parse().ok()?, column.parse().ok()?)
        })
    }

    /// Where a module names another one.
    pub fn find_import(&self, label: &str, name: &str) -> Option<Location> {
        let entry = self.entries.iter().find(|entry| entry.label == label)?;
        entry.pieces.iter().find_map(|piece| {
            let offset = ['"', '\'']
                .iter()
                .find_map(|quote| piece.source.code.find(&format!("{quote}{name}{quote}")))?;
            let mut location = piece.locate(offset + 1);
            location.place.range.end = location.place.range.start + name.len();
            Some(location)
        })
    }

    /// The start of the script, when nothing better is known.
    pub fn start(&self) -> Option<Location> {
        let piece = self.entries.first()?.pieces.last()?;
        Some(piece.locate(0))
    }
}

impl Entry {
    /// QuickJS counts lines from 1, and columns from 1 in bytes.
    fn locate(&self, line: usize, column: usize) -> Option<Location> {
        let piece = self.pieces.iter().rfind(|piece| piece.first_line <= line)?;
        let code = &piece.source.code;
        let line_start = match line - piece.first_line {
            0 => 0,
            index => line_ends(code).nth(index - 1).unwrap_or(code.len()),
        };
        let mut offset = (line_start + column.saturating_sub(1)).min(code.len());
        while !code.is_char_boundary(offset) {
            offset -= 1;
        }
        Some(piece.locate(offset))
    }
}

impl Piece {
    fn locate(&self, offset: usize) -> Location {
        let (before, after) = self.source.code.split_at(offset);
        let characters = |text: &str| text.chars().count();
        let (line, column) = match before.rfind('\n') {
            Some(index) => (
                self.source.line + before.matches('\n').count(),
                characters(&before[index + 1..]) + 1,
            ),
            None => (self.source.line, self.source.column + characters(before)),
        };
        // The name at the place, or the one character there.
        let word: usize = after
            .chars()
            .take_while(|character| character.is_alphanumeric() || matches!(character, '_' | '$'))
            .map(char::len_utf8)
            .sum();
        let length = if word > 0 {
            word
        } else {
            after
                .chars()
                .next()
                .filter(|character| !matches!(character, '\n' | '\r'))
                .map_or(0, char::len_utf8)
        };
        let start = self.source.offset + offset;
        Location {
            place: Place {
                path: self.source.path.clone(),
                range: start..start + length,
            },
            line,
            column,
        }
    }
}

/// The offsets after each line end, in the way JavaScript counts lines.
fn line_ends(code: &str) -> impl Iterator<Item = usize> {
    code.char_indices().filter_map(|(index, character)| {
        let end = index + character.len_utf8();
        match character {
            '\r' if code[end..].starts_with('\n') => None,
            '\n' | '\r' | '\u{2028}' | '\u{2029}' => Some(end),
            _ => None,
        }
    })
}

/// Whether the code has to run as a module. Without an `import` or `export` it runs as a plain
/// script, where a variable may be used without declaring it. Taking a text or a comment for an
/// `import` does no harm, the script is then only read more strictly.
pub(crate) fn has_module_syntax(code: &str) -> bool {
    ["import", "export"].into_iter().any(|keyword| {
        code.match_indices(keyword).any(|(index, _)| {
            let before = code[..index].trim_end_matches([' ', '\t', '\u{feff}']);
            let is_statement = before.is_empty()
                || before.ends_with(['\n', '\r', ';', '}', '\u{2028}', '\u{2029}'])
                || before.ends_with("*/");
            let after = &code[index + keyword.len()..];
            let has_end = !after.starts_with(|character: char| {
                character.is_alphanumeric() || matches!(character, '_' | '$')
            });
            let next = after.trim_start();
            let is_module = if keyword == "import" {
                next.starts_with(|character: char| {
                    character.is_alphabetic()
                        || matches!(character, '"' | '\'' | '{' | '*' | '_' | '$')
                })
            } else {
                next.starts_with(['{', '*'])
                    || [
                        "async", "class", "const", "default", "function", "let", "var",
                    ]
                    .iter()
                    .any(|word| next.starts_with(word))
            };
            is_statement && has_end && is_module
        })
    })
}
