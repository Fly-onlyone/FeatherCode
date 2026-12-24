//! Asks how the server would run a statement, or has run it, and reads the answer as a tree.

use crate::{
    Engine, Row, ServerInfo, StatementKind, classify,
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

/// The first version of MySQL with `EXPLAIN ANALYZE`, as `ServerInfo` numbers versions.
const MYSQL_WITH_ANALYZE: u32 = 80_018;

fn has_plan(engine: Engine, statement: &str) -> bool {
    significant_tokens(statement, engine)
        .into_iter()
        .find(|token| !token.is_punctuation(statement, "("))
        .filter(|token| token.kind == TokenKind::Word)
        .is_some_and(|first| {
            first.is_any_word(
                statement,
                &[
                    "SELECT", "WITH", "INSERT", "UPDATE", "DELETE", "REPLACE", "MERGE", "VALUES",
                    "TABLE",
                ],
            )
        })
}

/// Why there is no Explain Analyse for this engine or this server, as a sentence. Without a
/// version, because nothing is connected yet, the engine alone decides.
pub fn analyze_refusal(engine: Engine, version_number: Option<u32>) -> Option<&'static str> {
    match engine {
        Engine::Sqlite => Some(
            "SQLite has no Explain Analyse. Explain Plan shows how it would run the statement.",
        ),
        Engine::MySql if version_number.is_some_and(|version| version < MYSQL_WITH_ANALYZE) => {
            Some("MySQL has Explain Analyse from version 8.0.18 on.")
        }
        Engine::PostgreSql | Engine::MySql | Engine::MariaDb => None,
    }
}

/// The statement that runs `statement` and reports how it went, or why there is none, as a
/// sentence. The server says which one it takes, because a data source of MySQL can reach a
/// MariaDB.
pub fn analyze_statement(server: &ServerInfo, statement: &str) -> Result<String, String> {
    let engine = server.engine;
    if let Some(reason) = analyze_refusal(engine, Some(server.version_number)) {
        return Err(reason.to_string());
    }
    if !has_plan(engine, statement) {
        return Err("Only a statement that reads or changes rows can be analysed.".to_string());
    }
    let prefix = match engine {
        Engine::PostgreSql => "EXPLAIN (ANALYZE, FORMAT JSON)",
        Engine::MariaDb => "ANALYZE FORMAT=JSON",
        Engine::MySql => {
            // MySQL analyses no change of a single table, and says nothing clear about it.
            if classify(statement, engine).kind != StatementKind::Read {
                return Err(
                    "MySQL analyses only statements that read. Use Explain Plan for a change."
                        .to_string(),
                );
            }
            "EXPLAIN ANALYZE"
        }
        Engine::Sqlite => return Err("SQLite has no Explain Analyse.".to_string()),
    };
    Ok(format!("{prefix} {statement}"))
}

/// The statement that asks for the plan. `None` for a statement that has none, such as one that
/// changes the schema, and for one that already asks.
pub fn explain_statement(engine: Engine, statement: &str) -> Option<String> {
    if !has_plan(engine, statement) {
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
        let answer = value.get(0).ok_or_else(unreadable)?;
        let plan = answer.get("Plan").ok_or_else(unreadable)?;
        let mut node = postgres_node(plan);
        // Only after an analysis.
        node.details.extend(
            [
                ("Planning Time", "planning time (ms)"),
                ("Execution Time", "execution time (ms)"),
            ]
            .into_iter()
            .filter_map(|(key, label)| {
                Some((label.to_string(), answer.get(key).and_then(scalar)?))
            }),
        );
        Ok(vec![node])
    } else {
        Ok(mysql_node("plan", &value).children)
    }
}

/// The tree of the rows that [`analyze_statement`] returns.
pub fn read_analysis(engine: Engine, rows: &[Row]) -> Result<Vec<PlanNode>, String> {
    if engine != Engine::MySql {
        return read_plan(engine, rows);
    }
    let text = rows
        .first()
        .and_then(|row| row.first())
        .and_then(|value| value.display())
        .ok_or_else(|| "The plan of the server cannot be read.".to_string())?;
    let nodes = text_tree(&text);
    if nodes.is_empty() {
        return Err(format!("The plan of the server cannot be read: {text}"));
    }
    Ok(nodes)
}

