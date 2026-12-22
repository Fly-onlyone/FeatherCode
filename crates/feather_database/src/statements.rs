//! Finds the statements in a text, and says what a statement does before it runs.

use crate::{
    Engine,
    lexer::{Lexer, Token, TokenKind, significant_tokens},
};
use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatementRange {
    /// What is sent to the server: no delimiter, and no comments before the first word.
    pub range: Range<usize>,
    /// With the comments before the statement and the delimiter after it.
    pub outer_range: Range<usize>,
}

impl StatementRange {
    pub fn text<'a>(&self, source: &'a str) -> &'a str {
        source.get(self.range.clone()).unwrap_or("")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatementKind {
    /// Changes nothing, apart from what a function it calls does.
    Read,
    Write,
    /// Changes tables, users or other objects, so the cached schema is out of date afterwards.
    Schema,
    Transaction(TransactionAction),
    /// Changes only this connection.
    Session,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransactionAction {
    Begin,
    /// Ends the transaction and starts the next one, as in `COMMIT AND CHAIN`.
    Chain,
    End,
    Savepoint,
}

/// Why a statement needs a confirmation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Danger {
    UpdateWithoutWhere,
    DeleteWithoutWhere,
    Drop,
    Truncate,
    /// The statement hides what it runs, or it is not finished.
    Unclear,
}

