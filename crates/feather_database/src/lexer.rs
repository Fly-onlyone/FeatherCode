use crate::Engine;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TokenKind {
    Word,
    QuotedIdentifier,
    String,
    Number,
    Punctuation,
    Comment,
    /// `/*!80000` or the `*/` that ends it. MySQL runs what is between them.
    ExecutableComment,
    /// What ends a statement: `;`, or what `DELIMITER` set.
    Delimiter,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Token {
    pub kind: TokenKind,
    pub range: Range<usize>,
    /// False for a string, a quoted name or a comment that the text ends in.
    pub is_terminated: bool,
}

impl Token {
    pub fn text<'a>(&self, source: &'a str) -> &'a str {
        source.get(self.range.clone()).unwrap_or("")
    }

    pub fn is_word(&self, source: &str, word: &str) -> bool {
        self.kind == TokenKind::Word && self.text(source).eq_ignore_ascii_case(word)
    }

    pub fn is_any_word(&self, source: &str, words: &[&str]) -> bool {
        words.iter().any(|word| self.is_word(source, word))
    }

    pub fn is_punctuation(&self, source: &str, character: &str) -> bool {
        self.kind == TokenKind::Punctuation && self.text(source) == character
    }

    /// The name this token stands for, without its quotes, or `None` when it is no name.
    pub fn name(&self, source: &str) -> Option<String> {
        let text = self.text(source);
        match self.kind {
            TokenKind::Word => Some(text.to_string()),
            TokenKind::QuotedIdentifier => {
                let quote = text.chars().next()?;
                let closing = if quote == '[' { ']' } else { quote };
                let inner = text.strip_prefix(quote)?;
                let inner = inner.strip_suffix(closing).unwrap_or(inner);
                Some(if quote == '[' {
                    inner.to_string()
                } else {
                    inner.replace(&format!("{quote}{quote}"), &quote.to_string())
                })
            }
            _ => None,
        }
    }
}

pub(crate) struct Lexer<'a> {
    source: &'a str,
    engine: Engine,
    position: usize,
    delimiter: String,
    in_executable_comment: bool,
}

impl<'a> Lexer<'a> {
    pub fn new(source: &'a str, engine: Engine) -> Self {
        Self {
            source,
            engine,
            position: 0,
            delimiter: ";".to_string(),
            in_executable_comment: false,
        }
    }

    pub fn delimiter(&self) -> &str {
        &self.delimiter
    }

    /// Reads the rest of the line as the new delimiter, like the `mysql` program does.
    pub fn read_delimiter_command(&mut self) {
        let rest = self.rest();
        let line = rest.split('\n').next().unwrap_or("");
        let length = line.len();
        let delimiter = line.trim().split(char::is_whitespace).next().unwrap_or("");
        if !delimiter.is_empty() {
            self.delimiter = delimiter.to_string();
        }
        self.position += length;
    }

