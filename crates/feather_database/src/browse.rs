//! The statements behind a page of rows: what filters and sorts it, and where it starts. Every name
//! and value that Feather adds is quoted here; only what the user typed stands as it is.

use crate::{
    CellValue, Connection, DatabaseError, Engine, ErrorKind, StatementKind, browse_statement,
    classify, engine::is_plain_number, error::Result, split_statements,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Comparison {
    Equals,
    NotEquals,
    Less,
    Greater,
    AtMost,
    AtLeast,
    Like,
    IsNull,
    IsNotNull,
}

impl Comparison {
    pub const ALL: [Self; 9] = [
        Self::Equals,
        Self::NotEquals,
        Self::Less,
        Self::Greater,
        Self::AtMost,
        Self::AtLeast,
        Self::Like,
        Self::IsNull,
        Self::IsNotNull,
    ];

    fn sign(self) -> &'static str {
        match self {
            Self::Equals => "=",
            Self::NotEquals => "<>",
            Self::Less => "<",
            Self::Greater => ">",
            Self::AtMost => "<=",
            Self::AtLeast => ">=",
            Self::Like => "LIKE",
            Self::IsNull => "IS NULL",
            Self::IsNotNull => "IS NOT NULL",
        }
    }
}

/// A condition on one column. `None` when the value cannot be compared this way, such as a value
/// that was not loaded as a whole.
pub fn condition(
    engine: Engine,
    column: &str,
    comparison: Comparison,
    value: &CellValue,
    is_numeric: bool,
) -> Option<String> {
    let name = engine.quote_identifier(column);
    match (comparison, value) {
        (Comparison::IsNull, _) | (Comparison::Equals, CellValue::Null) => {
            Some(format!("{name} IS NULL"))
        }
        (Comparison::IsNotNull, _) | (Comparison::NotEquals, CellValue::Null) => {
            Some(format!("{name} IS NOT NULL"))
        }
        (_, CellValue::Null) => None,
        (comparison, value) => Some(format!(
            "{name} {} {}",
            comparison.sign(),
            literal(engine, value, is_numeric)?
        )),
    }
}

/// The condition that a column holds one of these values, NULL among them.
pub fn one_of(
    engine: Engine,
    column: &str,
    values: &[CellValue],
    is_numeric: bool,
) -> Option<String> {
    let name = engine.quote_identifier(column);
    let literals: Vec<String> = values
        .iter()
        .filter(|value| !value.is_null())
        .filter_map(|value| literal(engine, value, is_numeric))
        .collect();
    let mut parts = Vec::new();
    if !literals.is_empty() {
        parts.push(format!("{name} IN ({})", literals.join(", ")));
    }
    if values.iter().any(CellValue::is_null) {
        parts.push(format!("{name} IS NULL"));
    }
    (!parts.is_empty()).then(|| format!("({})", parts.join(" OR ")))
}

fn literal(engine: Engine, value: &CellValue, is_numeric: bool) -> Option<String> {
    Some(match value {
        CellValue::Null => "NULL".to_string(),
        CellValue::Number(text) if is_plain_number(text) => signed(text),
        CellValue::Text(text) if is_numeric && is_plain_number(text) => signed(text),
        CellValue::Text(text) | CellValue::Number(text) => engine.string_literal(text),
        CellValue::Binary(bytes) => engine.binary_literal(bytes),
        CellValue::Truncated { .. } => return None,
    })
}

/// A negative number in parentheses, so that a minus sign before it cannot start a comment.
pub(crate) fn signed(number: &str) -> String {
    if number.starts_with('-') {
        format!("({number})")
    } else {
        number.to_string()
    }
}

/// The columns of an ORDER BY, as the field of a grid shows them.
pub fn order_list<'a>(engine: Engine, keys: impl Iterator<Item = (&'a str, bool)>) -> String {
    keys.map(|(column, is_descending)| {
        let direction = if is_descending { " DESC" } else { "" };
        format!("{}{direction}", engine.identifier(column))
    })
    .collect::<Vec<_>>()
    .join(", ")
}

/// What a page of rows is made of.
#[derive(Clone, Copy, Debug, Default)]
pub struct PageQuery<'a> {
    /// What the user typed after WHERE.
    pub filter: &'a str,
    /// Conditions that Feather built, which all have to hold.
    pub conditions: &'a [String],
    /// The list after ORDER BY.
    pub order_by: &'a str,
}

impl PageQuery<'_> {
    pub fn is_empty(&self) -> bool {
        self.filter.is_empty() && self.conditions.is_empty() && self.order_by.is_empty()
    }

    fn append_to(&self, query: &mut String) {
        let mut parts = Vec::new();
        if !self.filter.is_empty() {
            // On lines of its own, because the condition can end with a comment.
            parts.push(format!("(\n{}\n)", self.filter));
        }
        parts.extend(self.conditions.iter().cloned());
        if !parts.is_empty() {
            query.push_str(" WHERE ");
            query.push_str(&parts.join(" AND "));
        }
        if !self.order_by.is_empty() {
            query.push_str(" ORDER BY ");
            query.push_str(self.order_by);
        }
    }
}