impl Danger {
    pub fn message(self) -> &'static str {
        match self {
            Self::UpdateWithoutWhere => {
                "This UPDATE has no WHERE condition, so it changes every row of the table."
            }
            Self::DeleteWithoutWhere => {
                "This DELETE has no WHERE condition, so it deletes every row of the table."
            }
            Self::Drop => "This statement removes an object of the database with all it holds.",
            Self::Truncate => "TRUNCATE deletes every row of the table.",
            Self::Unclear => {
                "This statement can delete or change data in a way that Feather cannot check."
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Classification {
    pub kind: StatementKind,
    pub danger: Option<Danger>,
}

pub fn split_statements(source: &str, engine: Engine) -> Vec<StatementRange> {
    let mut lexer = Lexer::new(source, engine);
    let mut statements = Vec::new();
    let mut current: Option<Building> = None;
    let mut outer_start = None;

    while let Some(token) = lexer.next() {
        let start = *outer_start.get_or_insert(token.range.start);
        match token.kind {
            TokenKind::Comment => continue,
            TokenKind::Delimiter => {
                if let Some(building) = &mut current
                    && lexer.delimiter() == ";"
                    && building.is_inside_body()
                {
                    building.after_inner_delimiter();
                    continue;
                }
                if let Some(building) = current.take() {
                    statements.push(StatementRange {
                        range: building.range,
                        outer_range: start..token.range.end,
                    });
                }
                outer_start = None;
            }
            _ => {
                if current.is_none()
                    && engine.is_mysql_family()
                    && token.is_word(source, "DELIMITER")
                {
                    lexer.read_delimiter_command();
                    outer_start = None;
                    continue;
                }
                current
                    .get_or_insert_with(|| Building::new(token.range.start, engine))
                    .push(&token, source);
            }
        }
    }
    if let Some(building) = current {
        let start = outer_start.unwrap_or(building.range.start);
        statements.push(StatementRange {
            outer_range: start..building.range.end,
            range: building.range,
        });
    }
    statements
}

/// The statement that holds the cursor, else the last one before it on the same line.
pub fn statement_at(source: &str, engine: Engine, offset: usize) -> Option<StatementRange> {
    let statements = split_statements(source, engine);
    // Between `a;` and `b` without a space, the cursor belongs to `b`.
    if let Some(statement) = statements.iter().rev().find(|statement| {
        (statement.outer_range.start..=statement.outer_range.end).contains(&offset)
    }) {
        return Some(statement.clone());
    }
    statements
        .into_iter()
        .rfind(|statement| statement.outer_range.end <= offset)
        .filter(|statement| {
            source
                .get(statement.outer_range.end..offset)
                .is_some_and(|between| !between.contains('\n'))
        })
}

/// One statement while its tokens arrive. Follows the `BEGIN … END` of a routine, where a `;` does
/// not end the statement.
struct Building {
    range: Range<usize>,
    engine: Engine,
    body: Body,
    blocks: Vec<Block>,
    parentheses: usize,
    previous: Previous,
    is_create: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Body {
    /// The words so far do not say yet whether the statement can have a body.
    Undecided,
    None,
    Routine,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Block {
    Statements,
    Expression,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Previous {
    Start,
    Begin,
    End,
    /// After this word or sign a statement of a routine can begin.
    StatementPosition,
    Other,
}

impl Building {
    fn new(start: usize, engine: Engine) -> Self {
        Self {
            range: start..start,
            engine,
            body: Body::Undecided,
            blocks: Vec::new(),
            parentheses: 0,
            previous: Previous::Start,
            is_create: false,
        }
    }

    fn is_inside_body(&self) -> bool {
        !self.blocks.is_empty()
            // `CREATE RULE … DO (first; second)`
            || self.engine == Engine::PostgreSql && self.is_create && self.parentheses > 0
    }

    fn after_inner_delimiter(&mut self) {
        self.previous = Previous::StatementPosition;
    }

    fn push(&mut self, token: &Token, source: &str) {
        self.range.end = token.range.end;
        if token.kind == TokenKind::Punctuation {
            match token.text(source) {
                "(" => self.parentheses += 1,
                ")" => {
                    self.parentheses = self.parentheses.saturating_sub(1);
                    self.previous = Previous::StatementPosition;
                    return;
                }
                ":" => {
                    self.previous = Previous::StatementPosition;
                    return;
                }
                _ => {}
            }
        }
        if token.kind != TokenKind::Word {
            if token.kind != TokenKind::ExecutableComment {
                self.previous = Previous::Other;
            }
            return;
        }

        let word = token.text(source).to_ascii_uppercase();
        if self.body == Body::Undecided {
            self.decide_body(&word);
        }
        self.previous = if self.body == Body::Routine {
            self.follow_body(&word)
        } else {
            Previous::Other
        };
    }

    fn decide_body(&mut self, word: &str) {
        if self.previous == Previous::Start {
            self.is_create = word == "CREATE";
            // MariaDB: `BEGIN NOT ATOMIC … END` outside a routine.
            if !self.is_create {
                self.body = if self.engine == Engine::MariaDb && word == "BEGIN" {
                    Body::Undecided
                } else {
                    Body::None
                };
            }
            return;
        }
        if !self.is_create {
            if word == "NOT" {
                self.body = Body::Routine;
                self.blocks.push(Block::Statements);
            } else {
                self.body = Body::None;
            }
            return;
        }
        let has_body = match self.engine {
            Engine::Sqlite => word == "TRIGGER",
            Engine::PostgreSql => matches!(word, "FUNCTION" | "PROCEDURE"),
            Engine::MySql | Engine::MariaDb => matches!(
                word,
                "FUNCTION" | "PROCEDURE" | "TRIGGER" | "EVENT" | "PACKAGE"
            ),
        };
        if has_body {
            self.body = Body::Routine;
        } else if matches!(
            word,
            "TABLE" | "VIEW" | "INDEX" | "DATABASE" | "SCHEMA" | "USER" | "ROLE" | "SEQUENCE"
        ) {
            self.body = Body::None;
        }
    }

    fn follow_body(&mut self, word: &str) -> Previous {
        if self.engine == Engine::PostgreSql {
            // Only `BEGIN ATOMIC` holds statements outside a string.
            match word {
                "ATOMIC" if self.previous == Previous::Begin => {
                    self.blocks.push(Block::Statements);
                }
                "CASE" if !self.blocks.is_empty() => self.blocks.push(Block::Expression),
                "END" => {
                    self.blocks.pop();
                }
                "BEGIN" => return Previous::Begin,
                _ => {}
            }
            return Previous::Other;
        }
        let is_after_end = self.previous == Previous::End;
        match word {
            "END" => {
                self.blocks.pop();
                Previous::End
            }
            "BEGIN" => {
                self.blocks.push(Block::Statements);
                Previous::StatementPosition
            }
            // A CASE expression ends with END too.
            "CASE" if !is_after_end => {
                let is_statement =
                    self.engine != Engine::Sqlite && self.previous == Previous::StatementPosition;
                self.blocks.push(if is_statement {
                    Block::Statements
                } else {
                    Block::Expression
                });
                Previous::Other
            }
            // `IF(…)` and `REPEAT(…)` are functions as well, and those never start a statement.
            "IF" | "LOOP" | "WHILE" | "REPEAT"
                if self.engine != Engine::Sqlite
                    && self.previous == Previous::StatementPosition =>
            {
                self.blocks.push(Block::Statements);
                if word == "LOOP" || word == "REPEAT" {
                    Previous::StatementPosition
                } else {
                    Previous::Other
                }
            }
            // In `CASE … THEN IF(a, b, c) END` the IF is the function.
            "THEN" | "ELSE" | "DO" | "ROW" if self.blocks.last() != Some(&Block::Expression) => {
                Previous::StatementPosition
            }
            _ => Previous::Other,
        }
    }
}

pub fn classify(statement: &str, engine: Engine) -> Classification {
    let tokens = significant_tokens(statement, engine);
    Classification {
        kind: kind(statement, &tokens),
        danger: danger(statement, &tokens, engine),
    }
}

fn words<'a>(
    source: &'a str,
    tokens: &'a [Token],
) -> impl Iterator<Item = (usize, &'a Token)> + 'a {
    tokens
        .iter()
        .enumerate()
        .filter(move |(_, token)| token.kind == TokenKind::Word && !token.text(source).is_empty())
}

fn first_word(source: &str, tokens: &[Token]) -> String {
    tokens
        .iter()
        .find(|token| {
            !token.is_punctuation(source, "(") && token.kind != TokenKind::ExecutableComment
        })
        .filter(|token| token.kind == TokenKind::Word)
        .map(|token| token.text(source).to_ascii_uppercase())
        .unwrap_or_default()
}

fn kind(source: &str, tokens: &[Token]) -> StatementKind {
    let has = |word: &str| tokens.iter().any(|token| token.is_word(source, word));
    let writes = || {
        ["INSERT", "UPDATE", "DELETE", "MERGE", "REPLACE"]
            .into_iter()
            .any(|word| changes_rows(source, tokens, word))
    };
    match first_word(source, tokens).as_str() {
        // PostgreSQL's SELECT INTO makes a table, MySQL's writes a file or a variable.
        "SELECT" if has("INTO") => StatementKind::Write,
        "SELECT" | "VALUES" | "TABLE" | "SHOW" | "DESCRIBE" | "DESC" | "HELP" => {
            StatementKind::Read
        }
        "WITH" | "EXPLAIN" | "ANALYZE" if writes() => {
            if has("EXPLAIN") && !has("ANALYZE") {
                StatementKind::Read
            } else {
                StatementKind::Write
            }
        }
        "WITH" | "EXPLAIN" => StatementKind::Read,
        "PRAGMA" if !tokens.iter().any(|token| token.is_punctuation(source, "=")) => {
            StatementKind::Read
        }
        "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "REPLACE" | "COPY" | "LOAD" | "CALL" | "DO"
        | "TRUNCATE" => StatementKind::Write,
        "CREATE" | "ALTER" | "DROP" | "RENAME" | "COMMENT" | "GRANT" | "REVOKE" | "REFRESH"
        | "ATTACH" | "DETACH" | "IMPORT" => StatementKind::Schema,
        "BEGIN" if has("NOT") => StatementKind::Write,
        "BEGIN" => StatementKind::Transaction(TransactionAction::Begin),
        "START" if has("TRANSACTION") => StatementKind::Transaction(TransactionAction::Begin),
        "COMMIT" | "END" | "ABORT" | "ROLLBACK" => {
            let action = if has("TO") {
                TransactionAction::Savepoint
            } else if has("CHAIN") && !has("NO") {
                TransactionAction::Chain
            } else {
                TransactionAction::End
            };
            StatementKind::Transaction(action)
        }
        "PREPARE" if has("TRANSACTION") => StatementKind::Transaction(TransactionAction::End),
        "SAVEPOINT" | "RELEASE" => StatementKind::Transaction(TransactionAction::Savepoint),
        "SET" | "RESET" | "USE" | "DISCARD" | "LISTEN" | "UNLISTEN" | "PREPARE" | "DEALLOCATE"
        | "PRAGMA" => StatementKind::Session,
        _ => StatementKind::Other,
    }
}

/// Whether a word such as DELETE is the start of a statement here, and not a part of another
/// clause. A doubtful one counts as a statement.
fn changes_rows(source: &str, tokens: &[Token], word: &str) -> bool {
    row_changes(source, tokens, word).next().is_some()
}

fn row_changes<'a>(
    source: &'a str,
    tokens: &'a [Token],
    word: &'a str,
) -> impl Iterator<Item = usize> + 'a {
    words(source, tokens)
        .filter(move |(_, token)| token.is_word(source, word))
        .filter(move |(index, _)| {
            let next = tokens.get(index + 1);
            // A function such as `replace(…)`.
            if next.is_some_and(|next| next.is_punctuation(source, "(")) {
                return false;
            }
            let Some(previous) = index.checked_sub(1).and_then(|index| tokens.get(index)) else {
                return true;
            };
            // `FOR UPDATE`, `ON DELETE CASCADE`, `DO UPDATE`, `WHEN MATCHED THEN DELETE`,
            // `ON DUPLICATE KEY UPDATE`, `CREATE TRIGGER … BEFORE UPDATE OR DELETE`, `t.update`.
            !previous.is_any_word(
                source,
                &[
                    "FOR", "ON", "DO", "THEN", "KEY", "BEFORE", "AFTER", "OF", "OR", "GRANT",
                    "REVOKE",
                ],
            ) && !previous.is_punctuation(source, ".")
        })
        .map(|(index, _)| index)
}

fn danger(source: &str, tokens: &[Token], engine: Engine) -> Option<Danger> {
    let is_unfinished = tokens.iter().any(|token| !token.is_terminated)
        || Lexer::new(source, engine).any(|token| !token.is_terminated);
    if is_unfinished && mentions_dangerous_word(source) {
        return Some(Danger::Unclear);
    }
    let first = first_word(source, tokens);
    let has = |word: &str| tokens.iter().any(|token| token.is_word(source, word));
    match first.as_str() {
        // The body of a routine does not run now, and rights are no rows.
        "CREATE" | "GRANT" | "REVOKE" | "COMMENT" => return None,
        "EXPLAIN" | "DESCRIBE" | "DESC" if !has("ANALYZE") => return None,
        "ALTER" => return alter_danger(source, tokens),
        "DO" | "PREPARE" | "EXECUTE" | "CALL"
            if tokens
                .iter()
                .filter(|token| token.kind == TokenKind::String)
                .any(|token| mentions_dangerous_word(token.text(source))) =>
        {
            return Some(Danger::Unclear);
        }
        _ => {}
    }
    let starts_statement = |index: usize| {
        index
            .checked_sub(1)
            .and_then(|index| tokens.get(index))
            .is_none_or(|previous| {
                matches!(
                    previous.kind,
                    TokenKind::Delimiter | TokenKind::ExecutableComment
                )
            })
    };
    for (index, token) in words(source, tokens) {
        if token.is_word(source, "DROP") && starts_statement(index) {
            return Some(Danger::Drop);
        }
        if token.is_word(source, "TRUNCATE") && starts_statement(index) {
            return Some(Danger::Truncate);
        }
    }
    for (word, danger) in [
        ("DELETE", Danger::DeleteWithoutWhere),
        ("UPDATE", Danger::UpdateWithoutWhere),
    ] {
        if row_changes(source, tokens, word).any(|index| !has_condition(source, tokens, index)) {
            return Some(danger);
        }
    }
    None
}

fn mentions_dangerous_word(text: &str) -> bool {
    let text = text.to_ascii_uppercase();
    ["DELETE", "UPDATE", "DROP", "TRUNCATE"]
        .iter()
        .any(|word| text.contains(word))
}

/// `ALTER TABLE … DROP COLUMN` loses data; dropping a rule or a default does not.
fn alter_danger(source: &str, tokens: &[Token]) -> Option<Danger> {
    words(source, tokens)
        .filter(|(_, token)| token.is_word(source, "DROP"))
        .any(|(index, _)| {
            !tokens.get(index + 1).is_some_and(|next| {
                next.is_any_word(
                    source,
                    &[
                        "CONSTRAINT",
                        "DEFAULT",
                        "NOT",
                        "INDEX",
                        "KEY",
                        "PRIMARY",
                        "FOREIGN",
                        "CHECK",
                        "IDENTITY",
                        "EXPRESSION",
                    ],
                )
            })
        })
        .then_some(Danger::Drop)
}

/// Whether the UPDATE or DELETE at `start` has a WHERE of its own that names something, unlike
/// `WHERE 1 = 1`.
fn has_condition(source: &str, tokens: &[Token], start: usize) -> bool {
    let mut depth = 0_usize;
    let mut is_after_where = false;
    for token in tokens.iter().skip(start + 1) {
        if token.is_punctuation(source, "(") {
            depth += 1;
        } else if token.is_punctuation(source, ")") {
            if depth == 0 {
                return false;
            }
            depth -= 1;
        } else if token.kind == TokenKind::Delimiter {
            return false;
        } else if is_after_where {
            if depth == 0 && token.is_any_word(source, &["RETURNING", "ORDER", "LIMIT"]) {
                return false;
            }
            let is_constant = token.is_any_word(
                source,
                &[
                    "TRUE", "FALSE", "AND", "OR", "NOT", "NULL", "IS", "LIKE", "IN", "BETWEEN",
                ],
            );
            if matches!(token.kind, TokenKind::Word | TokenKind::QuotedIdentifier) && !is_constant {
                return true;
            }
        } else if depth == 0 && token.is_word(source, "WHERE") {
            is_after_where = true;
        }
    }
    false
}

/// Whether the statement tries to end the read-only state of its connection. The server stops a
/// write by itself; this stops the statement that would allow one.
pub(crate) fn lifts_read_only(statement: &str, engine: Engine) -> bool {
    let tokens = significant_tokens(statement, engine);
    if first_word(statement, &tokens) == "SHOW" {
        return false;
    }
    let names_setting = tokens.iter().any(|token| {
        token
            .text(statement)
            .to_ascii_lowercase()
            .contains("read_only")
    });
    let read_write = tokens
        .iter()
        .zip(tokens.iter().skip(1))
        .any(|(first, second)| {
            first.is_word(statement, "READ") && second.is_word(statement, "WRITE")
        });
    names_setting || read_write
}

/// A statement for which the server waits for a file from the client, which Feather does not send.
pub(crate) fn needs_client_file(statement: &str, engine: Engine) -> bool {
    let tokens = significant_tokens(statement, engine);
    let has = |words: &[&str]| {
        tokens
            .iter()
            .any(|token| token.is_any_word(statement, words))
    };
    match first_word(statement, &tokens).as_str() {
        "COPY" => engine == Engine::PostgreSql && has(&["STDIN", "STDOUT"]),
        "LOAD" => engine.is_mysql_family() && has(&["LOCAL"]),
        _ => false,
    }
}

/// The one table that a plain `SELECT … FROM table` reads, and for each entry of its list the
/// column it shows. SQLite's driver cannot tell where a result column comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SingleTableSelect {
    pub schema: Option<String>,
    pub table: String,
    pub columns: Vec<SelectedColumn>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SelectedColumn {
    All,
    Named(String),
    Computed,
}

pub(crate) fn single_table_select(statement: &str, engine: Engine) -> Option<SingleTableSelect> {
    let mut tokens = significant_tokens(statement, engine);
    if tokens
        .last()
        .is_some_and(|token| token.kind == TokenKind::Delimiter)
    {
        tokens.pop();
    }
    let is_word = |index: usize, word: &str| {
        tokens
            .get(index)
            .is_some_and(|token| token.is_word(statement, word))
    };
    let is_sign = |index: usize, sign: &str| {
        tokens
            .get(index)
            .is_some_and(|token| token.is_punctuation(statement, sign))
    };
    let name = |index: usize| tokens.get(index).and_then(|token| token.name(statement));

    if !is_word(0, "SELECT") || is_word(1, "DISTINCT") || is_word(1, "ALL") {
        return None;
    }
    let mut depth = 0_usize;
    let mut from = None;
    let mut entries = vec![1..1];
    for index in 1..tokens.len() {
        if is_sign(index, "(") {
            depth += 1;
        } else if is_sign(index, ")") {
            depth = depth.checked_sub(1)?;
        } else if depth == 0 && is_word(index, "FROM") {
            from = Some(index);
            break;
        } else if depth == 0 && is_sign(index, ",") {
            entries.push(index + 1..index + 1);
            continue;
        }
        if let Some(entry) = entries.last_mut() {
            entry.end = index + 1;
        }
    }

    let mut index = from? + 1;
    let mut table = name(index)?;
    let mut schema = None;
    index += 1;
    if is_sign(index, ".") {
        schema = Some(std::mem::replace(&mut table, name(index + 1)?));
        index += 2;
    }
    let mut alias = table.clone();
    if is_word(index, "AS") {
        alias = name(index + 1)?;
        index += 2;
    } else if let Some(token) = tokens.get(index)
        && !token.is_any_word(statement, &["WHERE", "ORDER", "LIMIT"])
    {
        alias = name(index)?;
        index += 1;
    }
    // Anything else, such as a join, a second table or a grouping, is not one table's rows.
    if let Some(token) = tokens.get(index)
        && !token.is_any_word(statement, &["WHERE", "ORDER", "LIMIT"])
    {
        return None;
    }
    if tokens.iter().any(|token| {
        token.is_any_word(
            statement,
            &["UNION", "INTERSECT", "EXCEPT", "GROUP", "WINDOW"],
        )
    }) {
        return None;
    }

    let columns = entries
        .into_iter()
        .map(|entry| {
            let mut start = entry.start;
            if is_sign(start + 1, ".") {
                if !name(start).is_some_and(|name| name.eq_ignore_ascii_case(&alias)) {
                    return SelectedColumn::Computed;
                }
                start += 2;
            }
            let length = entry.end.saturating_sub(start);
            if is_sign(start, "*") && length == 1 {
                return SelectedColumn::All;
            }
            let is_renamed = length == 3 && is_word(start + 1, "AS")
                || length == 2
                    && tokens.get(start + 1).is_some_and(|token| {
                        matches!(token.kind, TokenKind::Word | TokenKind::QuotedIdentifier)
                    });
            match name(start) {
                Some(name) if length == 1 || is_renamed => SelectedColumn::Named(name),
                _ => SelectedColumn::Computed,
            }
        })
        .collect();
    Some(SingleTableSelect {
        schema,
        table,
        columns,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(source: &str, engine: Engine) -> Vec<&str> {
        split_statements(source, engine)
            .iter()
            .map(|statement| statement.text(source))
            .collect::<Vec<_>>()
    }

    fn danger_of(statement: &str, engine: Engine) -> Option<Danger> {
        classify(statement, engine).danger
    }

    #[test]
    fn delimiters_inside_strings_and_comments_do_not_split() {
        assert_eq!(
            split(
                "select ';' ; -- a;b\nselect 2 /* ; */ ;; select \"a;b\"",
                Engine::PostgreSql
            ),
            ["select ';'", "select 2", "select \"a;b\""]
        );
        assert_eq!(split(" -- only a comment;\n;", Engine::Sqlite), [""; 0]);
        assert_eq!(split("", Engine::MySql), [""; 0]);
    }

    #[test]
    fn postgresql_functions_stay_whole() {
        let function = "CREATE FUNCTION f() RETURNS int LANGUAGE plpgsql AS $body$
            BEGIN PERFORM 1; RETURN 2; END; $body$";
        assert_eq!(
            split(&format!("{function}; SELECT f();"), Engine::PostgreSql),
            [function, "SELECT f()"]
        );
        let atomic = "CREATE FUNCTION f() RETURNS int BEGIN ATOMIC
            SELECT CASE WHEN true THEN 1 END; SELECT 2; END";
        assert_eq!(
            split(&format!("{atomic}; SELECT 3"), Engine::PostgreSql),
            [atomic, "SELECT 3"]
        );
        let rule = "CREATE RULE r AS ON UPDATE TO t DO (SELECT 1; SELECT 2)";
        assert_eq!(
            split(&format!("{rule}; SELECT 3"), Engine::PostgreSql),
            [rule, "SELECT 3"]
        );
        assert_eq!(
            split("BEGIN; SELECT 1; END;", Engine::PostgreSql),
            ["BEGIN", "SELECT 1", "END"]
        );
    }

    #[test]
    fn mysql_routines_stay_whole_without_a_delimiter_command() {
        let procedure = "CREATE DEFINER=`a`@`b` PROCEDURE p(x INT)
            BEGIN
              DECLARE i INT DEFAULT 0;
              IF x > 1 THEN SELECT IF(x, 1, 2); ELSEIF x THEN SELECT 1; END IF;
              CASE x WHEN 1 THEN SELECT 1; ELSE BEGIN END; END CASE;
              SELECT CASE x WHEN 1 THEN IF(x, 1, 2) ELSE IF(x, 3, 4) END;
              l: LOOP LEAVE l; END LOOP l;
              WHILE i < 3 DO SET i = i + 1; END WHILE;
              REPEAT SET i = i + 1; UNTIL i > 9 END REPEAT;
            END";
        for engine in [Engine::MySql, Engine::MariaDb] {
            assert_eq!(
                split(&format!("{procedure}; SELECT 1"), engine),
                [procedure, "SELECT 1"]
            );
        }
        let trigger =
            "CREATE TRIGGER t BEFORE INSERT ON a FOR EACH ROW IF NEW.x THEN DELETE FROM b; END IF";
        assert_eq!(
            split(&format!("{trigger}; SELECT 1"), Engine::MySql),
            [trigger, "SELECT 1"]
        );
        assert_eq!(
            split("CREATE TABLE event (a INT); SELECT 1", Engine::MySql),
            ["CREATE TABLE event (a INT)", "SELECT 1"]
        );
        assert_eq!(
            split("BEGIN NOT ATOMIC SELECT 1; END; SELECT 2", Engine::MariaDb),
            ["BEGIN NOT ATOMIC SELECT 1; END", "SELECT 2"]
        );
        assert_eq!(
            split("BEGIN; SELECT 1; COMMIT", Engine::MariaDb),
            ["BEGIN", "SELECT 1", "COMMIT"]
        );
    }

    #[test]
    fn the_delimiter_command_is_not_sent() {
        let source =
            "DELIMITER $$\nCREATE PROCEDURE p() BEGIN SELECT 1; END$$\ndelimiter ;\nCALL p();";
        assert_eq!(
            split(source, Engine::MySql),
            ["CREATE PROCEDURE p() BEGIN SELECT 1; END", "CALL p()"]
        );
        let source = "DELIMITER //\r\nSELECT 1; //\r\nSELECT 2//";
        assert_eq!(split(source, Engine::MySql), ["SELECT 1;", "SELECT 2"]);
    }

    #[test]
    fn sqlite_triggers_stay_whole() {
        let trigger = "CREATE TEMP TRIGGER t AFTER INSERT ON a BEGIN
            UPDATE b SET x = CASE WHEN 1 THEN 2 END; DELETE FROM c; END";
        assert_eq!(
            split(&format!("{trigger}; SELECT 1;"), Engine::Sqlite),
            [trigger, "SELECT 1"]
        );
    }

    #[test]
    fn mysql_comments_with_code_are_sent() {
        assert_eq!(
            split("/*!40101 SET NAMES utf8 */; SELECT 1", Engine::MySql),
            ["/*!40101 SET NAMES utf8 */", "SELECT 1"]
        );
    }

    #[test]
    fn the_statement_at_the_cursor() {
        let source = "SELECT 1;SELECT 2;  \n\n-- three\nSELECT 3";
        let at = |offset| {
            statement_at(source, Engine::PostgreSql, offset)
                .map(|statement| statement.text(source).to_string())
        };
        assert_eq!(at(0).as_deref(), Some("SELECT 1"));
        assert_eq!(at(8).as_deref(), Some("SELECT 1"));
        assert_eq!(at(9).as_deref(), Some("SELECT 2"));
        assert_eq!(at(19).as_deref(), Some("SELECT 2"));
        assert_eq!(at(21), None);
        assert_eq!(at(24).as_deref(), Some("SELECT 3"));
        assert_eq!(at(source.len()).as_deref(), Some("SELECT 3"));
        assert_eq!(statement_at("", Engine::Sqlite, 0), None);
    }

    #[test]
    fn rows_are_not_changed_without_a_condition_by_accident() {
        for engine in Engine::ALL {
            for (statement, expected) in [
                ("DELETE FROM t", Some(Danger::DeleteWithoutWhere)),
                ("delete from t where id = 1", None),
                (
                    "DELETE FROM t WHERE 1 = 1",
                    Some(Danger::DeleteWithoutWhere),
                ),
                ("DELETE FROM t WHERE true", Some(Danger::DeleteWithoutWhere)),
                (
                    "DELETE FROM t -- WHERE id = 1",
                    Some(Danger::DeleteWithoutWhere),
                ),
                (
                    "/* x */ UPDATE t SET a = 1",
                    Some(Danger::UpdateWithoutWhere),
                ),
                ("UPDATE t SET a = 1 WHERE b", None),
                (
                    "UPDATE t SET a = (SELECT b FROM u WHERE u.id = 1)",
                    Some(Danger::UpdateWithoutWhere),
                ),
                (
                    "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d WHERE d.id = 1",
                    Some(Danger::DeleteWithoutWhere),
                ),
                (
                    "WITH x AS (SELECT 1) UPDATE t SET a = 1",
                    Some(Danger::UpdateWithoutWhere),
                ),
                ("DROP TABLE t", Some(Danger::Drop)),
                ("/* x */ drop table t", Some(Danger::Drop)),
                ("TRUNCATE t", Some(Danger::Truncate)),
                ("ALTER TABLE t DROP COLUMN a", Some(Danger::Drop)),
                ("ALTER TABLE t ALTER a DROP DEFAULT", None),
                ("SELECT * FROM t FOR UPDATE", None),
                ("SELECT 'DELETE FROM t'", None),
                ("SELECT t.delete, replace(a, 'x', 'y') FROM t", None),
                (
                    "CREATE TABLE t (a INT REFERENCES u ON DELETE CASCADE)",
                    None,
                ),
                ("EXPLAIN DELETE FROM t", None),
                (
                    "EXPLAIN ANALYZE DELETE FROM t",
                    Some(Danger::DeleteWithoutWhere),
                ),
                ("DELETE FROM t WHERE name = 'x", Some(Danger::Unclear)),
                ("SELECT 'x", None),
            ] {
                assert_eq!(
                    danger_of(statement, engine),
                    expected,
                    "{engine:?} {statement}"
                );
            }
        }
    }

    #[test]
    fn dangers_of_one_engine() {
        assert_eq!(
            danger_of("/*!50000 DROP TABLE t */", Engine::MySql),
            Some(Danger::Drop)
        );
        assert_eq!(
            danger_of("DO $$ BEGIN DELETE FROM t; END $$", Engine::PostgreSql),
            Some(Danger::Unclear)
        );
        assert_eq!(
            danger_of("PREPARE s FROM 'DROP TABLE t'", Engine::MySql),
            Some(Danger::Unclear)
        );
        assert_eq!(
            danger_of(
                "INSERT INTO t VALUES (1) ON CONFLICT (id) DO UPDATE SET a = 1",
                Engine::PostgreSql
            ),
            None
        );
        assert_eq!(
            danger_of(
                "INSERT INTO t VALUES (1) ON DUPLICATE KEY UPDATE a = 1",
                Engine::MySql
            ),
            None
        );
        assert_eq!(
            danger_of("DELETE t FROM t JOIN u ON t.id = u.id", Engine::MySql),
            Some(Danger::DeleteWithoutWhere)
        );
    }

    #[test]
    fn kinds_of_statements() {
        use StatementKind::*;
        for (statement, expected) in [
            ("SELECT 1", Read),
            ("(SELECT 1) UNION (SELECT 2)", Read),
            ("SELECT * INTO u FROM t", Write),
            ("WITH a AS (SELECT 1) SELECT * FROM a", Read),
            ("WITH a AS (SELECT 1) INSERT INTO t SELECT * FROM a", Write),
            ("INSERT INTO t VALUES (1)", Write),
            ("CREATE TABLE t (a INT)", Schema),
            ("BEGIN", Transaction(TransactionAction::Begin)),
            ("START TRANSACTION", Transaction(TransactionAction::Begin)),
            ("COMMIT", Transaction(TransactionAction::End)),
            ("COMMIT AND CHAIN", Transaction(TransactionAction::Chain)),
            ("ROLLBACK TO a", Transaction(TransactionAction::Savepoint)),
            ("SET a = 1", Session),
            ("PRAGMA table_info(t)", Read),
            ("PRAGMA user_version = 2", Session),
            ("", Other),
        ] {
            assert_eq!(
                classify(statement, Engine::Sqlite).kind,
                expected,
                "{statement}"
            );
        }
    }

    #[test]
    fn read_only_cannot_be_switched_off() {
        for statement in [
            "SET default_transaction_read_only = off",
            "SET SESSION TRANSACTION READ WRITE",
            "START TRANSACTION READ WRITE",
            "SELECT set_config('transaction_read_only', 'off', true)",
            "/*! SET @@session.transaction_read_only = 0 */",
        ] {
            assert!(lifts_read_only(statement, Engine::MySql), "{statement}");
        }
        for statement in [
            "SELECT 1",
            "SHOW transaction_read_only",
            "START TRANSACTION",
        ] {
            assert!(
                !lifts_read_only(statement, Engine::PostgreSql),
                "{statement}"
            );
        }
    }

    #[test]
    fn statements_that_wait_for_a_file() {
        assert!(needs_client_file("COPY t FROM STDIN", Engine::PostgreSql));
        assert!(!needs_client_file("COPY t TO '/tmp/t'", Engine::PostgreSql));
        assert!(needs_client_file(
            "LOAD DATA LOCAL INFILE 'x' INTO TABLE t",
            Engine::MySql
        ));
    }

    #[test]
    fn the_table_of_a_plain_select() {
        let select = |statement| single_table_select(statement, Engine::Sqlite);
        assert_eq!(
            select("SELECT * FROM t WHERE a = 1 ORDER BY b LIMIT 5;"),
            Some(SingleTableSelect {
                schema: None,
                table: "t".into(),
                columns: vec![SelectedColumn::All],
            })
        );
        assert_eq!(
            select("SELECT u.a, \"b c\" AS d, count(x), rowid, a + 1 FROM main.t u"),
            Some(SingleTableSelect {
                schema: Some("main".into()),
                table: "t".into(),
                columns: vec![
                    SelectedColumn::Named("a".into()),
                    SelectedColumn::Named("b c".into()),
                    SelectedColumn::Computed,
                    SelectedColumn::Named("rowid".into()),
                    SelectedColumn::Computed,
                ],
            })
        );
        for statement in [
            "SELECT * FROM a, b",
            "SELECT * FROM a JOIN b",
            "SELECT DISTINCT a FROM t",
            "SELECT a FROM t GROUP BY a",
            "SELECT a FROM t UNION SELECT b FROM u",
            "SELECT a FROM (SELECT 1 AS a)",
            "SELECT 1",
            "INSERT INTO t VALUES (1)",
        ] {
            assert_eq!(select(statement), None, "{statement}");
        }
    }
}
