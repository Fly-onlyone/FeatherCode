//! The statements that change the objects of a database. Names are quoted here; types, default
//! values and the query of a view are SQL that the user typed, and the user sees the whole
//! statement before it runs.

use crate::{
    CellValue, Connection, Engine, NewValue,
    browse::count_rows,
    browse_statement,
    connection::TextRow,
    error::Result,
    schema::{TableColumn, TableKind},
    split_statements,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewColumn {
    pub name: String,
    pub type_name: String,
    pub is_nullable: bool,
    pub is_primary_key: bool,
    pub default: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaChange {
    CreateTable {
        schema: String,
        name: String,
        columns: Vec<NewColumn>,
    },
    AddColumn {
        schema: String,
        table: String,
        column: NewColumn,
    },
    CreateIndex {
        schema: String,
        table: String,
        name: String,
        columns: Vec<String>,
        is_unique: bool,
    },
    CreateView {
        schema: String,
        name: String,
        query: String,
    },
    CreateSchema {
        name: String,
    },
    RenameTable {
        schema: String,
        table: String,
        new_name: String,
        kind: TableKind,
    },
    RenameColumn {
        schema: String,
        table: String,
        column: String,
        new_name: String,
    },
    RenameIndex {
        schema: String,
        table: String,
        index: String,
        new_name: String,
    },
    RenameSchema {
        schema: String,
        new_name: String,
    },
    DropTable {
        schema: String,
        table: String,
        kind: TableKind,
    },
    DropColumn {
        schema: String,
        table: String,
        column: String,
    },
    DropIndex {
        schema: String,
        table: String,
        index: String,
    },
    DropSchema {
        schema: String,
    },
    TruncateTable {
        schema: String,
        table: String,
    },
    /// PostgreSQL only, as are the two after it: MySQL changes a column by writing all of it anew,
    /// which would lose what Feather does not know about it.
    SetColumnType {
        schema: String,
        table: String,
        column: String,
        type_name: String,
    },
    SetColumnNullable {
        schema: String,
        table: String,
        column: String,
        is_nullable: bool,
    },
    SetColumnDefault {
        schema: String,
        table: String,
        column: String,
        default: Option<String>,
    },
}

/// The statement of a change, without its delimiter, or why there is none, as a sentence.
pub fn statement(engine: Engine, change: &SchemaChange) -> Result<String, String> {
    let is_mysql = engine.is_mysql_family();
    let name = |name: &str| -> Result<String, String> {
        if name.trim().is_empty() {
            Err("Enter a name.".to_string())
        } else if name.contains('\0') {
            Err("A name cannot hold this character.".to_string())
        } else {
            Ok(engine.quote_identifier(name))
        }
    };
    let qualified = |schema: &str, object: &str| -> Result<String, String> {
        Ok(format!("{}.{}", name(schema)?, name(object)?))
    };
    let not_here = |what: &str| Err(format!("{} cannot {what}.", engine.name()));
    let postgres_column = |schema: &str, table: &str, column: &str| -> Result<String, String> {
        if engine != Engine::PostgreSql {
            return Err(format!(
                "Change the column with ALTER TABLE in a console; Feather does not for {}.",
                engine.name()
            ));
        }
        Ok(format!(
            "ALTER TABLE {} ALTER COLUMN {}",
            qualified(schema, table)?,
            name(column)?
        ))
    };
    let text = match change {
        SchemaChange::CreateTable {
            schema,
            name: table,
            columns,
        } => {
            if columns.is_empty() {
                return Err("A table needs a column.".to_string());
            }
            let mut lines = Vec::new();
            for column in columns {
                lines.push(format!("    {}", column_definition(engine, column)?));
            }
            let key = columns
                .iter()
                .filter(|column| column.is_primary_key)
                .map(|column| name(&column.name))
                .collect::<Result<Vec<_>, _>>()?;
            if !key.is_empty() {
                lines.push(format!("    PRIMARY KEY ({})", key.join(", ")));
            }
            format!(
                "CREATE TABLE {} (\n{}\n)",
                qualified(schema, table)?,
                lines.join(",\n")
            )
        }
        SchemaChange::AddColumn {
            schema,
            table,
            column,
        } => format!(
            "ALTER TABLE {} ADD COLUMN {}",
            qualified(schema, table)?,
            column_definition(engine, column)?
        ),
        SchemaChange::CreateIndex {
            schema,
            table,
            name: index,
            columns,
            is_unique,
        } => {
            if columns.is_empty() {
                return Err("An index needs a column.".to_string());
            }
            let columns = columns
                .iter()
                .map(|column| name(column))
                .collect::<Result<Vec<_>, _>>()?
                .join(", ");
            let kind = if *is_unique { "UNIQUE INDEX" } else { "INDEX" };
            // SQLite names the schema with the index, and the others with the table.
            if engine == Engine::Sqlite {
                format!(
                    "CREATE {kind} {} ON {} ({columns})",
                    qualified(schema, index)?,
                    name(table)?
                )
            } else {
                format!(
                    "CREATE {kind} {} ON {} ({columns})",
                    name(index)?,
                    qualified(schema, table)?
                )
            }
        }
        SchemaChange::CreateView {
            schema,
            name: view,
            query,
        } => {
            let query = query.trim().trim_end_matches(';').trim_end();
            if query.is_empty() {
                return Err("Enter the SELECT of the view.".to_string());
            }
            format!("CREATE VIEW {} AS\n{query}", qualified(schema, view)?)
        }
        SchemaChange::CreateSchema { name: schema } => match engine {
            Engine::PostgreSql => format!("CREATE SCHEMA {}", name(schema)?),
            Engine::MySql | Engine::MariaDb => format!("CREATE DATABASE {}", name(schema)?),
            Engine::Sqlite => return not_here("make a schema"),
        },
        SchemaChange::RenameTable {
            schema,
            table,
            new_name,
            kind,
        } => {
            let from = qualified(schema, table)?;
            match (engine, kind) {
                // Without the schema, MySQL moves the table into the current database.
                (Engine::MySql | Engine::MariaDb, _) => {
                    format!("RENAME TABLE {from} TO {}", qualified(schema, new_name)?)
                }
                (Engine::Sqlite, TableKind::View) => return not_here("rename a view"),
                (Engine::Sqlite, _) => format!("ALTER TABLE {from} RENAME TO {}", name(new_name)?),
                (Engine::PostgreSql, kind) => format!(
                    "ALTER {} {from} RENAME TO {}",
                    object_word(*kind),
                    name(new_name)?
                ),
            }
        }
        SchemaChange::RenameColumn {
            schema,
            table,
            column,
            new_name,
        } => format!(
            "ALTER TABLE {} RENAME COLUMN {} TO {}",
            qualified(schema, table)?,
            name(column)?,
            name(new_name)?
        ),
        SchemaChange::RenameIndex {
            schema,
            table,
            index,
            new_name,
        } => match engine {
            Engine::PostgreSql => format!(
                "ALTER INDEX {} RENAME TO {}",
                qualified(schema, index)?,
                name(new_name)?
            ),
            Engine::MySql | Engine::MariaDb => format!(
                "ALTER TABLE {} RENAME INDEX {} TO {}",
                qualified(schema, table)?,
                name(index)?,
                name(new_name)?
            ),
            Engine::Sqlite => return not_here("rename an index"),
        },
        SchemaChange::RenameSchema { schema, new_name } => match engine {
            Engine::PostgreSql => format!(
                "ALTER SCHEMA {} RENAME TO {}",
                name(schema)?,
                name(new_name)?
            ),
            _ => return not_here("rename a schema"),
        },
        SchemaChange::DropTable {
            schema,
            table,
            kind,
        } => {
            let word = match (engine, kind) {
                (Engine::Sqlite, TableKind::VirtualTable) => "TABLE",
                (_, kind) => object_word(*kind),
            };
            format!("DROP {word} {}", qualified(schema, table)?)
        }
        SchemaChange::DropColumn {
            schema,
            table,
            column,
        } => format!(
            "ALTER TABLE {} DROP COLUMN {}",
            qualified(schema, table)?,
            name(column)?
        ),
        SchemaChange::DropIndex {
            schema,
            table,
            index,
        } => {
            if is_mysql {
                format!(
                    "DROP INDEX {} ON {}",
                    name(index)?,
                    qualified(schema, table)?
                )
            } else {
                format!("DROP INDEX {}", qualified(schema, index)?)
            }
        }
        SchemaChange::DropSchema { schema } => match engine {
            Engine::PostgreSql => format!("DROP SCHEMA {}", name(schema)?),
            Engine::MySql | Engine::MariaDb => format!("DROP DATABASE {}", name(schema)?),
            Engine::Sqlite => return not_here("drop a schema"),
        },
        SchemaChange::TruncateTable { schema, table } => {
            let table = qualified(schema, table)?;
            if engine == Engine::Sqlite {
                format!("DELETE FROM {table}")
            } else {
                format!("TRUNCATE TABLE {table}")
            }
        }
        SchemaChange::SetColumnType {
            schema,
            table,
            column,
            type_name,
        } => format!(
            "{} TYPE {}",
            postgres_column(schema, table, column)?,
            typed(type_name, "Enter the type of the column.")?
        ),
        SchemaChange::SetColumnNullable {
            schema,
            table,
            column,
            is_nullable,
        } => format!(
            "{} {} NOT NULL",
            postgres_column(schema, table, column)?,
            if *is_nullable { "DROP" } else { "SET" }
        ),
        SchemaChange::SetColumnDefault {
            schema,
            table,
            column,
            default,
        } => {
            let column = postgres_column(schema, table, column)?;
            match default {
                Some(default) => format!(
                    "{column} SET DEFAULT {}",
                    typed(default, "Enter the default value.")?
                ),
                None => format!("{column} DROP DEFAULT"),
            }
        }
    };
    if split_statements(&text, engine).len() != 1 {
        return Err("This would be more than one statement. Remove the semicolon.".to_string());
    }
    Ok(text)
}

fn object_word(kind: TableKind) -> &'static str {
    match kind {
        TableKind::Table | TableKind::VirtualTable => "TABLE",
        TableKind::View => "VIEW",
        TableKind::MaterializedView => "MATERIALIZED VIEW",
        TableKind::ForeignTable => "FOREIGN TABLE",
    }
}

/// SQL that the user typed into one field.
fn typed<'a>(text: &'a str, missing: &str) -> Result<&'a str, String> {
    let text = text.trim();
    if text.is_empty() {
        Err(missing.to_string())
    } else {
        Ok(text)
    }
}

