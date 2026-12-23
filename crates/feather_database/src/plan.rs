//! Asks how the server would run a statement, without running it, and reads the answer as a tree.

use crate::{
    Engine, Row,
    lexer::{TokenKind, significant_tokens},
};
use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlanNode {
    pub name: String,
    /// Such as the cost and the number of rows.
    pub details: Vec<(String, String)>,
    pub children: Vec<PlanNode>,
}

/// The statement that asks for the plan. `None` for a statement that has none, such as one that
/// changes the schema, and for one that already asks.
pub fn explain_statement(engine: Engine, statement: &str) -> Option<String> {
    let first = significant_tokens(statement, engine)
        .into_iter()
        .find(|token| !token.is_punctuation(statement, "("))
        .filter(|token| token.kind == TokenKind::Word)?;
    let has_plan = first.is_any_word(
        statement,
        &[
            "SELECT", "WITH", "INSERT", "UPDATE", "DELETE", "REPLACE", "MERGE", "VALUES", "TABLE",
        ],
    );
    if !has_plan {
        return None;
    }
    let prefix = match engine {
        Engine::PostgreSql => "EXPLAIN (FORMAT JSON)",
        Engine::MySql | Engine::MariaDb => "EXPLAIN FORMAT=JSON",
        Engine::Sqlite => "EXPLAIN QUERY PLAN",
    };
    Some(format!("{prefix} {statement}"))
}

/// The tree of the rows that [`explain_statement`] returns.
pub fn read_plan(engine: Engine, rows: &[Row]) -> Result<Vec<PlanNode>, String> {
    let unreadable = || "The plan of the server cannot be read.".to_string();
    if engine == Engine::Sqlite {
        return Ok(sqlite_plan(rows, 0, 0));
    }
    let text = rows
        .first()
        .and_then(|row| row.first())
        .and_then(|value| value.display())
        .ok_or_else(unreadable)?;
    let value: Value = serde_json::from_str(&text).map_err(|_| unreadable())?;
    if engine == Engine::PostgreSql {
        let plan = value
            .get(0)
            .and_then(|first| first.get("Plan"))
            .ok_or_else(unreadable)?;
        Ok(vec![postgres_node(plan)])
    } else {
        Ok(mysql_node("plan", &value).children)
    }
}

/// SQLite gives an id, the id of the parent, a number it does not use and a sentence.
fn sqlite_plan(rows: &[Row], parent: i64, depth: usize) -> Vec<PlanNode> {
    // A plan that points back at itself would have no end.
    if depth > 64 {
        return Vec::new();
    }
    let number =
        |row: &Row, index: usize| -> Option<i64> { row.get(index)?.display()?.parse().ok() };
    rows.iter()
        .filter(|row| number(row, 1) == Some(parent))
        .map(|row| PlanNode {
            name: row
                .get(3)
                .and_then(|value| value.display())
                .unwrap_or_default()
                .into_owned(),
            details: Vec::new(),
            children: match number(row, 0) {
                Some(id) if id != parent => sqlite_plan(rows, id, depth + 1),
                _ => Vec::new(),
            },
        })
        .collect()
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(true) => Some("yes".to_string()),
        Value::Bool(false) | Value::Null | Value::Object(_) => None,
        Value::Array(items) => items
            .iter()
            .map(|item| item.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()
            .map(|items| items.join(", ")),
    }
}

fn postgres_node(plan: &Value) -> PlanNode {
    let text = |key: &str| plan.get(key).and_then(scalar);
    let mut name = text("Node Type").unwrap_or_else(|| "Step".to_string());
    if let Some(relation) = text("Relation Name") {
        name.push_str(&format!(" on {relation}"));
    }
    if let Some(index) = text("Index Name") {
        name.push_str(&format!(" using {index}"));
    }
    let details = [
        ("Total Cost", "cost"),
        ("Startup Cost", "startup cost"),
        ("Plan Rows", "rows"),
        ("Plan Width", "width"),
        ("Join Type", "join"),
        ("Index Cond", "index condition"),
        ("Hash Cond", "hash condition"),
        ("Merge Cond", "merge condition"),
        ("Join Filter", "join filter"),
        ("Filter", "filter"),
        ("Sort Key", "sort key"),
        ("Group Key", "group key"),
    ]
    .into_iter()
    .filter_map(|(key, label)| Some((label.to_string(), text(key)?)))
    .collect();
    let children = plan
        .get("Plans")
        .and_then(Value::as_array)
        .map(|plans| plans.iter().map(postgres_node).collect())
        .unwrap_or_default();
    PlanNode {
        name,
        details,
        children,
    }
}