/// The rows of a table. With `page`, the rows and the offset of one page; one row more is asked
/// for, which tells whether there is a next page.
pub fn table_page(
    engine: Engine,
    schema: Option<&str>,
    table: &str,
    with_row_id: bool,
    query: PageQuery,
    page: Option<(usize, usize)>,
) -> String {
    let mut text = browse_statement(engine, schema, table, with_row_id);
    query.append_to(&mut text);
    if let Some((rows, offset)) = page {
        text.push_str(&format!(
            "\nLIMIT {} OFFSET {offset}",
            rows.saturating_add(1)
        ));
    }
    text
}

/// The rows of a statement of the user, filtered and sorted around it.
pub fn statement_page(statement: &str, query: PageQuery) -> String {
    if query.is_empty() {
        return statement.to_string();
    }
    let mut text = format!("SELECT * FROM (\n{statement}\n) AS feather_result");
    query.append_to(&mut text);
    text
}

/// Whether the text is one statement that only reads. A filter that the user typed must not turn
/// a question into two statements.
pub fn is_single_read(query: &str, engine: Engine) -> bool {
    let classification = classify(query, engine);
    split_statements(query, engine).len() == 1
        && classification.kind == StatementKind::Read
        && classification.danger.is_none()
}

/// How many rows a statement that reads returns.
pub async fn count_rows(connection: &Connection, query: &str) -> Result<u64> {
    if !is_single_read(query, connection.engine()) {
        return Err(DatabaseError::new(
            ErrorKind::Unsupported,
            "Only the rows of a single SELECT can be counted.",
        ));
    }
    let rows = connection
        .fetch(format!(
            "SELECT count(*) FROM (\n{query}\n) AS feather_count"
        ))
        .await?;
    rows.first()
        .and_then(|row| row.number(0))
        .and_then(|count| u64::try_from(count).ok())
        .ok_or_else(|| {
            DatabaseError::new(ErrorKind::Statement, "The server did not count the rows.")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOSTILE: &str = "a\"`]'; DROP TABLE t; --";

    fn one_statement(engine: Engine, text: &str) {
        assert!(is_single_read(text, engine), "{engine:?}: {text}");
    }

    #[test]
    fn hostile_names_and_values_stay_inside_their_quotes() {
        for engine in Engine::ALL {
            let value = CellValue::text(HOSTILE);
            for comparison in Comparison::ALL {
                let condition = condition(engine, HOSTILE, comparison, &value, false).unwrap();
                let conditions = [condition];
                let query = table_page(
                    engine,
                    Some(HOSTILE),
                    HOSTILE,
                    false,
                    PageQuery {
                        conditions: &conditions,
                        ..PageQuery::default()
                    },
                    Some((10, 20)),
                );
                one_statement(engine, &query);
            }
            let values = [value, CellValue::Null, CellValue::text("\\'; x")];
            let conditions = [one_of(engine, HOSTILE, &values, true).unwrap()];
            let order_by = order_list(engine, [(HOSTILE, true)].into_iter());
            let query = table_page(
                engine,
                None,
                HOSTILE,
                false,
                PageQuery {
                    conditions: &conditions,
                    order_by: &order_by,
                    ..PageQuery::default()
                },
                None,
            );
            one_statement(engine, &query);
        }
    }

    #[test]
    fn conditions_of_every_kind() {
        let engine = Engine::PostgreSql;
        assert_eq!(
            condition(
                engine,
                "id",
                Comparison::Equals,
                &CellValue::text("-1"),
                true
            )
            .as_deref(),
            Some("\"id\" = (-1)")
        );
        assert_eq!(
            condition(
                engine,
                "id",
                Comparison::Equals,
                &CellValue::text("-1"),
                false
            )
            .as_deref(),
            Some("\"id\" = '-1'")
        );
        assert_eq!(
            condition(engine, "a", Comparison::NotEquals, &CellValue::Null, false).as_deref(),
            Some("\"a\" IS NOT NULL")
        );
        assert_eq!(
            condition(engine, "a", Comparison::Less, &CellValue::Null, false),
            None
        );
        assert_eq!(
            one_of(
                Engine::MySql,
                "a",
                &[CellValue::text("x"), CellValue::Null],
                false
            )
            .as_deref(),
            Some("(`a` IN ('x') OR `a` IS NULL)")
        );
    }

    #[test]
    fn a_page_of_a_table_and_of_a_statement() {
        let query = PageQuery {
            filter: "id > 1 -- big",
            order_by: "name DESC",
            ..PageQuery::default()
        };
        assert_eq!(
            table_page(Engine::Sqlite, None, "t", false, query, Some((5, 10))),
            "SELECT * FROM \"t\" WHERE (\nid > 1 -- big\n) ORDER BY name DESC\nLIMIT 6 OFFSET 10"
        );
        assert_eq!(statement_page("SELECT 1", PageQuery::default()), "SELECT 1");
        assert!(!is_single_read(
            "SELECT * FROM t WHERE (1 = 1); DELETE FROM t WHERE (1 = 1)",
            Engine::Sqlite
        ));
    }
}