fn column_definition(engine: Engine, column: &NewColumn) -> Result<String, String> {
    if column.name.trim().is_empty() || column.name.contains('\0') {
        return Err("Enter the name of each column.".to_string());
    }
    let mut text = format!(
        "{} {}",
        engine.quote_identifier(&column.name),
        typed(&column.type_name, "Enter the type of each column.")?
    );
    if !column.is_nullable || column.is_primary_key {
        text.push_str(" NOT NULL");
    }
    if let Some(default) = column.default.as_deref().map(str::trim)
        && !default.is_empty()
    {
        text.push_str(&format!(" DEFAULT {default}"));
    }
    Ok(text)
}

/// The rows of a table or a view.
pub async fn row_count(connection: &Connection, schema: &str, table: &str) -> Result<u64> {
    let query = browse_statement(connection.engine(), Some(schema), table, false);
    count_rows(connection, &query).await
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForeignKey {
    pub name: String,
    pub schema: String,
    pub table: String,
    pub columns: Vec<String>,
    pub referenced_schema: String,
    pub referenced_table: String,
    pub referenced_columns: Vec<String>,
}

/// The foreign keys of a table and those of other tables that point at it.
pub async fn foreign_keys(
    connection: &Connection,
    schema: &str,
    table: &str,
) -> Result<Vec<ForeignKey>> {
    let sql = foreign_key_statement(connection.engine(), schema, Some(table));
    Ok(group_foreign_keys(&connection.fetch(sql).await?))
}

/// The foreign keys of all tables of a schema and those that point into it, with one question.
pub async fn schema_foreign_keys(connection: &Connection, schema: &str) -> Result<Vec<ForeignKey>> {
    let sql = foreign_key_statement(connection.engine(), schema, None);
    Ok(group_foreign_keys(&connection.fetch(sql).await?))
}

fn foreign_key_statement(engine: Engine, schema: &str, table: Option<&str>) -> String {
    let schema_literal = engine.string_literal(schema);
    let table_literal = table.map(|table| engine.string_literal(table));
    let either = |own: String, referenced: String| format!("({own} OR {referenced})");
    match engine {
        Engine::PostgreSql => format!(
            "SELECT c.conname, n.nspname, t.relname, a.attname, rn.nspname, rt.relname, ra.attname
            FROM pg_catalog.pg_constraint c
            JOIN pg_catalog.pg_class t ON t.oid = c.conrelid
            JOIN pg_catalog.pg_namespace n ON n.oid = t.relnamespace
            JOIN pg_catalog.pg_class rt ON rt.oid = c.confrelid
            JOIN pg_catalog.pg_namespace rn ON rn.oid = rt.relnamespace
            CROSS JOIN LATERAL pg_catalog.generate_series(
                1, pg_catalog.array_length(c.conkey, 1)) AS k(i)
            JOIN pg_catalog.pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = c.conkey[k.i]
            JOIN pg_catalog.pg_attribute ra
                ON ra.attrelid = c.confrelid AND ra.attnum = c.confkey[k.i]
            WHERE c.contype = 'f' AND {}
            ORDER BY n.nspname, t.relname, c.conname, k.i",
            match &table_literal {
                Some(table) => either(
                    format!("n.nspname = {schema_literal} AND t.relname = {table}"),
                    format!("rn.nspname = {schema_literal} AND rt.relname = {table}"),
                ),
                None => either(
                    format!("n.nspname = {schema_literal}"),
                    format!("rn.nspname = {schema_literal}"),
                ),
            }
        ),
        Engine::MySql | Engine::MariaDb => format!(
            "SELECT CONSTRAINT_NAME, TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME,
                REFERENCED_TABLE_SCHEMA, REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME
            FROM information_schema.KEY_COLUMN_USAGE
            WHERE REFERENCED_TABLE_NAME IS NOT NULL AND {}
            ORDER BY TABLE_SCHEMA, TABLE_NAME, CONSTRAINT_NAME, ORDINAL_POSITION",
            match &table_literal {
                Some(table) => either(
                    format!("TABLE_SCHEMA = {schema_literal} AND TABLE_NAME = {table}"),
                    format!(
                        "REFERENCED_TABLE_SCHEMA = {schema_literal} \
                        AND REFERENCED_TABLE_NAME = {table}"
                    ),
                ),
                None => either(
                    format!("TABLE_SCHEMA = {schema_literal}"),
                    format!("REFERENCED_TABLE_SCHEMA = {schema_literal}"),
                ),
            }
        ),
        // A foreign key of SQLite stays inside its schema.
        Engine::Sqlite => format!(
            "SELECT CAST(f.id AS TEXT), {schema_literal}, m.name, f.\"from\", {schema_literal},
                f.\"table\",
                coalesce(f.\"to\", (
                    SELECT p.name FROM pragma_table_info(f.\"table\", {schema_literal}) p
                    WHERE p.pk = f.seq + 1))
            FROM {}.sqlite_schema m, pragma_foreign_key_list(m.name, {schema_literal}) f
            WHERE m.type = 'table'{}
            ORDER BY m.name, f.id, f.seq",
            engine.quote_identifier(schema),
            match &table_literal {
                Some(table) => format!(
                    " AND (m.name = {table} COLLATE NOCASE \
                    OR f.\"table\" = {table} COLLATE NOCASE)"
                ),
                None => String::new(),
            }
        ),
    }
}

/// The columns of a new table for the rows of one with these columns, also on another engine.
/// Defaults stay behind, and a computed column becomes a plain one that holds the values.
pub fn copied_columns(from: Engine, to: Engine, columns: &[TableColumn]) -> Vec<NewColumn> {
    columns
        .iter()
        .map(|column| NewColumn {
            name: column.name.clone(),
            type_name: copied_type(from, to, &column.type_name, column.is_primary_key),
            is_nullable: column.is_nullable,
            is_primary_key: column.is_primary_key,
            default: None,
        })
        .collect()
}

/// Whether a type as a catalog writes it can stand in a statement as it is. SQLite keeps any text
/// that somebody declared, which could add another column or a condition.
fn is_one_type(type_name: &str) -> bool {
    let mut depth = 0_usize;
    let mut quotes = 0_usize;
    for character in type_name.chars() {
        match character {
            '\'' | '"' => quotes += 1,
            '(' | '[' => depth += 1,
            ')' | ']' => match depth.checked_sub(1) {
                Some(less) => depth = less,
                None => return false,
            },
            ',' if depth == 0 => return false,
            ',' | ' ' | '_' | '.' => {}
            character if character.is_alphanumeric() => {}
            _ => return false,
        }
    }
    let lowercase = type_name.to_ascii_lowercase();
    let adds_more = [" check", " references", " default", " primary", " unique"]
        .iter()
        .any(|word| lowercase.contains(word));
    depth == 0 && quotes.is_multiple_of(2) && !type_name.trim().is_empty() && !adds_more
}

/// The type of a column of a copy. The same kind of server keeps the type, and another one gets
/// the nearest of its own.
fn copied_type(from: Engine, to: Engine, type_name: &str, is_key: bool) -> String {
    let is_same = from == to || from.is_mysql_family() && to.is_mysql_family();
    if is_same && is_one_type(type_name) {
        return type_name.to_string();
    }
    let lowercase = type_name.to_ascii_lowercase();
    let base = lowercase
        .split(['(', '['])
        .next()
        .unwrap_or_default()
        .trim();
    // `(10,2)` of `decimal(10,2)`, when it is nothing but numbers.
    let size = lowercase
        .find('(')
        .zip(lowercase.find(')'))
        .and_then(|(start, end)| lowercase.get(start..=end))
        .filter(|size| {
            size.chars()
                .all(|character| character.is_ascii_digit() || "(), ".contains(character))
        });
    let is_postgres = to == Engine::PostgreSql;
    let is_mysql = to.is_mysql_family();
    let pick = |postgres: &str, mysql: &str, sqlite: &str| {
        if is_postgres {
            postgres.to_string()
        } else if is_mysql {
            mysql.to_string()
        } else {
            sqlite.to_string()
        }
    };
    let long_text = || {
        // A key of MySQL takes no text without a length.
        if is_mysql && is_key {
            "VARCHAR(255)".to_string()
        } else {
            pick("text", "LONGTEXT", "TEXT")
        }
    };
    if lowercase.ends_with("[]") {
        return long_text();
    }
    let first = base.split_whitespace().next().unwrap_or_default();
    match first {
        "bigint" | "bigserial" | "int8" if lowercase.contains("unsigned") => {
            pick("numeric(20)", "DECIMAL(20,0)", "NUMERIC")
        }
        "bigint" | "bigserial" | "int8" => pick("bigint", "BIGINT", "INTEGER"),
        "int" | "integer" | "int4" | "serial" | "mediumint" if lowercase.contains("unsigned") => {
            pick("bigint", "BIGINT", "INTEGER")
        }
        "int" | "integer" | "int4" | "serial" | "mediumint" | "year" => {
            pick("integer", "INTEGER", "INTEGER")
        }
        "smallint" | "int2" | "smallserial" | "tinyint" => pick("smallint", "SMALLINT", "INTEGER"),
        "numeric" | "decimal" => match size {
            Some(size) => pick(
                &format!("numeric{size}"),
                &format!("DECIMAL{size}"),
                "NUMERIC",
            ),
            None => pick("numeric", "DECIMAL(65,30)", "NUMERIC"),
        },
        "real" | "float" | "float4" | "float8" | "double" => {
            pick("double precision", "DOUBLE", "REAL")
        }
        "bool" | "boolean" => "BOOLEAN".to_string(),
        "date" => "DATE".to_string(),
        "time" => pick("time", "TIME(6)", "TIME"),
        "timestamptz" => pick("timestamp with time zone", "DATETIME(6)", "DATETIME"),
        "timestamp" if base.contains("with time zone") => {
            pick("timestamp with time zone", "DATETIME(6)", "DATETIME")
        }
        "timestamp" | "datetime" => pick("timestamp", "DATETIME(6)", "DATETIME"),
        "json" | "jsonb" => pick("jsonb", "JSON", "TEXT"),
        "uuid" => pick("uuid", "CHAR(36)", "TEXT"),
        "bytea" | "blob" | "tinyblob" | "mediumblob" | "longblob" | "binary" | "varbinary" => {
            if is_mysql && is_key {
                "VARBINARY(255)".to_string()
            } else {
                pick("bytea", "LONGBLOB", "BLOB")
            }
        }
        "char" | "character" | "varchar" => match size {
            Some(size) => {
                let word = if base == "char" || base == "character" {
                    "CHAR"
                } else {
                    "VARCHAR"
                };
                pick(&format!("{word}{size}"), &format!("{word}{size}"), "TEXT")
            }
            None => long_text(),
        },
        _ => long_text(),
    }
}

/// The value of a copy. `None` for a value that was cut, which would not be the same.
pub fn copied_value(
    from: Engine,
    to: Engine,
    type_name: &str,
    value: &CellValue,
) -> Option<NewValue> {
    Some(match value {
        CellValue::Null => NewValue::Null,
        CellValue::Binary(bytes) => NewValue::Binary(bytes.to_vec()),
        CellValue::Truncated { .. } => return None,
        CellValue::Text(text) | CellValue::Number(text) => {
            // PostgreSQL writes a boolean as a letter, which the others do not read.
            let is_letter = from == Engine::PostgreSql
                && to != Engine::PostgreSql
                && type_name.eq_ignore_ascii_case("boolean");
            NewValue::Text(match text.as_ref() {
                "t" if is_letter => "1".to_string(),
                "f" if is_letter => "0".to_string(),
                text => text.to_string(),
            })
        }
    })
}

fn group_foreign_keys(rows: &[TextRow]) -> Vec<ForeignKey> {
    let mut keys: Vec<ForeignKey> = Vec::new();
    for row in rows {
        let (name, schema, table) = (row.text(0), row.text(1), row.text(2));
        let is_new = keys
            .last()
            .is_none_or(|key| key.name != name || key.schema != schema || key.table != table);
        if is_new {
            keys.push(ForeignKey {
                name,
                schema,
                table,
                columns: Vec::new(),
                referenced_schema: row.text(4),
                referenced_table: row.text(5),
                referenced_columns: Vec::new(),
            });
        }
        if let Some(key) = keys.last_mut() {
            key.columns.push(row.text(3));
            key.referenced_columns.push(row.text(6));
        }
    }
    keys
}

/// The condition that finds the rows whose `columns` hold these values. `None` when one of them
/// is NULL, which points nowhere.
pub fn related_condition(
    engine: Engine,
    columns: &[String],
    values: &[(CellValue, bool)],
) -> Option<String> {
    if columns.len() != values.len() || values.iter().any(|(value, _)| value.is_null()) {
        return None;
    }
    let conditions = columns
        .iter()
        .zip(values)
        .map(|(column, (value, is_numeric))| {
            crate::browse::condition(
                engine,
                column,
                crate::browse::Comparison::Equals,
                value,
                *is_numeric,
            )
        })
        .collect::<Option<Vec<_>>>()?;
    Some(conditions.join(" AND "))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOSTILE: &str = "a\"`]'; DROP TABLE t; --";

    fn column(name: &str) -> NewColumn {
        NewColumn {
            name: name.to_string(),
            type_name: "int".to_string(),
            is_nullable: true,
            is_primary_key: false,
            default: None,
        }
    }

    fn changes(name: &str) -> Vec<SchemaChange> {
        let text = || name.to_string();
        vec![
            SchemaChange::CreateTable {
                schema: text(),
                name: text(),
                columns: vec![NewColumn {
                    is_primary_key: true,
                    ..column(name)
                }],
            },
            SchemaChange::AddColumn {
                schema: text(),
                table: text(),
                column: column(name),
            },
            SchemaChange::CreateIndex {
                schema: text(),
                table: text(),
                name: text(),
                columns: vec![text()],
                is_unique: true,
            },
            SchemaChange::CreateSchema { name: text() },
            SchemaChange::RenameTable {
                schema: text(),
                table: text(),
                new_name: text(),
                kind: TableKind::Table,
            },
            SchemaChange::RenameColumn {
                schema: text(),
                table: text(),
                column: text(),
                new_name: text(),
            },
            SchemaChange::RenameIndex {
                schema: text(),
                table: text(),
                index: text(),
                new_name: text(),
            },
            SchemaChange::RenameSchema {
                schema: text(),
                new_name: text(),
            },
            SchemaChange::DropTable {
                schema: text(),
                table: text(),
                kind: TableKind::View,
            },
            SchemaChange::DropColumn {
                schema: text(),
                table: text(),
                column: text(),
            },
            SchemaChange::DropIndex {
                schema: text(),
                table: text(),
                index: text(),
            },
            SchemaChange::DropSchema { schema: text() },
            SchemaChange::TruncateTable {
                schema: text(),
                table: text(),
            },
            SchemaChange::SetColumnNullable {
                schema: text(),
                table: text(),
                column: text(),
                is_nullable: false,
            },
        ]
    }

    #[test]
    fn a_hostile_name_never_makes_a_second_statement() {
        for engine in Engine::ALL {
            for change in changes(HOSTILE) {
                // What an engine cannot do is refused with a sentence.
                if let Ok(text) = statement(engine, &change) {
                    assert_eq!(
                        split_statements(&text, engine).len(),
                        1,
                        "{engine:?}: {text}"
                    );
                    assert!(text.contains(&engine.quote_identifier(HOSTILE)), "{text}");
                }
            }
        }
    }

    #[test]
    fn the_words_of_each_engine() {
        let drop = SchemaChange::DropIndex {
            schema: "s".into(),
            table: "t".into(),
            index: "i".into(),
        };
        assert_eq!(
            statement(Engine::MySql, &drop).as_deref(),
            Ok("DROP INDEX `i` ON `s`.`t`")
        );
        assert_eq!(
            statement(Engine::PostgreSql, &drop).as_deref(),
            Ok("DROP INDEX \"s\".\"i\"")
        );
        let truncate = SchemaChange::TruncateTable {
            schema: "main".into(),
            table: "t".into(),
        };
        assert_eq!(
            statement(Engine::Sqlite, &truncate).as_deref(),
            Ok("DELETE FROM \"main\".\"t\"")
        );
        let create = SchemaChange::CreateTable {
            schema: "s".into(),
            name: "t".into(),
            columns: vec![NewColumn {
                is_primary_key: true,
                ..column("id")
            }],
        };
        assert_eq!(
            statement(Engine::MariaDb, &create).as_deref(),
            Ok("CREATE TABLE `s`.`t` (\n    `id` int NOT NULL,\n    PRIMARY KEY (`id`)\n)")
        );
    }

    #[test]
    fn a_typed_part_cannot_add_a_statement() {
        let change = SchemaChange::AddColumn {
            schema: "s".into(),
            table: "t".into(),
            column: NewColumn {
                type_name: "int; DROP TABLE t".into(),
                ..column("a")
            },
        };
        assert!(statement(Engine::PostgreSql, &change).is_err());
        assert!(
            statement(
                Engine::Sqlite,
                &SchemaChange::CreateSchema { name: "x".into() }
            )
            .is_err()
        );
    }

    #[test]
    fn a_copy_keeps_the_types_or_takes_the_nearest_ones() {
        let source = |type_name: &str, is_primary_key: bool| TableColumn {
            name: "a".to_string(),
            type_name: type_name.to_string(),
            is_nullable: false,
            default: Some("nextval('a')".to_string()),
            comment: None,
            is_primary_key,
            is_generated: false,
        };
        let kind = |from, to, type_name: &str, is_key| {
            copied_columns(from, to, &[source(type_name, is_key)])
                .into_iter()
                .map(|column| {
                    assert_eq!(column.default, None);
                    column.type_name
                })
                .collect::<String>()
        };
        use Engine::{MariaDb, MySql, PostgreSql, Sqlite};
        assert_eq!(
            kind(PostgreSql, PostgreSql, "character varying(20)", false),
            "character varying(20)"
        );
        assert_eq!(
            kind(MySql, MariaDb, "enum('a','b')", false),
            "enum('a','b')"
        );
        assert_eq!(
            kind(PostgreSql, MySql, "character varying(20)", false),
            "VARCHAR(20)"
        );
        assert_eq!(kind(Sqlite, PostgreSql, "INTEGER", true), "integer");
        assert_eq!(kind(PostgreSql, MySql, "text", true), "VARCHAR(255)");
        assert_eq!(
            kind(MySql, PostgreSql, "decimal(10,2)", false),
            "numeric(10,2)"
        );
        // A declared type of SQLite can be any text.
        assert_eq!(kind(Sqlite, Sqlite, "int, b text", false), "TEXT");
        assert_eq!(kind(Sqlite, Sqlite, "int CHECK (a > 0)", false), "INTEGER");
        assert_eq!(
            copied_value(PostgreSql, Sqlite, "boolean", &CellValue::text("t")),
            Some(NewValue::Text("1".to_string()))
        );
    }

    #[test]
    fn related_rows_need_every_value() {
        let columns = vec!["a".to_string(), "b".to_string()];
        let values = [
            (CellValue::text("1"), true),
            (CellValue::text("x'y"), false),
        ];
        assert_eq!(
            related_condition(Engine::Sqlite, &columns, &values).as_deref(),
            Some("\"a\" = 1 AND \"b\" = 'x''y'")
        );
        let values = [(CellValue::Null, true), (CellValue::text("x"), false)];
        assert_eq!(related_condition(Engine::Sqlite, &columns, &values), None);
    }
}
