//! Suggestions for SQL from the text around the cursor and the schema that was read before. Nothing
//! here asks the database.

use crate::{
    Engine, SchemaSnapshot,
    lexer::{Lexer, Token, TokenKind},
    schema::TableColumn,
    statements::split_statements,
};
use std::{collections::HashSet, ops::Range};

const MAX_ITEMS: usize = 500;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Completions {
    /// The part of the text that an item replaces: what is typed of the word at the cursor.
    pub replace: Range<usize>,
    /// The best first.
    pub items: Vec<CompletionItem>,
    /// There are more, so ask again when the word gets longer.
    pub is_incomplete: bool,
    /// Tables of the statement whose columns are not known yet, as schema and name.
    pub unknown_columns: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionItem {
    pub label: String,
    /// With quotes where the database needs them.
    pub insert_text: String,
    pub kind: CompletionKind,
    /// The type of a column, or the schema of a table.
    pub detail: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CompletionKind {
    Column,
    Alias,
    Table,
    View,
    Schema,
    Function,
    Keyword,
}

/// A table that the statement names, under the name by which the statement calls it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TableReference {
    schema: Option<String>,
    table: String,
    alias: Option<String>,
}

enum Context {
    /// After `FROM` and the like.
    Tables,
    /// In the parentheses after `INSERT INTO table`.
    ColumnsOf(TableReference),
    /// After `name.` or `schema.name.`
    Members(Vec<String>),
    Expression,
    /// At the start of a statement.
    Statement,
}

pub fn complete(source: &str, cursor: usize, schema: &SchemaSnapshot) -> Completions {
    let engine = schema.engine;
    let cursor = floor_char_boundary(source, cursor);
    let statement = statement_around(source, engine, cursor);
    let text = source.get(statement.clone()).unwrap_or("");
    let cursor_in_text = cursor - statement.start;
    let tokens: Vec<Token> = Lexer::new(text, engine).collect();

    let mut before: Vec<&Token> = Vec::new();
    let mut current = None;
    for token in &tokens {
        if token.range.end < cursor_in_text {
            before.push(token);
        } else if token.range.start < cursor_in_text {
            current = Some(token);
        }
    }
    let mut replace = cursor_in_text..cursor_in_text;
    let mut typed = String::new();
    if let Some(token) = current {
        match token.kind {
            TokenKind::Word => {
                replace.start = token.range.start;
                typed = text.get(replace.clone()).unwrap_or_default().to_string();
            }
            TokenKind::QuotedIdentifier => {
                // Behind the closing quote the name is finished.
                if token.is_terminated && token.range.end == cursor_in_text {
                    return Completions::default();
                }
                replace = token.range.start..if token.is_terminated {
                    token.range.end
                } else {
                    cursor_in_text
                };
                typed = text
                    .get(token.range.start + 1..cursor_in_text)
                    .unwrap_or_default()
                    .to_string();
            }
            TokenKind::Punctuation | TokenKind::Delimiter | TokenKind::ExecutableComment => {
                before.push(token);
            }
            TokenKind::String | TokenKind::Number | TokenKind::Comment => {
                let is_inside = !token.is_terminated || token.range.end > cursor_in_text;
                // A line comment has no end of its own.
                if is_inside || token.kind != TokenKind::String {
                    return Completions::default();
                }
                before.push(token);
            }
        }
    }
    before.retain(|token| token.kind != TokenKind::Comment);

    let significant: Vec<&Token> = tokens
        .iter()
        .filter(|token| token.kind != TokenKind::Comment)
        .collect();
    let references = table_references(text, &significant);
    let common_tables = common_tables(text, &significant);
    let mut suggestions = Suggestions {
        schema,
        typed: typed.to_lowercase(),
        items: Vec::new(),
        seen: HashSet::new(),
        unknown_columns: Vec::new(),
    };
    match context(text, &before) {
        Context::Tables => {
            for name in &common_tables {
                suggestions.add(CompletionKind::Table, name, None);
            }
            suggestions.tables();
            suggestions.schemas();
        }
        Context::ColumnsOf(reference) => suggestions.columns_of(&reference),
        Context::Members(path) => suggestions.members(&path, &references),
        Context::Expression => {
            for reference in &references {
                suggestions.columns_of(reference);
            }
            for reference in &references {
                let name = reference.alias.as_ref().unwrap_or(&reference.table);
                suggestions.add(CompletionKind::Alias, name, None);
            }
            if references.is_empty() {
                suggestions.tables();
            }
            suggestions.functions();
            suggestions.keywords();
        }
        Context::Statement => suggestions.keywords(),
    }

    let Suggestions {
        mut items,
        unknown_columns,
        typed,
        ..
    } = suggestions;
    // A stable sort, so that the columns stay in the order of the table.
    items.sort_by_key(|item| (!item.label.to_lowercase().starts_with(&typed), item.kind));
    let is_incomplete = items.len() > MAX_ITEMS;
    items.truncate(MAX_ITEMS);
    Completions {
        replace: statement.start + replace.start..statement.start + replace.end,
        items,
        is_incomplete,
        unknown_columns,
    }
}

fn floor_char_boundary(source: &str, offset: usize) -> usize {
    let mut offset = offset.min(source.len());
    while !source.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// The statement at the cursor, with the blank text before and after it.
fn statement_around(source: &str, engine: Engine, cursor: usize) -> Range<usize> {
    let mut start = 0;
    for statement in split_statements(source, engine) {
        let is_ended = source
            .get(statement.range.end..statement.outer_range.end)
            .is_some_and(|delimiter| !delimiter.is_empty());
        if cursor < statement.outer_range.end || !is_ended {
            return start..statement.range.end.max(cursor);
        }
        start = statement.outer_range.end;
    }
    start.min(cursor)..source.len()
}

fn context(text: &str, before: &[&Token]) -> Context {
    let Some(last) = before.last() else {
        return Context::Statement;
    };
    if last.is_punctuation(text, ".") {
        let mut path = Vec::new();
        let mut index = before.len();
        while let Some(dot) = index.checked_sub(1)
            && before
                .get(dot)
                .is_some_and(|token| token.is_punctuation(text, "."))
            && let Some(name) = dot
                .checked_sub(1)
                .and_then(|index| before.get(index)?.name(text))
        {
            path.insert(0, name);
            index = dot - 1;
        }
        return Context::Members(path);
    }
    if let Some(reference) = insert_target(text, before) {
        return Context::ColumnsOf(reference);
    }
    let expects_table = |token: &Token| {
        token.is_any_word(
            text,
            &[
                "FROM",
                "JOIN",
                "INTO",
                "UPDATE",
                "TABLE",
                "VIEW",
                "DESCRIBE",
                "TRUNCATE",
                "REFERENCES",
                "ONLY",
            ],
        )
    };
    if expects_table(last) {
        return Context::Tables;
    }
    // `FROM a, |`: go back over the list to the word that started it.
    if last.is_punctuation(text, ",") {
        let mut depth = 0_usize;
        for token in before.iter().rev().skip(1) {
            if token.is_punctuation(text, ")") {
                depth += 1;
            } else if token.is_punctuation(text, "(") {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            } else if depth == 0 && token.kind == TokenKind::Word {
                if token.is_word(text, "FROM") {
                    return Context::Tables;
                }
                if token.is_any_word(
                    text,
                    &[
                        "SELECT", "WHERE", "SET", "ON", "BY", "HAVING", "VALUES", "USING",
                    ],
                ) {
                    break;
                }
            }
        }
    }
    Context::Expression
}

/// The table of `INSERT INTO table (a, |`.
fn insert_target(text: &str, before: &[&Token]) -> Option<TableReference> {
    let open = before
        .iter()
        .rposition(|token| token.is_punctuation(text, "("))?;
    let is_name_list = before.iter().skip(open + 1).all(|token| {
        token.is_punctuation(text, ",")
            || matches!(token.kind, TokenKind::Word | TokenKind::QuotedIdentifier)
    });
    let into = before
        .iter()
        .take(open)
        .rposition(|token| token.is_word(text, "INTO"))?;
    let (reference, end) = table_name(text, before, into + 1)?;
    (is_name_list && end == open).then_some(reference)
}

/// Reads `schema.table` or `table` at `index`. Returns the index after it.
fn table_name(text: &str, tokens: &[&Token], index: usize) -> Option<(TableReference, usize)> {
    let name = |index: usize| tokens.get(index)?.name(text);
    let mut table = name(index)?;
    let mut schema = None;
    let mut end = index + 1;
    while tokens
        .get(end)
        .is_some_and(|token| token.is_punctuation(text, "."))
        && let Some(next) = name(end + 1)
    {
        schema = Some(std::mem::replace(&mut table, next));
        end += 2;
    }
    Some((
        TableReference {
            schema,
            table,
            alias: None,
        },
        end,
    ))
}

/// The tables after FROM, JOIN, UPDATE and INTO, wherever they are in the statement.
fn table_references(text: &str, tokens: &[&Token]) -> Vec<TableReference> {
    // Words that follow a table and are not its alias.
    const NO_ALIAS: &[&str] = &[
        "WHERE",
        "JOIN",
        "INNER",
        "LEFT",
        "RIGHT",
        "FULL",
        "CROSS",
        "NATURAL",
        "ON",
        "USING",
        "SET",
        "GROUP",
        "ORDER",
        "HAVING",
        "LIMIT",
        "OFFSET",
        "UNION",
        "INTERSECT",
        "EXCEPT",
        "VALUES",
        "SELECT",
        "RETURNING",
        "WINDOW",
        "FETCH",
        "FOR",
        "DEFAULT",
        "OUTER",
        "LATERAL",
        "TABLESAMPLE",
        "PARTITION",
        "INDEXED",
        "STRAIGHT_JOIN",
        "WHEN",
        "FROM",
        "AND",
        "OR",
    ];
    let mut references = Vec::new();
    let mut index = 0;
    while let Some(token) = tokens.get(index) {
        index += 1;
        if !token.is_any_word(text, &["FROM", "JOIN", "UPDATE", "INTO"]) {
            continue;
        }
        let is_list = token.is_word(text, "FROM");
        while let Some(next) = tokens.get(index)
            && !(next.kind == TokenKind::Word && next.is_any_word(text, NO_ALIAS))
        {
            if next.is_any_word(text, &["ONLY", "IGNORE"]) {
                index += 1;
                continue;
            }
            let Some((mut reference, end)) = table_name(text, tokens, index) else {
                break;
            };
            index = end;
            // A function in FROM, or the columns of an INSERT.
            let is_call = tokens
                .get(index)
                .is_some_and(|token| token.is_punctuation(text, "("));
            if tokens
                .get(index)
                .is_some_and(|token| token.is_word(text, "AS"))
            {
                index += 1;
            }
            if let Some(alias) = tokens.get(index)
                && !(alias.kind == TokenKind::Word && alias.is_any_word(text, NO_ALIAS))
                && let Some(alias) = alias.name(text)
            {
                reference.alias = Some(alias);
                index += 1;
            }
            if !(is_call && is_list) {
                references.push(reference);
            }
            if is_list
                && tokens
                    .get(index)
                    .is_some_and(|token| token.is_punctuation(text, ","))
            {
                index += 1;
            } else {
                break;
            }
        }
    }
    references
}

/// The names after WITH: `WITH a AS (…), b (x) AS (…)`.
fn common_tables(text: &str, tokens: &[&Token]) -> Vec<String> {
    if !tokens
        .first()
        .is_some_and(|token| token.is_word(text, "WITH"))
    {
        return Vec::new();
    }
    let mut names = Vec::new();
    let mut depth = 0_usize;
    let mut expects_name = true;
    for token in tokens.iter().skip(1) {
        if token.is_punctuation(text, "(") {
            depth += 1;
        } else if token.is_punctuation(text, ")") {
            depth = depth.saturating_sub(1);
        } else if depth == 0 {
            if token.is_punctuation(text, ",") {
                expects_name = true;
            } else if token.is_word(text, "SELECT") {
                break;
            } else if expects_name && !token.is_word(text, "RECURSIVE") {
                names.extend(token.name(text));
                expects_name = false;
            }
        }
    }
    names
}

struct Suggestions<'a> {
    schema: &'a SchemaSnapshot,
    /// In lower case.
    typed: String,
    items: Vec<CompletionItem>,
    seen: HashSet<(CompletionKind, String)>,
    unknown_columns: Vec<(String, String)>,
}

impl Suggestions<'_> {
    fn add(&mut self, kind: CompletionKind, name: &str, detail: Option<&str>) {
        if !matches_typed(name, &self.typed) || !self.seen.insert((kind, name.to_string())) {
            return;
        }
        let insert_text = if matches!(kind, CompletionKind::Keyword | CompletionKind::Function) {
            name.to_string()
        } else {
            self.schema.engine.identifier(name)
        };
        self.items.push(CompletionItem {
            label: name.to_string(),
            insert_text,
            kind,
            detail: detail.map(str::to_string),
        });
    }

    fn tables(&mut self) {
        let snapshot = self.schema;
        let default = snapshot.default_schema.as_deref();
        for schema in snapshot.schemas.iter().flatten() {
            // Only the default schema is found without its name.
            if default.is_some_and(|default| default != schema.name) {
                continue;
            }
            self.tables_of(&schema.name);
        }
    }

    fn tables_of(&mut self, schema: &str) {
        let snapshot = self.schema;
        let Some(objects) = snapshot
            .schema(schema)
            .and_then(|schema| schema.objects.as_ref())
        else {
            return;
        };
        for table in &objects.tables {
            let kind = match table.kind {
                crate::schema::TableKind::View | crate::schema::TableKind::MaterializedView => {
                    CompletionKind::View
                }
                _ => CompletionKind::Table,
            };
            self.add(kind, &table.name, Some(schema));
        }
    }

    fn schemas(&mut self) {
        let snapshot = self.schema;
        for schema in snapshot.schemas.iter().flatten() {
            self.add(CompletionKind::Schema, &schema.name, None);
        }
    }

    fn columns_of(&mut self, reference: &TableReference) {
        let snapshot = self.schema;
        let Some((schema, table)) = snapshot.table(reference.schema.as_deref(), &reference.table)
        else {
            return;
        };
        match &table.columns {
            Some(columns) => self.columns(columns),
            None => {
                let unknown = (schema.name.clone(), table.name.clone());
                if !self.unknown_columns.contains(&unknown) {
                    self.unknown_columns.push(unknown);
                }
            }
        }
    }

    fn columns(&mut self, columns: &[TableColumn]) {
        for column in columns {
            self.add(
                CompletionKind::Column,
                &column.name,
                Some(&column.type_name),
            );
        }
    }

    fn members(&mut self, path: &[String], references: &[TableReference]) {
        match path {
            [name] => {
                // Unquoted names are the same in any case.
                let named: Vec<&TableReference> = references
                    .iter()
                    .filter(|reference| {
                        reference
                            .alias
                            .as_ref()
                            .unwrap_or(&reference.table)
                            .eq_ignore_ascii_case(name)
                    })
                    .collect();
                let snapshot = self.schema;
                // While somebody types `FROM audit.`, the schema looks like a table of the statement.
                let is_table = named.iter().any(|reference| {
                    snapshot
                        .table(reference.schema.as_deref(), &reference.table)
                        .is_some()
                });
                for reference in &named {
                    self.columns_of(reference);
                }
                if !is_table {
                    if snapshot.schema(name).is_some() {
                        self.tables_of(name);
                        self.routines_of(name);
                    } else {
                        // The FROM of this SELECT may not be written yet.
                        self.columns_of(&TableReference {
                            schema: None,
                            table: name.clone(),
                            alias: None,
                        });
                    }
                }
            }
            [.., schema, table] => self.columns_of(&TableReference {
                schema: Some(schema.clone()),
                table: table.clone(),
                alias: None,
            }),
            [] => {}
        }
    }

    fn routines_of(&mut self, schema: &str) {
        let snapshot = self.schema;
        let routines = snapshot
            .schema(schema)
            .and_then(|schema| schema.objects.as_ref())
            .map(|objects| objects.routines.as_slice())
            .unwrap_or_default();
        for routine in routines {
            self.add(
                CompletionKind::Function,
                &routine.name,
                Some(&routine.arguments),
            );
        }
    }

    fn functions(&mut self) {
        let snapshot = self.schema;
        if let Some(schema) = &snapshot.default_schema {
            self.routines_of(schema);
        }
        for function in snapshot.engine.functions() {
            self.add(CompletionKind::Function, function, None);
        }
    }

    fn keywords(&mut self) {
        for keyword in self.schema.engine.keywords() {
            self.add(CompletionKind::Keyword, keyword, None);
        }
    }
}