    fn rest(&self) -> &'a str {
        self.source.get(self.position..).unwrap_or("")
    }

    fn peek(&self, offset: usize) -> Option<u8> {
        self.source.as_bytes().get(self.position + offset).copied()
    }

    fn token(&mut self, kind: TokenKind, length: usize, is_terminated: bool) -> Token {
        let start = self.position;
        let mut end = (start + length).min(self.source.len());
        while !self.source.is_char_boundary(end) {
            end += 1;
        }
        self.position = end;
        Token {
            kind,
            range: start..end,
            is_terminated,
        }
    }

    /// The length of a quoted text at `offset`, the quotes included, and whether it ends.
    fn quoted_length(&self, offset: usize, quote: u8, backslash_escapes: bool) -> (usize, bool) {
        let bytes = self.source.as_bytes();
        let start = self.position + offset;
        let mut position = start + 1;
        while let Some(&byte) = bytes.get(position) {
            if byte == b'\\' && backslash_escapes {
                position += 2;
            } else if byte == quote {
                if bytes.get(position + 1) == Some(&quote) {
                    position += 2;
                } else {
                    return (position + 1 - self.position, true);
                }
            } else {
                position += 1;
            }
        }
        (self.source.len() - self.position, false)
    }

    fn quoted(&mut self, kind: TokenKind, offset: usize, quote: u8, escapes: bool) -> Token {
        let (length, is_terminated) = self.quoted_length(offset, quote, escapes);
        self.token(kind, length, is_terminated)
    }

    fn line_comment(&mut self) -> Token {
        let length = self.rest().find('\n').unwrap_or(self.rest().len());
        self.token(TokenKind::Comment, length, true)
    }

    fn block_comment(&mut self) -> Token {
        let rest = self.rest();
        let nests = self.engine == Engine::PostgreSql;
        let bytes = rest.as_bytes();
        let mut depth = 0_usize;
        let mut position = 0;
        while position < bytes.len() {
            match (bytes.get(position), bytes.get(position + 1)) {
                (Some(b'/'), Some(b'*')) if depth == 0 || nests => {
                    depth += 1;
                    position += 2;
                }
                (Some(b'*'), Some(b'/')) => {
                    depth -= 1;
                    position += 2;
                    if depth == 0 {
                        return self.token(TokenKind::Comment, position, true);
                    }
                }
                _ => position += 1,
            }
        }
        self.token(TokenKind::Comment, rest.len(), false)
    }

    fn executable_comment_start(&self) -> Option<usize> {
        if !self.engine.is_mysql_family() {
            return None;
        }
        let rest = self.rest();
        let (prefix, after) = if let Some(after) = rest.strip_prefix("/*!") {
            (3, after)
        } else {
            (4, rest.strip_prefix("/*M!")?)
        };
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        Some(prefix + digits)
    }

    fn dollar_quoted(&mut self) -> Option<Token> {
        let rest = self.rest();
        let tag_length = rest.get(1..)?.find('$')?;
        let tag = rest.get(..tag_length + 2)?;
        let name = rest.get(1..tag_length + 1)?;
        let is_name = name
            .chars()
            .all(|character| character == '_' || character.is_alphanumeric())
            && !name.starts_with(|character: char| character.is_ascii_digit());
        if !is_name {
            return None;
        }
        let body = rest.get(tag.len()..)?;
        Some(match body.find(tag) {
            Some(length) => self.token(TokenKind::String, length + tag.len() * 2, true),
            None => self.token(TokenKind::String, rest.len(), false),
        })
    }

    fn word(&mut self) -> Token {
        let rest = self.rest();
        // `END$$` is the word END and the delimiter `$$`, although `$` can be in a name.
        let is_custom_delimiter = self.delimiter != ";";
        let length = rest
            .char_indices()
            .find(|(index, character)| {
                !is_word_character(*character)
                    || is_custom_delimiter
                        && *index > 0
                        && rest
                            .get(*index..)
                            .is_some_and(|rest| rest.starts_with(&self.delimiter))
            })
            .map_or(rest.len(), |(index, _)| index);
        let word = rest.get(..length).unwrap_or("");
        let quote = self.peek(length);
        if quote == Some(b'\'') {
            match self.engine {
                Engine::PostgreSql if word.eq_ignore_ascii_case("e") => {
                    return self.quoted(TokenKind::String, length, b'\'', true);
                }
                Engine::PostgreSql | Engine::Sqlite
                    if ["b", "x", "n"]
                        .iter()
                        .any(|kind| word.eq_ignore_ascii_case(kind)) =>
                {
                    return self.quoted(TokenKind::String, length, b'\'', false);
                }
                Engine::MySql | Engine::MariaDb
                    if ["b", "x", "n"]
                        .iter()
                        .any(|kind| word.eq_ignore_ascii_case(kind))
                        || word.starts_with('_') =>
                {
                    return self.quoted(TokenKind::String, length, b'\'', true);
                }
                _ => {}
            }
        }
        // PostgreSQL: U&'...' and U&"...".
        if self.engine == Engine::PostgreSql
            && word.eq_ignore_ascii_case("u")
            && quote == Some(b'&')
        {
            match self.peek(length + 1) {
                Some(b'\'') => return self.quoted(TokenKind::String, length + 1, b'\'', false),
                Some(b'"') => {
                    return self.quoted(TokenKind::QuotedIdentifier, length + 1, b'"', false);
                }
                _ => {}
            }
        }
        self.token(TokenKind::Word, length, true)
    }

    fn number(&mut self) -> Token {
        let rest = self.rest();
        let mut previous = '0';
        let length = rest
            .char_indices()
            .find(|(_, character)| {
                let is_part = character.is_ascii_alphanumeric()
                    || matches!(character, '.' | '_')
                    || matches!(character, '+' | '-') && matches!(previous, 'e' | 'E');
                previous = *character;
                !is_part
            })
            .map_or(rest.len(), |(index, _)| index);
        self.token(TokenKind::Number, length, true)
    }
}