/// MySQL writes the analysis as lines such as `    -> Table scan on t  (cost=1 rows=2)`, where
/// the indent says which step a line belongs to.
fn text_tree(text: &str) -> Vec<PlanNode> {
    fn close(open: &mut Vec<(usize, PlanNode)>, roots: &mut Vec<PlanNode>) {
        if let Some((_, node)) = open.pop() {
            match open.last_mut() {
                Some((_, parent)) => parent.children.push(node),
                None => roots.push(node),
            }
        }
    }
    let mut roots = Vec::new();
    let mut open: Vec<(usize, PlanNode)> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let Some(step) = trimmed.strip_prefix("-> ") else {
            continue;
        };
        let indent = line.len() - trimmed.len();
        while open.last().is_some_and(|(other, _)| *other >= indent) {
            close(&mut open, &mut roots);
        }
        open.push((indent, text_node(step)));
    }
    while !open.is_empty() {
        close(&mut open, &mut roots);
    }
    roots
}

fn text_node(step: &str) -> PlanNode {
    let start = ["(cost=", "(actual ", "(never executed)", "(rows="]
        .iter()
        .filter_map(|mark| step.find(mark))
        .min()
        .unwrap_or(step.len());
    let (name, numbers) = step.split_at_checked(start).unwrap_or((step, ""));
    let mut details = Vec::new();
    for group in numbers.split(')') {
        let group = group.trim().trim_start_matches('(');
        if group == "never executed" {
            details.push(("never executed".to_string(), "yes".to_string()));
            continue;
        }
        let is_actual = group.starts_with("actual ");
        for part in group.split_whitespace() {
            let Some((key, value)) = part.split_once('=') else {
                continue;
            };
            let key = match (is_actual, key) {
                (true, "time") => "actual time (ms)".to_string(),
                (true, "rows") => "actual rows".to_string(),
                _ => key.to_string(),
            };
            details.push((key, value.to_string()));
        }
    }
    PlanNode {
        name: name.trim().to_string(),
        details,
        children: Vec::new(),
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
        ("Actual Total Time", "actual time (ms)"),
        ("Actual Rows", "actual rows"),
        ("Actual Loops", "loops"),
        ("Rows Removed by Filter", "removed by filter"),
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

/// MariaDB starts the names of what it measured with `r_`.
fn detail_name(key: &str) -> String {
    match key.strip_prefix("r_") {
        Some(measured) => format!("actual {}", measured.replace('_', " ")),
        None => key.replace('_', " "),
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
                    node.details.push((detail_name(key), text));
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

    fn server(engine: Engine, version_number: u32) -> ServerInfo {
        ServerInfo {
            engine,
            version: String::new(),
            version_number,
            default_schema: None,
            time_zone: None,
            is_encrypted: None,
        }
    }

    #[test]
    fn each_server_takes_its_own_analysis_or_says_why_not() {
        assert_eq!(
            analyze_statement(&server(Engine::PostgreSql, 160_000), "DELETE FROM t").as_deref(),
            Ok("EXPLAIN (ANALYZE, FORMAT JSON) DELETE FROM t")
        );
        assert_eq!(
            analyze_statement(&server(Engine::MariaDb, 110_400), "SELECT 1").as_deref(),
            Ok("ANALYZE FORMAT=JSON SELECT 1")
        );
        assert_eq!(
            analyze_statement(&server(Engine::MySql, 80_400), "SELECT 1").as_deref(),
            Ok("EXPLAIN ANALYZE SELECT 1")
        );
        assert!(analyze_statement(&server(Engine::MySql, 80_400), "DELETE FROM t").is_err());
        assert!(analyze_statement(&server(Engine::MySql, 50_700), "SELECT 1").is_err());
        assert!(analyze_statement(&server(Engine::Sqlite, 0), "SELECT 1").is_err());
        assert!(analyze_statement(&server(Engine::PostgreSql, 160_000), "DROP TABLE t").is_err());
        // What runs a change is known as one, which is what read-only sources and the question
        // before it rely on.
        let statement =
            analyze_statement(&server(Engine::PostgreSql, 160_000), "DELETE FROM t").unwrap();
        assert_eq!(
            classify(&statement, Engine::PostgreSql).kind,
            StatementKind::Write
        );
    }

    #[test]
    fn an_analysis_of_mysql_is_a_tree_too() {
        let text = "-> Filter: (t.i > 8)  (cost=0.75 rows=1.67) (actual time=0.01..0.02 rows=1 loops=1)\n    -> Table scan on t  (cost=0.75 rows=5) (actual time=0.015..0.016 rows=5 loops=1)\n";
        let plan = read_analysis(Engine::MySql, &[vec![CellValue::text(text)]]).unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].name, "Filter: (t.i > 8)");
        assert_eq!(plan[0].children[0].name, "Table scan on t");
        assert!(
            plan[0]
                .details
                .contains(&("actual rows".to_string(), "1".to_string()))
        );
    }
}
