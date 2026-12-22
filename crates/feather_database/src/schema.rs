//! The objects of a database, read level by level when somebody opens a node of the tree, and kept
//! for the completion.

use crate::{
    Connection, DatabaseError, Engine, ErrorKind, StatementKind, classify, connection::TextRow,
    error::Result,
};
use parking_lot::Mutex;
use std::sync::Arc;

/// What is known so far. A level that nobody asked for yet is `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaSnapshot {
    pub engine: Engine,
    /// Where a name without a schema is looked up.
    pub default_schema: Option<String>,
    pub schemas: Option<Vec<Arc<Schema>>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schema {
    pub name: String,
    /// Belongs to the database system.
    pub is_system: bool,
    pub objects: Option<Arc<SchemaObjects>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SchemaObjects {
    pub tables: Vec<Arc<Table>>,
    pub routines: Vec<Routine>,
    pub sequences: Vec<String>,
    /// PostgreSQL's enums, with their values.
    pub enums: Vec<(String, Vec<String>)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    pub name: String,
    pub kind: TableKind,
    pub comment: Option<String>,
    pub columns: Option<Vec<TableColumn>>,
    pub details: Option<TableDetails>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableKind {
    Table,
    View,
    MaterializedView,
    ForeignTable,
    VirtualTable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableColumn {
    pub name: String,
    pub type_name: String,
    pub is_nullable: bool,
    pub default: Option<String>,
    pub comment: Option<String>,
    pub is_primary_key: bool,
    pub is_generated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableDetails {
    pub constraints: Vec<Constraint>,
    pub indexes: Vec<Index>,
    pub triggers: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Constraint {
    pub name: String,
    pub kind: ConstraintKind,
    /// `FOREIGN KEY (a) REFERENCES b (c)`
    pub definition: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConstraintKind {
    PrimaryKey,
    Unique,
    ForeignKey,
    Check,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Index {
    pub name: String,
    pub is_unique: bool,
    /// The columns and expressions, or the whole definition.
    pub definition: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Routine {
    pub name: String,
    pub kind: RoutineKind,
    /// The arguments as the database writes them, which tells overloaded functions apart.
    pub arguments: String,
    pub returns: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoutineKind {
    Function,
    Procedure,
    Aggregate,
    Window,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaObject {
    Table(String),
    Routine {
        name: String,
        kind: RoutineKind,
        arguments: String,
    },
}

/// The schema of one data source. Loading takes a connection, so that the caller decides which one
/// waits: use one of its own, not the one of a console with an open transaction.
pub struct SchemaCache {
    state: Mutex<CacheState>,
}

struct CacheState {
    snapshot: Arc<SchemaSnapshot>,
    is_stale: bool,
}

impl SchemaSnapshot {
    pub fn new(engine: Engine) -> Self {
        Self {
            engine,
            default_schema: None,
            schemas: None,
        }
    }

    pub fn schema(&self, name: &str) -> Option<&Arc<Schema>> {
        let schemas = self.schemas.as_ref()?;
        schemas
            .iter()
            .find(|schema| schema.name == name)
            .or_else(|| {
                schemas
                    .iter()
                    .find(|schema| schema.name.eq_ignore_ascii_case(name))
            })
    }

    /// Without a schema, the default one comes first and then the others that are loaded.
    pub fn table(&self, schema: Option<&str>, name: &str) -> Option<(&Schema, &Arc<Table>)> {
        let find = |schema: &Schema| -> Option<usize> {
            let tables = &schema.objects.as_ref()?.tables;
            tables
                .iter()
                .position(|table| table.name == name)
                .or_else(|| {
                    tables
                        .iter()
                        .position(|table| table.name.eq_ignore_ascii_case(name))
                })
        };
        let schemas: Vec<&Arc<Schema>> = match schema {
            Some(schema) => self.schema(schema).into_iter().collect(),
            None => {
                let first = self
                    .default_schema
                    .as_deref()
                    .and_then(|name| self.schema(name));
                first
                    .into_iter()
                    .chain(self.schemas.iter().flatten())
                    .collect()
            }
        };
        schemas.into_iter().find_map(|schema| {
            let table = schema
                .objects
                .as_ref()?
                .tables
                .get(find(schema.as_ref())?)?;
            Some((schema.as_ref(), table))
        })
    }

    fn update_schema(&mut self, name: &str, change: impl FnOnce(&mut Schema)) {
        if let Some(schema) = self
            .schemas
            .iter_mut()
            .flatten()
            .find(|schema| schema.name == name)
        {
            change(Arc::make_mut(schema));
        }
    }
}

impl SchemaCache {
    pub fn new(engine: Engine) -> Self {
        Self {
            state: Mutex::new(CacheState {
                snapshot: Arc::new(SchemaSnapshot::new(engine)),
                is_stale: false,
            }),
        }
    }

    pub fn snapshot(&self) -> Arc<SchemaSnapshot> {
        self.state.lock().snapshot.clone()
    }

    /// Whether a statement has changed the schema since it was read.
    pub fn is_stale(&self) -> bool {
        self.state.lock().is_stale
    }

    /// Call this after a statement ran. Returns whether [`Self::refresh`] is due.
    pub fn note_statement(&self, statement: &str) -> bool {
        let mut state = self.state.lock();
        let kind = classify(statement, state.snapshot.engine).kind;
        // SELECT INTO makes a table on PostgreSQL.
        let changes_schema = kind == StatementKind::Schema
            || kind == StatementKind::Write
                && statement
                    .trim_start()
                    .get(..6)
                    .is_some_and(|word| word.eq_ignore_ascii_case("SELECT"));
        state.is_stale |= changes_schema;
        state.is_stale
    }

    fn update(&self, change: impl FnOnce(&mut SchemaSnapshot)) {
        let mut state = self.state.lock();
        change(Arc::make_mut(&mut state.snapshot));
    }

    /// The first level: the names of the schemas. Keeps what is known about those that still exist.
    pub async fn load_schemas(&self, connection: &Connection) -> Result<()> {
        let schemas = read_schemas(connection).await?;
        let default_schema = connection.server().default_schema.clone();
        self.update(|snapshot| {
            let known = snapshot.schemas.take().unwrap_or_default();
            snapshot.engine = connection.engine();
            snapshot.default_schema = default_schema;
            snapshot.schemas = Some(
                schemas
                    .into_iter()
                    .map(|schema| {
                        known
                            .iter()
                            .find(|known| known.name == schema.name)
                            .cloned()
                            .unwrap_or_else(|| Arc::new(schema))
                    })
                    .collect(),
            );
        });
        Ok(())
    }

    /// The second level: the tables, views, routines and types of one schema, without the columns.
    pub async fn load_objects(&self, connection: &Connection, schema: &str) -> Result<()> {
        let mut objects = read_objects(connection, schema).await?;
        self.update(|snapshot| {
            snapshot.update_schema(schema, |schema| {
                if let Some(known) = &schema.objects {
                    for table in &mut objects.tables {
                        let known = known
                            .tables
                            .iter()
                            .find(|known| known.name == table.name && known.kind == table.kind);
                        if let Some(known) = known {
                            let table = Arc::make_mut(table);
                            table.columns = known.columns.clone();
                            table.details = known.details.clone();
                        }
                    }
                }
                schema.objects = Some(Arc::new(objects));
            });
        });
        Ok(())
    }

    /// The columns of every table of a schema, with one question. For the completion.
    pub async fn load_columns(&self, connection: &Connection, schema: &str) -> Result<()> {
        let columns = read_columns(connection, schema, None).await?;
        self.update(|snapshot| {
            snapshot.update_schema(schema, |schema| {
                let Some(objects) = &mut schema.objects else {
                    return;
                };
                let mut columns = columns;
                for table in &mut Arc::make_mut(objects).tables {
                    let own = columns
                        .iter()
                        .position(|(name, _)| *name == table.name)
                        .map(|index| columns.swap_remove(index).1);
                    Arc::make_mut(table).columns = Some(own.unwrap_or_default());
                }
            });
        });
        Ok(())
    }

    /// The third level: the columns, keys, indexes and triggers of one table.
    pub async fn load_table(
        &self,
        connection: &Connection,
        schema: &str,
        table: &str,
    ) -> Result<()> {
        let columns = read_columns(connection, schema, Some(table))
            .await?
            .into_iter()
            .next()
            .map(|(_, columns)| columns)
            .unwrap_or_default();
        let details = read_details(connection, schema, table).await?;
        self.update(|snapshot| {
            snapshot.update_schema(schema, |schema| {
                let Some(objects) = &mut schema.objects else {
                    return;
                };
                if let Some(table) = Arc::make_mut(objects)
                    .tables
                    .iter_mut()
                    .find(|known| known.name == table)
                {
                    let table = Arc::make_mut(table);
                    table.columns = Some(columns);
                    table.details = Some(details);
                }
            });
        });
        Ok(())
    }

    /// Reads again what was read before, and nothing else.
    pub async fn refresh(&self, connection: &Connection) -> Result<()> {
        self.state.lock().is_stale = false;
        let result = self.reload(connection).await;
        if result.is_err() {
            self.state.lock().is_stale = true;
        }
        result
    }

    async fn reload(&self, connection: &Connection) -> Result<()> {
        let before = self.snapshot();
        let Some(schemas) = &before.schemas else {
            return Ok(());
        };
        self.load_schemas(connection).await?;
        for schema in schemas {
            let Some(objects) = &schema.objects else {
                continue;
            };
            if self.snapshot().schema(&schema.name).is_none() {
                continue;
            }
            self.load_objects(connection, &schema.name).await?;
            if objects.tables.iter().any(|table| table.columns.is_some()) {
                self.load_columns(connection, &schema.name).await?;
            }
            for table in &objects.tables {
                let still_exists = self
                    .snapshot()
                    .table(Some(&schema.name), &table.name)
                    .is_some();
                if table.details.is_some() && still_exists {
                    self.load_table(connection, &schema.name, &table.name)
                        .await?;
                }
            }
        }
        Ok(())
    }
}

/// The SQL that makes an object. For a table of PostgreSQL, which has no such function, Feather
/// puts it together from the catalog.
pub async fn definition(
    connection: &Connection,
    schema: &str,
    object: &SchemaObject,
) -> Result<String> {
    let engine = connection.engine();
    let missing = || {
        DatabaseError::new(
            ErrorKind::Statement,
            "The database does not show the definition of this object. It may be gone, or you may not have the right to see it.",
        )
    };
    let text = match (engine, object) {
        (Engine::PostgreSql, SchemaObject::Table(table)) => {
            return postgres_table_definition(connection, schema, table).await;
        }
        (
            Engine::PostgreSql,
            SchemaObject::Routine {
                name, arguments, ..
            },
        ) => first_text(
            connection
                .fetch(format!(
                    "SELECT pg_catalog.pg_get_functiondef(p.oid)
                    FROM pg_catalog.pg_proc p
                    JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
                    WHERE n.nspname = {} AND p.proname = {}
                        AND pg_catalog.pg_get_function_identity_arguments(p.oid) = {}",
                    engine.string_literal(schema),
                    engine.string_literal(name),
                    engine.string_literal(arguments),
                ))
                .await?,
            0,
        ),
        (Engine::MySql | Engine::MariaDb, SchemaObject::Table(table)) => first_text(
            connection
                .fetch(format!(
                    "SHOW CREATE TABLE {}",
                    engine.table_name(Some(schema), table)
                ))
                .await?,
            1,
        ),
        (Engine::MySql | Engine::MariaDb, SchemaObject::Routine { name, kind, .. }) => {
            let kind = match kind {
                RoutineKind::Procedure => "PROCEDURE",
                RoutineKind::Function | RoutineKind::Aggregate | RoutineKind::Window => "FUNCTION",
            };
            first_text(
                connection
                    .fetch(format!(
                        "SHOW CREATE {kind} {}",
                        engine.table_name(Some(schema), name)
                    ))
                    .await?,
                2,
            )
        }
        (Engine::Sqlite, SchemaObject::Table(table)) => first_text(
            connection
                .fetch(format!(
                    "SELECT sql FROM {}.sqlite_schema WHERE name = {} AND type IN ('table', 'view')",
                    engine.quote_identifier(schema),
                    engine.string_literal(table)
                ))
                .await?,
            0,
        ),
        (Engine::Sqlite, SchemaObject::Routine { .. }) => None,
    };
    text.ok_or_else(missing)
}

fn first_text(rows: Vec<TextRow>, index: usize) -> Option<String> {
    rows.first()?.optional(index)
}

async fn postgres_table_definition(
    connection: &Connection,
    schema: &str,
    table: &str,
) -> Result<String> {
    let engine = Engine::PostgreSql;
    let name = engine.table_name(Some(schema), table);
    let kind = connection
        .fetch(format!(
            "SELECT c.relkind::text, pg_catalog.pg_get_viewdef(c.oid, true)
            FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
            WHERE n.nspname = {} AND c.relname = {} AND c.relkind IN ('r', 'p', 'v', 'm', 'f')",
            engine.string_literal(schema),
            engine.string_literal(table)
        ))
        .await?;
    let Some(row) = kind.first() else {
        return Err(DatabaseError::new(
            ErrorKind::Statement,
            format!("There is no table {name} any more."),
        ));
    };
    match row.text(0).as_str() {
        "v" => return Ok(format!("CREATE VIEW {name} AS\n{}", row.text(1))),
        "m" => {
            return Ok(format!(
                "CREATE MATERIALIZED VIEW {name} AS\n{}",
                row.text(1)
            ));
        }
        _ => {}
    }
    let columns = read_columns(connection, schema, Some(table))
        .await?
        .into_iter()
        .next()
        .map(|(_, columns)| columns)
        .unwrap_or_default();
    let details = read_details(connection, schema, table).await?;
    let mut lines: Vec<String> = columns
        .iter()
        .map(|column| {
            let mut line = format!(
                "    {} {}",
                engine.identifier(&column.name),
                column.type_name
            );
            if let Some(default) = &column.default {
                line.push_str(&if column.is_generated {
                    format!(" GENERATED ALWAYS AS ({default}) STORED")
                } else {
                    format!(" DEFAULT {default}")
                });
            }
            if !column.is_nullable {
                line.push_str(" NOT NULL");
            }
            line
        })
        .collect();
    lines.extend(details.constraints.iter().map(|constraint| {
        format!(
            "    CONSTRAINT {} {}",
            engine.identifier(&constraint.name),
            constraint.definition
        )
    }));
    let mut text = format!("CREATE TABLE {name} (\n{}\n);", lines.join(",\n"));
    let constraint_names: Vec<&str> = details
        .constraints
        .iter()
        .map(|constraint| constraint.name.as_str())
        .collect();
    // The index of a key comes with its constraint.
    for index in &details.indexes {
        if !constraint_names.contains(&index.name.as_str()) {
            text.push_str(&format!("\n\n{};", index.definition));
        }
    }
    Ok(text)
}

async fn read_schemas(connection: &Connection) -> Result<Vec<Schema>> {
    let sql = match connection.engine() {
        Engine::PostgreSql => {
            "SELECT nspname, nspname LIKE 'pg\\_%' OR nspname = 'information_schema'
            FROM pg_catalog.pg_namespace
            WHERE nspname NOT LIKE 'pg\\_toast%' AND nspname NOT LIKE 'pg\\_temp\\_%'
                AND pg_catalog.has_schema_privilege(oid, 'USAGE')
            ORDER BY 2, 1"
        }
        Engine::MySql | Engine::MariaDb => {
            "SELECT SCHEMA_NAME,
                SCHEMA_NAME IN ('information_schema', 'mysql', 'performance_schema', 'sys')
            FROM information_schema.SCHEMATA ORDER BY 2, 1"
        }
        Engine::Sqlite => "SELECT name, 0 FROM pragma_database_list ORDER BY seq",
    };
    Ok(connection
        .fetch(sql)
        .await?
        .iter()
        .map(|row| Schema {
            name: row.text(0),
            is_system: row.flag(1),
            objects: None,
        })
        .collect())
}

async fn read_objects(connection: &Connection, schema: &str) -> Result<SchemaObjects> {
    let engine = connection.engine();
    let schema_literal = engine.string_literal(schema);
    let table = |row: &TextRow, kind: TableKind| {
        Arc::new(Table {
            name: row.text(0),
            kind,
            comment: row.optional(2).filter(|comment| !comment.is_empty()),
            columns: None,
            details: None,
        })
    };
    let mut objects = SchemaObjects::default();
    match engine {
        Engine::PostgreSql => {
            let rows = connection
                .fetch(format!(
                    "SELECT c.relname, c.relkind::text,
                        pg_catalog.obj_description(c.oid, 'pg_class')
                    FROM pg_catalog.pg_class c
                    JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                    WHERE n.nspname = {schema_literal}
                        AND c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S')
                    ORDER BY c.relname"
                ))
                .await?;
            for row in &rows {
                let kind = match row.text(1).as_str() {
                    "S" => {
                        objects.sequences.push(row.text(0));
                        continue;
                    }
                    "v" => TableKind::View,
                    "m" => TableKind::MaterializedView,
                    "f" => TableKind::ForeignTable,
                    _ => TableKind::Table,
                };
                objects.tables.push(table(row, kind));
            }
            // `prokind` came with version 11, and with it the procedures.
            let kind = if connection.server().version_number >= 110_000 {
                "p.prokind::text"
            } else {
                "CASE WHEN p.proisagg THEN 'a' WHEN p.proiswindow THEN 'w' ELSE 'f' END"
            };
            objects.routines = connection
                .fetch(format!(
                    "SELECT p.proname, {kind},
                        pg_catalog.pg_get_function_identity_arguments(p.oid),
                        pg_catalog.pg_get_function_result(p.oid)
                    FROM pg_catalog.pg_proc p
                    JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
                    WHERE n.nspname = {schema_literal}
                    ORDER BY 1, 3"
                ))
                .await?
                .iter()
                .map(|row| Routine {
                    name: row.text(0),
                    kind: match row.text(1).as_str() {
                        "p" => RoutineKind::Procedure,
                        "a" => RoutineKind::Aggregate,
                        "w" => RoutineKind::Window,
                        _ => RoutineKind::Function,
                    },
                    arguments: row.text(2),
                    returns: row.optional(3),
                })
                .collect();
            let labels = connection
                .fetch(format!(
                    "SELECT t.typname, e.enumlabel
                    FROM pg_catalog.pg_enum e
                    JOIN pg_catalog.pg_type t ON t.oid = e.enumtypid
                    JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace
                    WHERE n.nspname = {schema_literal}
                    ORDER BY t.typname, e.enumsortorder"
                ))
                .await?;
            for row in &labels {
                push_grouped(&mut objects.enums, row.text(0), row.text(1));
            }
        }
        Engine::MySql | Engine::MariaDb => {
            let rows = connection
                .fetch(format!(
                    "SELECT TABLE_NAME, TABLE_TYPE, TABLE_COMMENT
                    FROM information_schema.TABLES
                    WHERE TABLE_SCHEMA = {schema_literal} ORDER BY TABLE_NAME"
                ))
                .await?;
            for row in &rows {
                let kind = match row.text(1).as_str() {
                    // MariaDB lists its sequences among the tables.
                    "SEQUENCE" => {
                        objects.sequences.push(row.text(0));
                        continue;
                    }
                    kind if kind.contains("VIEW") => TableKind::View,
                    _ => TableKind::Table,
                };
                objects.tables.push(table(row, kind));
            }
            let parameters = connection
                .fetch(format!(
                    "SELECT SPECIFIC_NAME, ROUTINE_TYPE, PARAMETER_MODE, PARAMETER_NAME,
                        DTD_IDENTIFIER
                    FROM information_schema.PARAMETERS
                    WHERE SPECIFIC_SCHEMA = {schema_literal} AND ORDINAL_POSITION > 0
                    ORDER BY SPECIFIC_NAME, ROUTINE_TYPE, ORDINAL_POSITION"
                ))
                .await?;
            objects.routines = connection
                .fetch(format!(
                    "SELECT ROUTINE_NAME, ROUTINE_TYPE, DTD_IDENTIFIER
                    FROM information_schema.ROUTINES
                    WHERE ROUTINE_SCHEMA = {schema_literal} ORDER BY ROUTINE_NAME, ROUTINE_TYPE"
                ))
                .await?
                .iter()
                .map(|routine| {
                    let arguments: Vec<String> = parameters
                        .iter()
                        .filter(|row| {
                            row.text(0) == routine.text(0) && row.text(1) == routine.text(1)
                        })
                        .map(|row| {
                            [row.optional(2), row.optional(3), row.optional(4)]
                                .into_iter()
                                .flatten()
                                .filter(|part| part != "IN")
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .collect();
                    Routine {
                        name: routine.text(0),
                        kind: if routine.text(1) == "PROCEDURE" {
                            RoutineKind::Procedure
                        } else {
                            RoutineKind::Function
                        },
                        arguments: arguments.join(", "),
                        returns: routine.optional(2),
                    }
                })
                .collect();
        }
        Engine::Sqlite => {
            let rows = connection
                .fetch(format!(
                    "SELECT name, type, NULL FROM pragma_table_list
                    WHERE schema = {schema_literal} AND type <> 'shadow'
                        AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
                    ORDER BY name"
                ))
                .await?;
            for row in &rows {
                let kind = match row.text(1).as_str() {
                    "view" => TableKind::View,
                    "virtual" => TableKind::VirtualTable,
                    _ => TableKind::Table,
                };
                objects.tables.push(table(row, kind));
            }
        }
    }
    Ok(objects)
}

/// Columns by table, for one table or for all of a schema.
async fn read_columns(
    connection: &Connection,
    schema: &str,
    table: Option<&str>,
) -> Result<Vec<(String, Vec<TableColumn>)>> {
    let engine = connection.engine();
    let schema_literal = engine.string_literal(schema);
    let table_condition = |column: &str| match table {
        Some(table) => format!("AND {column} = {}", engine.string_literal(table)),
        None => String::new(),
    };
    let sql = match engine {
        Engine::PostgreSql => format!(
            "SELECT c.relname, a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod),
                NOT a.attnotnull, pg_catalog.pg_get_expr(d.adbin, d.adrelid),
                pg_catalog.col_description(c.oid, a.attnum),
                EXISTS (
                    SELECT 1 FROM pg_catalog.pg_constraint k
                    WHERE k.conrelid = c.oid AND k.contype = 'p' AND a.attnum = ANY (k.conkey)
                ),
                {}
            FROM pg_catalog.pg_class c
            JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
            JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid
            LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = c.oid AND d.adnum = a.attnum
            WHERE n.nspname = {schema_literal} AND c.relkind IN ('r', 'p', 'v', 'm', 'f')
                AND a.attnum > 0 AND NOT a.attisdropped {}
            ORDER BY c.relname, a.attnum",
            if connection.server().version_number >= 120_000 {
                "a.attgenerated <> ''"
            } else {
                "false"
            },
            table_condition("c.relname")
        ),
        Engine::MySql | Engine::MariaDb => format!(
            "SELECT TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT,
                COLUMN_COMMENT, COLUMN_KEY = 'PRI',
                EXTRA LIKE '%VIRTUAL%' OR EXTRA LIKE '%STORED%' OR EXTRA LIKE '%PERSISTENT%'
            FROM information_schema.COLUMNS
            WHERE TABLE_SCHEMA = {schema_literal} {}
            ORDER BY TABLE_NAME, ORDINAL_POSITION",
            table_condition("TABLE_NAME")
        ),
        Engine::Sqlite => format!(
            "SELECT t.name, c.name, c.type, NOT c.\"notnull\" AND NOT c.pk, c.dflt_value, NULL,
                c.pk > 0, c.hidden > 1
            FROM pragma_table_list t, pragma_table_xinfo(t.name, t.schema) c
            WHERE t.schema = {schema_literal} AND t.type <> 'shadow' AND c.hidden <> 1 {}
            ORDER BY t.name, c.cid",
            table_condition("t.name")
        ),
    };
    let mut tables = Vec::new();
    for row in connection.fetch(sql).await? {
        push_grouped(
            &mut tables,
            row.text(0),
            TableColumn {
                name: row.text(1),
                type_name: row.text(2),
                is_nullable: row.flag(3),
                default: row.optional(4),
                comment: row.optional(5).filter(|comment| !comment.is_empty()),
                is_primary_key: row.flag(6),
                is_generated: row.flag(7),
            },
        );
    }
    Ok(tables)
}

async fn read_details(connection: &Connection, schema: &str, table: &str) -> Result<TableDetails> {
    let engine = connection.engine();
    let schema_literal = engine.string_literal(schema);
    let table_literal = engine.string_literal(table);
    match engine {
        Engine::PostgreSql => postgres_details(connection, &schema_literal, &table_literal).await,
        Engine::MySql | Engine::MariaDb => {
            mysql_details(connection, &schema_literal, &table_literal).await
        }
        Engine::Sqlite => sqlite_details(connection, schema, table).await,
    }
}

async fn postgres_details(
    connection: &Connection,
    schema: &str,
    table: &str,
) -> Result<TableDetails> {
    let from_table = |column: &str| {
        format!(
            "JOIN pg_catalog.pg_class c ON c.oid = x.{column}
            JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
            WHERE n.nspname = {schema} AND c.relname = {table}"
        )
    };
    let constraints = connection
        .fetch(format!(
            "SELECT x.conname, x.contype::text, pg_catalog.pg_get_constraintdef(x.oid, true)
            FROM pg_catalog.pg_constraint x {}
            ORDER BY x.contype <> 'p', x.conname",
            from_table("conrelid")
        ))
        .await?;
    let indexes = connection
        .fetch(format!(
            "SELECT i.relname, x.indisunique, pg_catalog.pg_get_indexdef(x.indexrelid)
            FROM pg_catalog.pg_index x
            JOIN pg_catalog.pg_class i ON i.oid = x.indexrelid {}
            ORDER BY i.relname",
            from_table("indrelid")
        ))
        .await?;
    let triggers = connection
        .fetch(format!(
            "SELECT x.tgname FROM pg_catalog.pg_trigger x {} AND NOT x.tgisinternal
            ORDER BY x.tgname",
            from_table("tgrelid")
        ))
        .await?;
    Ok(TableDetails {
        constraints: constraints
            .iter()
            // Version 18 lists NOT NULL as a constraint, and the column says it already.
            .filter(|row| row.text(1) != "n")
            .map(|row| Constraint {
                name: row.text(0),
                kind: match row.text(1).as_str() {
                    "p" => ConstraintKind::PrimaryKey,
                    "u" => ConstraintKind::Unique,
                    "f" => ConstraintKind::ForeignKey,
                    "c" => ConstraintKind::Check,
                    _ => ConstraintKind::Other,
                },
                definition: row.text(2),
            })
            .collect(),
        indexes: indexes
            .iter()
            .map(|row| Index {
                name: row.text(0),
                is_unique: row.flag(1),
                definition: row.text(2),
            })
            .collect(),
        triggers: triggers.iter().map(|row| row.text(0)).collect(),
    })
}

async fn mysql_details(connection: &Connection, schema: &str, table: &str) -> Result<TableDetails> {
    let engine = connection.engine();
    let mut details = TableDetails::default();
    let parts = connection
        .fetch(format!(
            "SELECT k.CONSTRAINT_NAME, c.CONSTRAINT_TYPE, k.COLUMN_NAME,
                k.REFERENCED_TABLE_SCHEMA, k.REFERENCED_TABLE_NAME, k.REFERENCED_COLUMN_NAME
            FROM information_schema.KEY_COLUMN_USAGE k
            JOIN information_schema.TABLE_CONSTRAINTS c
                ON c.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA
                AND c.CONSTRAINT_NAME = k.CONSTRAINT_NAME AND c.TABLE_NAME = k.TABLE_NAME
            WHERE k.TABLE_SCHEMA = {schema} AND k.TABLE_NAME = {table}
            ORDER BY c.CONSTRAINT_TYPE <> 'PRIMARY KEY', k.CONSTRAINT_NAME, k.ORDINAL_POSITION"
        ))
        .await?;
    let mut constraints: Vec<(String, Vec<&TextRow>)> = Vec::new();
    for row in &parts {
        push_grouped(&mut constraints, row.text(0), row);
    }
    for (name, rows) in constraints {
        let Some(first) = rows.first() else {
            continue;
        };
        let column_list = |index: usize| {
            rows.iter()
                .map(|row| engine.identifier(&row.text(index)))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let (kind, definition) = match first.text(1).as_str() {
            "PRIMARY KEY" => (
                ConstraintKind::PrimaryKey,
                format!("PRIMARY KEY ({})", column_list(2)),
            ),
            "UNIQUE" => (
                ConstraintKind::Unique,
                format!("UNIQUE ({})", column_list(2)),
            ),
            _ => (
                ConstraintKind::ForeignKey,
                format!(
                    "FOREIGN KEY ({}) REFERENCES {}.{} ({})",
                    column_list(2),
                    engine.identifier(&first.text(3)),
                    engine.identifier(&first.text(4)),
                    column_list(5)
                ),
            ),
        };
        details.constraints.push(Constraint {
            name,
            kind,
            definition,
        });
    }
    // `EXPRESSION` exists on MySQL 8 only, so an index on an expression shows a sign for it.
    let parts = connection
        .fetch(format!(
            "SELECT INDEX_NAME, NON_UNIQUE = 0, COLUMN_NAME
            FROM information_schema.STATISTICS
            WHERE TABLE_SCHEMA = {schema} AND TABLE_NAME = {table}
            ORDER BY INDEX_NAME, SEQ_IN_INDEX"
        ))
        .await?;
    let mut indexes: Vec<(String, Vec<&TextRow>)> = Vec::new();
    for row in &parts {
        push_grouped(&mut indexes, row.text(0), row);
    }
    details.indexes = indexes
        .into_iter()
        .map(|(name, rows)| Index {
            name,
            is_unique: rows.first().is_some_and(|row| row.flag(1)),
            definition: rows
                .iter()
                .map(|row| row.optional(2).unwrap_or_else(|| "(…)".to_string()))
                .collect::<Vec<_>>()
                .join(", "),
        })
        .collect();
    details.triggers = connection
        .fetch(format!(
            "SELECT TRIGGER_NAME FROM information_schema.TRIGGERS
            WHERE EVENT_OBJECT_SCHEMA = {schema} AND EVENT_OBJECT_TABLE = {table}
            ORDER BY TRIGGER_NAME"
        ))
        .await?
        .iter()
        .map(|row| row.text(0))
        .collect();
    Ok(details)
}

async fn sqlite_details(
    connection: &Connection,
    schema: &str,
    table: &str,
) -> Result<TableDetails> {
    let engine = Engine::Sqlite;
    let schema_literal = engine.string_literal(schema);
    let table_literal = engine.string_literal(table);
    let mut details = TableDetails::default();
    let keys = connection
        .fetch(format!(
            "SELECT name FROM pragma_table_info({table_literal}, {schema_literal})
            WHERE pk > 0 ORDER BY pk"
        ))
        .await?;
    if !keys.is_empty() {
        let columns: Vec<String> = keys
            .iter()
            .map(|row| engine.identifier(&row.text(0)))
            .collect();
        details.constraints.push(Constraint {
            name: String::new(),
            kind: ConstraintKind::PrimaryKey,
            definition: format!("PRIMARY KEY ({})", columns.join(", ")),
        });
    }
    let parts = connection
        .fetch(format!(
            "SELECT id, \"table\", \"from\", \"to\"
            FROM pragma_foreign_key_list({table_literal}, {schema_literal}) ORDER BY id, seq"
        ))
        .await?;
    let mut foreign_keys: Vec<(String, Vec<&TextRow>)> = Vec::new();
    for row in &parts {
        push_grouped(&mut foreign_keys, row.text(0), row);
    }
    for (_, rows) in foreign_keys {
        let column_list = |index: usize| {
            rows.iter()
                .filter_map(|row| row.optional(index))
                .map(|name| engine.identifier(&name))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let target = rows.first().map(|row| row.text(1)).unwrap_or_default();
        let mut definition = format!(
            "FOREIGN KEY ({}) REFERENCES {}",
            column_list(2),
            engine.identifier(&target)
        );
        // Without columns the key points to the primary key of the other table.
        let target_columns = column_list(3);
        if !target_columns.is_empty() {
            definition.push_str(&format!(" ({target_columns})"));
        }
        details.constraints.push(Constraint {
            name: String::new(),
            kind: ConstraintKind::ForeignKey,
            definition,
        });
    }
    let parts = connection
        .fetch(format!(
            "SELECT l.name, l.\"unique\", i.name
            FROM pragma_index_list({table_literal}, {schema_literal}) l,
                pragma_index_info(l.name, {schema_literal}) i
            ORDER BY l.name, i.seqno"
        ))
        .await?;
    let mut indexes: Vec<(String, Vec<&TextRow>)> = Vec::new();
    for row in &parts {
        push_grouped(&mut indexes, row.text(0), row);
    }
    details.indexes = indexes
        .into_iter()
        .map(|(name, rows)| Index {
            name,
            is_unique: rows.first().is_some_and(|row| row.flag(1)),
            definition: rows
                .iter()
                .map(|row| row.optional(2).unwrap_or_else(|| "(…)".to_string()))
                .collect::<Vec<_>>()
                .join(", "),
        })
        .collect();
    details.triggers = connection
        .fetch(format!(
            "SELECT name FROM {}.sqlite_schema
            WHERE type = 'trigger' AND tbl_name = {table_literal} COLLATE NOCASE ORDER BY name",
            engine.quote_identifier(schema)
        ))
        .await?
        .iter()
        .map(|row| row.text(0))
        .collect();
    Ok(details)
}

/// Adds to the last group when it has the same name. The rows come sorted by name.
fn push_grouped<T>(groups: &mut Vec<(String, Vec<T>)>, name: String, value: T) {
    match groups.last_mut() {
        Some((last, values)) if *last == name => values.push(value),
        _ => groups.push((name, vec![value])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(name: &str) -> Arc<Table> {
        Arc::new(Table {
            name: name.into(),
            kind: TableKind::Table,
            comment: None,
            columns: None,
            details: None,
        })
    }

    fn schema(name: &str, tables: &[&str]) -> Arc<Schema> {
        Arc::new(Schema {
            name: name.into(),
            is_system: false,
            objects: Some(Arc::new(SchemaObjects {
                tables: tables.iter().map(|name| table(name)).collect(),
                ..SchemaObjects::default()
            })),
        })
    }

    #[test]
    fn a_table_is_looked_up_in_the_default_schema_first() {
        let snapshot = SchemaSnapshot {
            engine: Engine::PostgreSql,
            default_schema: Some("public".into()),
            schemas: Some(vec![
                schema("audit", &["users", "events"]),
                schema("public", &["users"]),
            ]),
        };
        let found = |schema, name| {
            snapshot
                .table(schema, name)
                .map(|(schema, table)| format!("{}.{}", schema.name, table.name))
        };
        assert_eq!(found(None, "users").as_deref(), Some("public.users"));
        assert_eq!(found(None, "events").as_deref(), Some("audit.events"));
        assert_eq!(
            found(Some("audit"), "USERS").as_deref(),
            Some("audit.users")
        );
        assert_eq!(found(Some("public"), "events"), None);
    }

    #[test]
    fn only_a_changed_schema_makes_the_cache_stale() {
        let cache = SchemaCache::new(Engine::PostgreSql);
        assert!(!cache.note_statement("INSERT INTO t VALUES (1)"));
        assert!(!cache.note_statement("SELECT 1"));
        assert!(cache.note_statement("CREATE TABLE t (a int)"));
        assert!(cache.is_stale());
        let cache = SchemaCache::new(Engine::PostgreSql);
        assert!(cache.note_statement("SELECT * INTO u FROM t"));
    }
}
