//! The parameters of a statement, `:name` and `?`, and the statement with their values in place.

use crate::{
    Engine,
    browse::signed,
    engine::is_plain_number,
    lexer::{Token, TokenKind, significant_tokens},
};
use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placeholder {
    /// What the value replaces.
    pub range: Range<usize>,
    /// The name after `:`, or `?1`, `?2` and so on in the order of the text.
    pub name: String,
}

/// Words after which a `?` can only stand for a value. PostgreSQL has `?` as an operator too.
const BEFORE_A_VALUE: &[&str] = &[
    "AND", "BETWEEN", "BY", "CASE", "ELSE", "ILIKE", "IN", "IS", "LIKE", "LIMIT", "NOT", "OFFSET",
    "OR", "RETURN", "SELECT", "THEN", "TOP", "VALUES", "WHEN", "WHERE",
];

pub fn placeholders(statement: &str, engine: Engine) -> Vec<Placeholder> {
    let tokens = significant_tokens(statement, engine);
    let mut found = Vec::new();
    let mut brackets = 0_usize;
    let mut questions = 0_usize;
    let mut index = 0;
    while let Some(token) = tokens.get(index) {
        let previous = index.checked_sub(1).and_then(|index| tokens.get(index));
        let next = tokens.get(index + 1);
        index += 1;
        if token.is_punctuation(statement, "[") {
            brackets += 1;
        } else if token.is_punctuation(statement, "]") {
            brackets = brackets.saturating_sub(1);
        } else if token.is_punctuation(statement, "?") {
            let is_operator = statement
                .get(token.range.end..)
                .is_some_and(|rest| rest.starts_with(['|', '&']));
            if is_operator || !is_before_a_value(statement, previous) {
                continue;
            }
            questions += 1;
            found.push(Placeholder {
                range: token.range.clone(),
                name: format!("?{questions}"),
            });
        } else if token.is_punctuation(statement, ":") {
            let Some(name) = next.filter(|next| {
                next.kind == TokenKind::Word
                    && next.range.start == token.range.end
                    && next
                        .text(statement)
                        .starts_with(|first: char| first == '_' || first.is_alphabetic())
            }) else {
                continue;
            };
            // `a::text`, `label:loop`, and the slice `list[1:n]`.
            let is_joined = previous.is_some_and(|previous| {
                previous.range.end == token.range.start
                    && (previous.is_punctuation(statement, ":")
                        || matches!(previous.kind, TokenKind::Word | TokenKind::Number))
            });
            if is_joined || brackets > 0 {
                continue;
            }
            found.push(Placeholder {
                range: token.range.start..name.range.end,
                name: name.text(statement).to_string(),
            });
            index += 1;
        }
    }
    found
}

fn is_before_a_value(statement: &str, previous: Option<&Token>) -> bool {
    let Some(previous) = previous else {
        return true;
    };
    match previous.kind {
        TokenKind::Punctuation => matches!(
            previous.text(statement),
            "=" | "<" | ">" | "(" | "," | "+" | "-" | "*" | "/" | "%" | "|"
        ),
        TokenKind::Word => previous.is_any_word(statement, BEFORE_A_VALUE),
        _ => false,
    }
}

/// The literal that stands for a typed value: NULL, TRUE, FALSE and numbers as they are, and
/// everything else as a string, with or without the quotes that the user typed around it.
pub fn value_literal(engine: Engine, text: &str) -> String {
    let trimmed = text.trim();
    for word in ["NULL", "TRUE", "FALSE"] {
        if trimmed.eq_ignore_ascii_case(word) {
            return word.to_string();
        }
    }
    if is_plain_number(trimmed) {
        return signed(trimmed);
    }
    let quoted = trimmed
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''));
    match quoted {
        Some(inner) => engine.string_literal(&inner.replace("''", "'")),
        None => engine.string_literal(text),
    }
}

/// A statement with the values of its parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bound {
    pub statement: String,
    /// Where each value stands in the text before, and how long it is now.
    replaced: Vec<(Range<usize>, usize)>,
}

impl Bound {
    /// The place in the text before the values went in, for an error that the server reports.
    pub fn original_offset(&self, offset: usize) -> usize {
        let mut growth: isize = 0;
        for (original, length) in &self.replaced {
            let start = original.start.saturating_add_signed(growth);
            if offset < start {
                break;
            }
            if offset < start + length {
                return original.start;
            }
            growth += *length as isize - original.len() as isize;
        }
        offset.saturating_add_signed(-growth)
    }
}

pub fn bind(
    statement: &str,
    placeholders: &[Placeholder],
    mut literal: impl FnMut(&str) -> String,
) -> Bound {
    let mut bound = Bound::default();
    let mut copied = 0;
    for placeholder in placeholders {
        let Some(before) = statement.get(copied..placeholder.range.start) else {
            continue;
        };
        let value = literal(&placeholder.name);
        bound.statement.push_str(before);
        bound.statement.push_str(&value);
        bound
            .replaced
            .push((placeholder.range.clone(), value.len()));
        copied = placeholder.range.end;
    }
    bound
        .statement
        .push_str(statement.get(copied..).unwrap_or(""));
    bound
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::split_statements;

    fn names(statement: &str, engine: Engine) -> Vec<String> {
        placeholders(statement, engine)
            .into_iter()
            .map(|placeholder| placeholder.name)
            .collect()
    }

    #[test]
    fn parameters_are_found_outside_strings_comments_and_operators() {
        assert_eq!(
            names(
                "SELECT * FROM t WHERE a = :id AND b IN (?, ?) AND c = ':no' -- :no ?",
                Engine::Sqlite
            ),
            ["id", "?1", "?2"]
        );
        assert_eq!(
            names(
                "SELECT a::text, list[1:n], data ? 'key', data ?| x FROM t WHERE b = :b",
                Engine::PostgreSql
            ),
            ["b"]
        );
        assert_eq!(names("SET @a := 1", Engine::MySql), [""; 0]);
    }

    #[test]
    fn a_value_cannot_end_the_statement() {
        for engine in Engine::ALL {
            for value in ["'; DROP TABLE t; --", "\\'; x", "a' OR '1'='1", "-1"] {
                let statement = "SELECT * FROM t WHERE a = 1-:a";
                let bound = bind(statement, &placeholders(statement, engine), |_| {
                    value_literal(engine, value)
                });
                assert_eq!(
                    split_statements(&bound.statement, engine).len(),
                    1,
                    "{}",
                    bound.statement
                );
                assert!(!bound.statement.contains("--1"), "{}", bound.statement);
            }
        }
        assert_eq!(value_literal(Engine::Sqlite, " null "), "NULL");
        assert_eq!(value_literal(Engine::Sqlite, "42"), "42");
        assert_eq!(value_literal(Engine::Sqlite, "'42'"), "'42'");
        assert_eq!(value_literal(Engine::Sqlite, "it's"), "'it''s'");
    }

    #[test]
    fn an_offset_leads_back_to_the_text_with_the_parameters() {
        let statement = "SELECT :long_name, x";
        let bound = bind(statement, &placeholders(statement, Engine::Sqlite), |_| {
            "1".to_string()
        });
        assert_eq!(bound.statement, "SELECT 1, x");
        assert_eq!(bound.original_offset(3), 3);
        assert_eq!(bound.original_offset(7), 7);
        assert_eq!(bound.original_offset(10), statement.find('x').unwrap());
    }
}
