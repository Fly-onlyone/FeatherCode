//! The statements that change the objects of a database. Names are quoted here; types, default
//! values and the query of a view are SQL that the user typed, and the user sees the whole
//! statement before it runs.

use crate::{
    CellValue, Connection, Engine, browse::count_rows, browse_statement, connection::TextRow,
    error::Result, schema::TableKind, split_statements,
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
    let engine = connection.engine();
    let schema_literal = engine.string_literal(schema);
    let table_literal = engine.string_literal(table);
    let sql = match engine {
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
            WHERE c.contype = 'f' AND (
                n.nspname = {schema_literal} AND t.relname = {table_literal}
                OR rn.nspname = {schema_literal} AND rt.relname = {table_literal})
            ORDER BY n.nspname, t.relname, c.conname, k.i"
        ),
        Engine::MySql | Engine::MariaDb => format!(
            "SELECT CONSTRAINT_NAME, TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME,
                REFERENCED_TABLE_SCHEMA, REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME
            FROM information_schema.KEY_COLUMN_USAGE
            WHERE REFERENCED_TABLE_NAME IS NOT NULL AND (
                TABLE_SCHEMA = {schema_literal} AND TABLE_NAME = {table_literal}
                OR REFERENCED_TABLE_SCHEMA = {schema_literal}
                    AND REFERENCED_TABLE_NAME = {table_literal})
            ORDER BY TABLE_SCHEMA, TABLE_NAME, CONSTRAINT_NAME, ORDINAL_POSITION"
        ),
        // A foreign key of SQLite stays inside its schema.
        Engine::Sqlite => format!(
            "SELECT CAST(f.id AS TEXT), {schema_literal}, m.name, f.\"from\", {schema_literal},
                f.\"table\",
                coalesce(f.\"to\", (
                    SELECT p.name FROM pragma_table_info(f.\"table\", {schema_literal}) p
                    WHERE p.pk = f.seq + 1))
            FROM {}.sqlite_schema m, pragma_foreign_key_list(m.name, {schema_literal}) f
            WHERE m.type = 'table' AND (
                m.name = {table_literal} COLLATE NOCASE
                OR f.\"table\" = {table_literal} COLLATE NOCASE)
            ORDER BY m.name, f.id, f.seq",
            engine.quote_identifier(schema)
        ),
    };
    Ok(group_foreign_keys(&connection.fetch(sql).await?))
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