/// Whether the letters that were typed come in the name in this order.
fn matches_typed(name: &str, typed: &str) -> bool {
    let name = name.to_lowercase();
    let mut letters = name.chars();
    typed
        .chars()
        .all(|wanted| letters.any(|letter| letter == wanted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{Routine, RoutineKind, Schema, SchemaObjects, Table, TableKind};
    use std::sync::Arc;

    fn table(name: &str, columns: Option<&[&str]>) -> Arc<Table> {
        Arc::new(Table {
            name: name.into(),
            kind: TableKind::Table,
            comment: None,
            columns: columns.map(|columns| {
                columns
                    .iter()
                    .map(|name| TableColumn {
                        name: name.to_string(),
                        type_name: "text".into(),
                        is_nullable: true,
                        default: None,
                        comment: None,
                        is_primary_key: false,
                        is_generated: false,
                    })
                    .collect()
            }),
            details: None,
        })
    }

    fn snapshot() -> SchemaSnapshot {
        SchemaSnapshot {
            engine: Engine::PostgreSql,
            default_schema: Some("public".into()),
            schemas: Some(vec![
                Arc::new(Schema {
                    name: "public".into(),
                    is_system: false,
                    objects: Some(Arc::new(SchemaObjects {
                        tables: vec![
                            table("orders", Some(&["id", "user_id", "Total"])),
                            table("users", Some(&["id", "name"])),
                            table("logs", None),
                        ],
                        routines: vec![Routine {
                            name: "order_total".into(),
                            kind: RoutineKind::Function,
                            arguments: "id integer".into(),
                            returns: None,
                        }],
                        ..SchemaObjects::default()
                    })),
                }),
                Arc::new(Schema {
                    name: "audit".into(),
                    is_system: false,
                    objects: Some(Arc::new(SchemaObjects {
                        tables: vec![table("events", Some(&["at"]))],
                        ..SchemaObjects::default()
                    })),
                }),
            ]),
        }
    }

    /// The cursor is at the `|`.
    fn completions(source: &str) -> Completions {
        let cursor = source.find('|').unwrap();
        complete(&source.replacen('|', "", 1), cursor, &snapshot())
    }

    fn labels(source: &str, kind: CompletionKind) -> Vec<String> {
        completions(source)
            .items
            .into_iter()
            .filter(|item| item.kind == kind)
            .map(|item| item.label)
            .collect()
    }

    #[test]
    fn tables_where_a_table_belongs() {
        for source in [
            "SELECT * FROM |",
            "SELECT * FROM users u, |",
            "SELECT * FROM users JOIN |",
            "INSERT INTO |",
            "UPDATE |",
        ] {
            assert_eq!(
                labels(source, CompletionKind::Table),
                ["orders", "users", "logs"],
                "{source}"
            );
            assert!(labels(source, CompletionKind::Keyword).is_empty());
        }
        assert_eq!(
            labels("SELECT * FROM audit.|", CompletionKind::Table),
            ["events"]
        );
        assert_eq!(
            labels("SELECT * FROM us|", CompletionKind::Table),
            ["users"]
        );
        assert_eq!(
            labels(
                "WITH recent AS (SELECT 1) SELECT * FROM r|",
                CompletionKind::Table
            ),
            ["recent", "orders", "users"]
        );
    }

    #[test]
    fn columns_of_the_tables_in_the_statement() {
        assert_eq!(
            labels("SELECT | FROM users", CompletionKind::Column),
            ["id", "name"]
        );
        assert_eq!(
            labels(
                "SELECT o.| FROM users u JOIN orders AS o ON true",
                CompletionKind::Column
            ),
            ["id", "user_id", "Total"]
        );
        assert_eq!(
            labels(
                "SELECT 1; SELECT * FROM users WHERE n|; SELECT 2",
                CompletionKind::Column
            ),
            ["name"]
        );
        assert_eq!(
            labels(
                "INSERT INTO orders (id, |) VALUES (1)",
                CompletionKind::Column
            ),
            ["id", "user_id", "Total"]
        );
        assert_eq!(
            labels("SELECT audit.events.|", CompletionKind::Column),
            ["at"]
        );
        assert_eq!(
            labels("SELECT * FROM users u WHERE |", CompletionKind::Alias),
            ["u"]
        );
    }

    #[test]
    fn names_are_quoted_when_the_database_needs_it() {
        let completions = completions("SELECT tot| FROM orders");
        let total = completions
            .items
            .iter()
            .find(|item| item.label == "Total")
            .unwrap();
        assert_eq!(total.insert_text, "\"Total\"");
        assert_eq!(total.detail.as_deref(), Some("text"));
        assert_eq!(completions.replace, 7..10);
    }

    #[test]
    fn unknown_columns_are_reported() {
        assert_eq!(
            completions("SELECT | FROM logs").unknown_columns,
            [("public".to_string(), "logs".to_string())]
        );
    }

    #[test]
    fn keywords_and_functions() {
        assert!(
            labels("SEL|", CompletionKind::Keyword)
                .first()
                .is_some_and(|label| label == "SELECT")
        );
        assert!(
            labels("SELECT order_t| FROM users", CompletionKind::Function)
                .contains(&"order_total".to_string())
        );
        assert!(labels("SELECT coal|", CompletionKind::Function).contains(&"coalesce".to_string()));
    }

    #[test]
    fn nothing_inside_a_text_or_a_comment() {
        for source in [
            "SELECT 'us|'",
            "SELECT 'us|",
            "SELECT 1 -- us|",
            "SELECT /* us| */ 1",
            "SELECT 12|",
        ] {
            assert!(completions(source).items.is_empty(), "{source}");
        }
    }

    #[test]
    fn any_cursor_is_accepted() {
        let source = "SELECT 'é' FROM \"ü";
        for cursor in 0..source.len() + 3 {
            complete(source, cursor, &snapshot());
        }
        complete("", 0, &SchemaSnapshot::new(Engine::Sqlite));
    }
}