/// MySQL and MariaDB nest their objects in ways that differ between versions, so every object is
/// a step and every plain value one of its details.
fn mysql_node(key: &str, value: &Value) -> PlanNode {
    let mut node = PlanNode {
        name: key.replace('_', " "),
        ..PlanNode::default()
    };
    match value {
        Value::Object(fields) => {
            if let Some(table) = fields.get("table_name").and_then(Value::as_str) {
                node.name = format!("table {table}");
                if let Some(access) = fields.get("access_type").and_then(Value::as_str) {
                    node.name.push_str(&format!(" ({access})"));
                }
            }
            let shown_in_the_name = |key: &str| key == "table_name" || key == "access_type";
            for (key, value) in fields.iter().filter(|(key, _)| !shown_in_the_name(key)) {
                if key == "cost_info"
                    && let Value::Object(costs) = value
                {
                    node.details.extend(
                        costs.iter().filter_map(|(key, value)| {
                            Some((key.replace('_', " "), scalar(value)?))
                        }),
                    );
                } else if let Some(text) = scalar(value) {
                    node.details.push((key.replace('_', " "), text));
                } else if value.is_object() || value.is_array() {
                    node.children.push(mysql_node(key, value));
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                match item.as_object() {
                    Some(fields) if fields.len() == 1 => {
                        for (key, value) in fields {
                            node.children.push(mysql_node(key, value));
                        }
                    }
                    _ => node.children.push(mysql_node(key, item)),
                }
            }
        }
        value => node
            .details
            .extend(scalar(value).map(|text| (node.name.clone(), text))),
    }
    node
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CellValue;

    #[test]
    fn only_statements_with_rows_are_explained() {
        assert_eq!(
            explain_statement(Engine::Sqlite, "SELECT 1").as_deref(),
            Some("EXPLAIN QUERY PLAN SELECT 1")
        );
        assert_eq!(explain_statement(Engine::PostgreSql, "DROP TABLE t"), None);
        assert_eq!(
            explain_statement(Engine::PostgreSql, "ANALYZE SELECT 1"),
            None
        );
        assert_eq!(explain_statement(Engine::MySql, "EXPLAIN SELECT 1"), None);
    }

    #[test]
    fn a_plan_is_a_tree() {
        let row = |id: &str, parent: &str, detail: &str| {
            vec![
                CellValue::text(id),
                CellValue::text(parent),
                CellValue::text("0"),
                CellValue::text(detail),
            ]
        };
        let plan = read_plan(
            Engine::Sqlite,
            &[row("2", "0", "SCAN a"), row("3", "2", "SEARCH b")],
        )
        .unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].children[0].name, "SEARCH b");

        let json = r#"[{"Plan":{"Node Type":"Hash Join","Total Cost":2.5,
            "Plans":[{"Node Type":"Seq Scan","Relation Name":"t"}]}}]"#;
        let plan = read_plan(Engine::PostgreSql, &[vec![CellValue::text(json)]]).unwrap();
        assert_eq!(plan[0].children[0].name, "Seq Scan on t");
        assert_eq!(plan[0].details, [("cost".to_string(), "2.5".to_string())]);

        let json = r#"{"query_block":{"select_id":1,"nested_loop":[
            {"table":{"table_name":"t","access_type":"ALL"}}]}}"#;
        let plan = read_plan(Engine::MySql, &[vec![CellValue::text(json)]]).unwrap();
        assert_eq!(plan[0].name, "query block");
        assert_eq!(plan[0].children[0].children[0].name, "table t (ALL)");

        assert!(read_plan(Engine::MySql, &[]).is_err());
    }
}