impl Iterator for Lexer<'_> {
    type Item = Token;

    fn next(&mut self) -> Option<Token> {
        let rest = self.rest();
        let blank = rest.len() - rest.trim_start().len();
        self.position += blank;
        let rest = self.rest();
        let first = rest.chars().next()?;
        let second = self.peek(1);

        if rest.starts_with(&self.delimiter) && !self.in_executable_comment {
            return Some(self.token(TokenKind::Delimiter, self.delimiter.len(), true));
        }
        if self.in_executable_comment && rest.starts_with("*/") {
            self.in_executable_comment = false;
            return Some(self.token(TokenKind::ExecutableComment, 2, true));
        }
        if let Some(length) = self.executable_comment_start() {
            self.in_executable_comment = true;
            return Some(self.token(TokenKind::ExecutableComment, length, true));
        }

        let is_mysql = self.engine.is_mysql_family();
        Some(match first {
            // MySQL reads `5--1` as a subtraction.
            '-' if second == Some(b'-')
                && (!is_mysql || self.peek(2).is_none_or(|byte| byte <= b' ')) =>
            {
                self.line_comment()
            }
            '#' if is_mysql => self.line_comment(),
            '/' if second == Some(b'*') => self.block_comment(),
            '\'' => self.quoted(TokenKind::String, 0, b'\'', is_mysql),
            '"' if is_mysql => self.quoted(TokenKind::String, 0, b'"', true),
            '"' => self.quoted(TokenKind::QuotedIdentifier, 0, b'"', false),
            '`' if self.engine != Engine::PostgreSql => {
                self.quoted(TokenKind::QuotedIdentifier, 0, b'`', false)
            }
            '[' if self.engine == Engine::Sqlite => match rest.find(']') {
                Some(end) => self.token(TokenKind::QuotedIdentifier, end + 1, true),
                None => self.token(TokenKind::QuotedIdentifier, rest.len(), false),
            },
            '$' if self.engine == Engine::PostgreSql => match self.dollar_quoted() {
                Some(token) => token,
                None => self.token(TokenKind::Punctuation, 1, true),
            },
            digit if digit.is_ascii_digit() => self.number(),
            character if is_word_character(character) => self.word(),
            character => self.token(TokenKind::Punctuation, character.len_utf8(), true),
        })
    }
}

fn is_word_character(character: char) -> bool {
    character == '_' || character == '$' || character.is_alphanumeric()
}

/// The tokens that mean something, so without the comments that the server skips.
pub(crate) fn significant_tokens(source: &str, engine: Engine) -> Vec<Token> {
    Lexer::new(source, engine)
        .filter(|token| token.kind != TokenKind::Comment)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(source: &str, engine: Engine) -> Vec<&str> {
        significant_tokens(source, engine)
            .iter()
            .map(|token| token.text(source))
            .collect()
    }

    #[test]
    fn strings_of_every_engine() {
        assert_eq!(
            texts(r"select 'a\', 'b;'';'", Engine::PostgreSql),
            ["select", r"'a\'", ",", "'b;'';'"]
        );
        assert_eq!(
            texts(r"select 'a\', ''b'", Engine::MySql),
            ["select", r"'a\', ''b'"]
        );
        assert_eq!(texts(r"e'a\';' x", Engine::PostgreSql), [r"e'a\';'", "x"]);
        assert_eq!(
            texts("$$a;$b$ $$ $1 a$b$c", Engine::PostgreSql),
            ["$$a;$b$ $$", "$", "1", "a$b$c"]
        );
        assert_eq!(
            texts("$tag$ $$ ; $tag$ x", Engine::PostgreSql),
            ["$tag$ $$ ; $tag$", "x"]
        );
        assert_eq!(texts("[a;b] `c;d`", Engine::Sqlite), ["[a;b]", "`c;d`"]);
        assert_eq!(texts("a[1]", Engine::PostgreSql), ["a", "[", "1", "]"]);
    }

    #[test]
    fn comments_of_every_engine() {
        assert_eq!(texts("a -- b;\nc", Engine::Sqlite), ["a", "c"]);
        assert_eq!(texts("5--1", Engine::MySql), ["5", "-", "-", "1"]);
        assert_eq!(texts("5--1", Engine::PostgreSql), ["5"]);
        assert_eq!(texts("a # b\nc", Engine::MySql), ["a", "c"]);
        assert_eq!(texts("a /* /* b */ c */ d", Engine::PostgreSql), ["a", "d"]);
        assert_eq!(texts("a /* /* b */ c", Engine::MySql), ["a", "c"]);
        assert_eq!(
            texts("/*!40101 SET a=1 */", Engine::MySql),
            ["/*!40101", "SET", "a", "=", "1", "*/"]
        );
        assert_eq!(texts("/*!40101 SET a=1 */ x", Engine::Sqlite), ["x"]);
    }

    #[test]
    fn text_that_stops_in_the_middle_is_marked() {
        for source in ["'a", "\"a", "/* a", "$$a"] {
            let token = Lexer::new(source, Engine::PostgreSql).next().unwrap();
            assert!(!token.is_terminated, "{source}");
            assert_eq!(token.range, 0..source.len());
        }
        let token = Lexer::new("'é\\", Engine::MySql).next().unwrap();
        assert!(!token.is_terminated);
    }

    #[test]
    fn names_lose_their_quotes() {
        let source = "\"a\"\"b\" [c d] plain";
        let names: Vec<_> = significant_tokens(source, Engine::Sqlite)
            .iter()
            .filter_map(|token| token.name(source))
            .collect();
        assert_eq!(names, ["a\"b", "c d", "plain"]);
    }
}
