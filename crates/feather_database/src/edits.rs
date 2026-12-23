//! Turns the edits of a grid into statements that change exactly the rows the user saw.

use crate::{
    CellValue, Connection, DatabaseError, Engine, ErrorKind, ResultColumn, Row,
    connection::TextRow,
    engine::{hexadecimal, is_plain_number},
    error::Result,
    value::ColumnOrigin,
};
use std::{collections::HashSet, fmt, sync::Arc};

/// The table behind a result, and how its rows are found again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditTarget {
    pub engine: Engine,
    pub schema: Option<String>,
    pub table: String,
    /// The columns of the table that the result shows. The others of the result are computed.
    pub columns: Vec<EditColumn>,
    /// False for a MySQL storage engine that cannot take a change back.
    pub is_transactional: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditColumn {
    pub result_index: usize,
    pub name: String,
    pub type_name: String,
    /// Finds the row, together with the other key columns.
    pub is_key: bool,
    pub is_nullable: bool,
    /// The expression of the default value.
    pub default: Option<String>,
    pub is_auto_increment: bool,
    /// The database computes the value, so nobody can write it.
    pub is_generated: bool,
    pub(crate) is_binary: bool,
    pub(crate) class: ValueClass,
}

/// What a value has to be so that the comparison with the column is exact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ValueClass {
    Text,
    Integer,
    Decimal,
    Double,
    Bit,
    Binary,
    /// SQLite: the column takes a value of any type as it is.
    Any,
    /// MySQL sends a form that it does not take back, as for a geometry.
    Unwritable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Editability {
    Editable(Arc<EditTarget>),
    /// Why not, as a sentence.
    ReadOnly(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NewValue {
    Null,
    /// The default value of the column, whatever it is.
    Default,
    /// Also the empty text, which is not NULL.
    Text(String),
    Binary(Vec<u8>),
}

/// One changed row. The numbers are those of the result columns, and `row` is the whole row as the
/// result shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowChange {
    /// Columns without a value get their default.
    Insert {
        values: Vec<(usize, NewValue)>,
    },
    Update {
        row: Row,
        values: Vec<(usize, NewValue)>,
    },
    Delete {
        row: Row,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmittedRow {
    /// What the table holds now, generated and default values included, by result column. `None`
    /// after a deletion, and when an inserted row cannot be found again.
    pub values: Option<Vec<(usize, CellValue)>>,
}

/// Nothing was changed: all changes of a submission were taken back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmitError {
    Conflicts(Vec<RowConflict>),
    Failed {
        /// The change that failed. `None` when it was the submission as a whole.
        change: Option<usize>,
        error: Box<DatabaseError>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowConflict {
    pub change: usize,
    pub kind: ConflictKind,
    /// The row as the table holds it, by result column.
    pub current: Option<Vec<(usize, CellValue)>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictKind {
    Changed,
    Deleted,
    /// The row is as the user saw it, and still the change did nothing.
    BlockedByServer,
    SeveralRows,
}

impl RowChange {
    pub(crate) fn row(&self) -> Option<&Row> {
        match self {
            Self::Insert { .. } => None,
            Self::Update { row, .. } | Self::Delete { row } => Some(row),
        }
    }
}

impl ConflictKind {
    pub fn message(self) -> &'static str {
        match self {
            Self::Changed => "This row was changed by somebody else.",
            Self::Deleted => "This row was deleted by somebody else.",
            Self::BlockedByServer => {
                "The server did not change this row. A trigger, a rule or a policy of the table can be the reason."
            }
            Self::SeveralRows => "This change would hit more than one row.",
        }
    }
}

impl fmt::Display for SubmitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflicts(conflicts) => match conflicts.as_slice() {
                [conflict] => formatter.write_str(conflict.kind.message()),
                conflicts => write!(
                    formatter,
                    "{} rows are no longer as you saw them.",
                    conflicts.len()
                ),
            },
            Self::Failed { error, .. } => error.fmt(formatter),
        }
    }
}

impl std::error::Error for SubmitError {}

impl EditColumn {
    /// Whether a file goes into the column as bytes rather than as a text.
    pub fn is_binary(&self) -> bool {
        self.is_binary
    }
}

impl EditTarget {
    fn column(&self, result_index: usize) -> Result<&EditColumn> {
        self.columns
            .iter()
            .find(|column| column.result_index == result_index)
            .ok_or_else(|| {
                DatabaseError::new(
                    ErrorKind::Unsupported,
                    "This column does not come from the table, so it cannot be changed.",
                )
            })
    }

    fn name(&self) -> String {
        self.engine.table_name(self.schema.as_deref(), &self.table)
    }

    pub(crate) fn is_same_row(&self, row: &[CellValue], current: &[(usize, CellValue)]) -> bool {
        current.iter().all(|(index, value)| {
            row.get(*index)
                .is_some_and(|seen| seen == value || matches!(seen, CellValue::Truncated { .. }))
        })
    }
}

/// The statement that shows the rows of a table. For a SQLite table without a key,
/// `with_row_id` makes the result editable.
pub fn browse_statement(
    engine: Engine,
    schema: Option<&str>,
    table: &str,
    with_row_id: bool,
) -> String {
    let columns = if with_row_id && engine == Engine::Sqlite {
        "rowid, *"
    } else {
        "*"
    };
    format!("SELECT {columns} FROM {}", engine.table_name(schema, table))
}

/// The changes as SQL to read. The statements that run send the values apart from the text and
/// compare the old values in a stricter way.
pub fn preview(target: &EditTarget, changes: &[RowChange]) -> Result<String> {
    let statements = changes
        .iter()
        .map(|change| {
            let mut builder = Builder::new(target, ValueStyle::Preview);
            builder.change(change)?;
            Ok(format!("{};", builder.sql))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(statements.join("\n"))
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Parameter {
    Null,
    Text(String),
    Integer(i64),
    Unsigned(u64),
    Real(f64),
    Binary(Vec<u8>),
}

impl Parameter {
    /// The value in PostgreSQL's text form.
    pub fn to_text(&self) -> String {
        match self {
            Self::Null => String::new(),
            Self::Text(text) => text.clone(),
            Self::Integer(number) => number.to_string(),
            Self::Unsigned(number) => number.to_string(),
            Self::Real(number) => format!("{number:?}"),
            Self::Binary(bytes) => format!("\\x{}", hexadecimal(bytes)),
        }
    }

    fn literal(&self, engine: Engine) -> String {
        match self {
            Self::Null => "NULL".to_string(),
            Self::Text(text) => engine.string_literal(text),
            Self::Integer(_) | Self::Unsigned(_) | Self::Real(_) => self.to_text(),
            Self::Binary(bytes) => engine.binary_literal(bytes),
        }
    }
}

pub(crate) struct Query {
    pub sql: String,
    pub parameters: Vec<Parameter>,
}

/// For PostgreSQL and SQLite the statement returns one row for each changed row.
pub(crate) fn change_query(target: &EditTarget, change: &RowChange) -> Result<Query> {
    let mut builder = Builder::new(target, ValueStyle::Parameters);
    builder.change(change)?;
    if !target.engine.is_mysql_family() {
        let returned = match change {
            RowChange::Delete { .. } if target.engine == Engine::PostgreSql => {
                "'x'::text".to_string()
            }
            RowChange::Delete { .. } => "1".to_string(),
            RowChange::Insert { .. } | RowChange::Update { .. } => selected_columns(target),
        };
        builder.sql.push_str(&format!(" RETURNING {returned}"));
    }
    Ok(builder.into_query())
}

pub(crate) fn current_row_query(target: &EditTarget, row: &[CellValue]) -> Result<Query> {
    let mut builder = Builder::new(target, ValueStyle::Parameters);
    builder.sql = format!("SELECT {} FROM {}", selected_columns(target), target.name());
    let key = builder.key_condition(row)?;
    builder.sql.push_str(&format!(" WHERE {key}"));
    Ok(builder.into_query())
}

/// [`current_row_query`] with the values inside the text, for MySQL's text protocol.
pub(crate) fn current_row_text_query(target: &EditTarget, row: &[CellValue]) -> Result<String> {
    let mut builder = Builder::new(target, ValueStyle::Literals);
    let key = builder.key_condition(row)?;
    Ok(format!(
        "SELECT {} FROM {} WHERE {key}",
        selected_columns(target),
        target.name()
    ))
}

/// Finds a changed row again on MySQL, which has no RETURNING. `None` when nothing says what its
/// key is, as after a default value that the server computed.
pub(crate) fn changed_row_text_query(
    target: &EditTarget,
    change: &RowChange,
    inserted_id: Option<u64>,
) -> Option<String> {
    let (row, values) = match change {
        RowChange::Insert { values } => (None, values),
        RowChange::Update { row, values } => (Some(row), values),
        RowChange::Delete { .. } => return None,
    };
    let mut builder = Builder::new(target, ValueStyle::Literals);
    let mut conditions = Vec::new();
    for column in target.columns.iter().filter(|column| column.is_key) {
        let new_value = values
            .iter()
            .find(|(index, _)| *index == column.result_index)
            .map(|(_, value)| value);
        let written = match new_value {
            None | Some(NewValue::Default) if row.is_none() => None,
            Some(NewValue::Default) => return None,
            // An AUTO_INCREMENT column takes both as "the next number".
            Some(NewValue::Null) if column.is_auto_increment => None,
            Some(NewValue::Text(text)) if column.is_auto_increment && text == "0" => None,
            Some(value) => Some(new_parameter(target, column, value, None).ok()?),
            None => Some(parameter(target, column, row?.get(column.result_index)?).ok()?),
        };
        let parameter = match written {
            Some(parameter) => parameter,
            None if column.is_auto_increment => {
                Parameter::Unsigned(inserted_id.filter(|id| *id != 0)?)
            }
            None => return None,
        };
        if parameter == Parameter::Null {
            return None;
        }
        conditions.push(builder.equals_key(column, parameter));
    }
    Some(format!(
        "SELECT {} FROM {} WHERE {}",
        selected_columns(target),
        target.name(),
        conditions.join(" AND ")
    ))
}

fn selected_columns(target: &EditTarget) -> String {
    let columns: Vec<String> = target
        .columns
        .iter()
        .map(|column| {
            let name = target.engine.quote_identifier(&column.name);
            if target.engine == Engine::PostgreSql {
                postgres_text(&name)
            } else {
                name
            }
        })
        .collect();
    columns.join(", ")
}

/// The text that PostgreSQL sends for a column. A cast to `text` is not the same: it writes `true`
/// for `t` and cuts the spaces of a `character`. `IS DISTINCT FROM` because a record of NULLs
/// counts as NULL for `IS NULL`.
fn postgres_text(name: &str) -> String {
    format!("(CASE WHEN {name} IS DISTINCT FROM NULL THEN pg_catalog.format('%s', {name}) END)")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ValueStyle {
    Parameters,
    Literals,
    /// Literals, and conditions that are easy to read.
    Preview,
}

struct Builder<'a> {
    target: &'a EditTarget,
    style: ValueStyle,
    sql: String,
    parameters: Vec<Parameter>,
}

impl<'a> Builder<'a> {
    fn new(target: &'a EditTarget, style: ValueStyle) -> Self {
        Self {
            target,
            style,
            sql: String::new(),
            parameters: Vec::new(),
        }
    }

    fn into_query(self) -> Query {
        Query {
            sql: self.sql,
            parameters: self.parameters,
        }
    }

    fn quoted(&self, column: &EditColumn) -> String {
        if self.style == ValueStyle::Preview {
            self.target.engine.identifier(&column.name)
        } else {
            self.target.engine.quote_identifier(&column.name)
        }
    }

    /// The text that stands for the value. MySQL counts its parameters, so the calls must come in
    /// the order of the text.
    fn value(&mut self, column: &EditColumn, parameter: Parameter) -> String {
        if self.style != ValueStyle::Parameters {
            return match &parameter {
                Parameter::Text(text)
                    if self.style == ValueStyle::Preview
                        && is_number_type(&column.type_name)
                        && is_plain_number(text) =>
                {
                    text.clone()
                }
                parameter => parameter.literal(self.target.engine),
            };
        }
        self.parameters.push(parameter);
        let number = self.parameters.len();
        match self.target.engine {
            Engine::PostgreSql => format!("${number}::text::{}", column.type_name),
            Engine::MySql | Engine::MariaDb => "?".to_string(),
            Engine::Sqlite => format!("?{number}"),
        }
    }

    fn change(&mut self, change: &RowChange) -> Result<()> {
        let table = if self.style == ValueStyle::Preview {
            let engine = self.target.engine;
            let table = engine.identifier(&self.target.table);
            match &self.target.schema {
                Some(schema) => format!("{}.{table}", engine.identifier(schema)),
                None => table,
            }
        } else {
            self.target.name()
        };
        match change {
            RowChange::Insert { values } => self.insert(&table, values),
            RowChange::Update { row, values } => self.update(&table, row, values),
            RowChange::Delete { row } => {
                let key = self.key_condition(row)?;
                let mut conditions = vec![key];
                for column in &self.target.columns {
                    let old = row.get(column.result_index);
                    if let Some(old) = old
                        && !column.is_key
                        && !matches!(old, CellValue::Truncated { .. })
                    {
                        conditions.push(self.is_unchanged(column, old)?);
                    }
                }
                self.sql = format!("DELETE FROM {table} WHERE {}", conditions.join(" AND "));
                Ok(())
            }
        }
    }

    fn insert(&mut self, table: &str, values: &[(usize, NewValue)]) -> Result<()> {
        let mut names = Vec::new();
        let mut texts = Vec::new();
        for (index, value) in values {
            let column = self.target.column(*index)?;
            if *value == NewValue::Default {
                continue;
            }
            names.push(self.quoted(column));
            texts.push(self.new_value(column, value, None)?);
        }
        self.sql = if !names.is_empty() {
            format!(
                "INSERT INTO {table} ({}) VALUES ({})",
                names.join(", "),
                texts.join(", ")
            )
        } else if self.target.engine.is_mysql_family() {
            format!("INSERT INTO {table} () VALUES ()")
        } else {
            format!("INSERT INTO {table} DEFAULT VALUES")
        };
        Ok(())
    }

    fn update(&mut self, table: &str, row: &Row, values: &[(usize, NewValue)]) -> Result<()> {
        if values.is_empty() {
            return Err(DatabaseError::new(
                ErrorKind::Settings,
                "The changed row has no new value.",
            ));
        }
        let mut assignments = Vec::new();
        for (index, value) in values {
            let column = self.target.column(*index)?;
            let text = self.new_value(column, value, row.get(*index))?;
            assignments.push(format!("{} = {text}", self.quoted(column)));
        }
        let mut conditions = vec![self.key_condition(row)?];
        for (index, _) in values {
            let column = self.target.column(*index)?;
            if !column.is_key {
                let old = row.get(*index).unwrap_or(&CellValue::Null);
                conditions.push(self.is_unchanged(column, old)?);
            }
        }
        self.sql = format!(
            "UPDATE {table} SET {} WHERE {}",
            assignments.join(", "),
            conditions.join(" AND ")
        );
        Ok(())
    }

    fn new_value(
        &mut self,
        column: &EditColumn,
        value: &NewValue,
        old: Option<&CellValue>,
    ) -> Result<String> {
        if column.is_generated || column.class == ValueClass::Unwritable {
            return Err(DatabaseError::new(
                ErrorKind::Unsupported,
                format!("The column {} cannot be written.", column.name),
            ));
        }
        Ok(match value {
            NewValue::Null => "NULL".to_string(),
            // SQLite has no DEFAULT in an UPDATE.
            NewValue::Default if self.target.engine == Engine::Sqlite => match &column.default {
                Some(default) => format!("({default})"),
                None => "NULL".to_string(),
            },
            NewValue::Default => "DEFAULT".to_string(),
            value => {
                let parameter = new_parameter(self.target, column, value, old)?;
                self.value(column, parameter)
            }
        })
    }

    fn key_condition(&mut self, row: &[CellValue]) -> Result<String> {
        let target = self.target;
        let mut conditions = Vec::new();
        for column in target.columns.iter().filter(|column| column.is_key) {
            let value = row.get(column.result_index).unwrap_or(&CellValue::Null);
            if value.is_null() {
                return Err(DatabaseError::new(
                    ErrorKind::Unsupported,
                    format!(
                        "The key column {} of this row is NULL, so the row cannot be found again.",
                        column.name
                    ),
                ));
            }
            let parameter = parameter(target, column, value)?;
            conditions.push(self.equals_key(column, parameter));
        }
        if conditions.is_empty() {
            return Err(DatabaseError::new(
                ErrorKind::Unsupported,
                "The table has no key that finds the row again.",
            ));
        }
        Ok(conditions.join(" AND "))
    }

    fn equals_key(&mut self, column: &EditColumn, parameter: Parameter) -> String {
        let name = self.quoted(column);
        let value = self.value(column, parameter);
        if column.class == ValueClass::Decimal && self.style != ValueStyle::Preview {
            // MySQL compares a decimal with a text as floats.
            format!("{name} = CAST({value} AS DECIMAL(65,30))")
        } else {
            format!("{name} = {value}")
        }
    }

    /// The condition that the column still holds what the user saw.
    fn is_unchanged(&mut self, column: &EditColumn, old: &CellValue) -> Result<String> {
        let name = self.quoted(column);
        let parameter = parameter(self.target, column, old)?;
        if old.is_null() && (self.target.engine != Engine::PostgreSql || self.is_preview()) {
            return Ok(format!("{name} IS NULL"));
        }
        if self.is_preview() {
            return Ok(format!("{name} = {}", self.value(column, parameter)));
        }
        Ok(match self.target.engine {
            Engine::PostgreSql => {
                self.parameters.push(parameter);
                format!(
                    "{} COLLATE \"C\" IS NOT DISTINCT FROM ${}::text",
                    postgres_text(&name),
                    self.parameters.len()
                )
            }
            Engine::Sqlite => {
                format!("{name} COLLATE BINARY IS {}", self.value(column, parameter))
            }
            Engine::MySql | Engine::MariaDb => {
                let value = self.value(column, parameter);
                match column.class {
                    ValueClass::Integer | ValueClass::Bit | ValueClass::Double => {
                        format!("{name} <=> {value}")
                    }
                    ValueClass::Binary | ValueClass::Unwritable => {
                        format!("CAST({name} AS BINARY) <=> CAST({value} AS BINARY)")
                    }
                    // As bytes, because a collation takes `a` and `A` for the same.
                    ValueClass::Text | ValueClass::Decimal | ValueClass::Any => format!(
                        "CAST(CAST({name} AS CHAR CHARACTER SET utf8mb4) AS BINARY) <=> CAST({value} AS BINARY)"
                    ),
                }
            }
        })
    }

    fn is_preview(&self) -> bool {
        self.style == ValueStyle::Preview
    }
}

fn is_number_type(type_name: &str) -> bool {
    let type_name = type_name.to_ascii_lowercase();
    [
        "int", "serial", "numeric", "decimal", "real", "double", "float", "number",
    ]
    .iter()
    .any(|number| type_name.starts_with(number))
        || ["bigint", "smallint", "tinyint", "mediumint"]
            .iter()
            .any(|number| type_name.starts_with(number))
}

/// A value that the user saw.
fn parameter(target: &EditTarget, column: &EditColumn, value: &CellValue) -> Result<Parameter> {
    match value {
        CellValue::Null => Ok(Parameter::Null),
        CellValue::Text(text) => typed_text(target, column, text),
        CellValue::Number(text) => number(text).ok_or_else(|| not_a_number(column, text)),
        CellValue::Binary(bytes) => Ok(Parameter::Binary(bytes.to_vec())),
        CellValue::Truncated { .. } => Err(DatabaseError::new(
            ErrorKind::Unsupported,
            format!(
                "Feather did not load the whole value of {}, so it cannot change this row safely. Load the whole value first.",
                column.name
            ),
        )),
    }
}

fn new_parameter(
    target: &EditTarget,
    column: &EditColumn,
    value: &NewValue,
    old: Option<&CellValue>,
) -> Result<Parameter> {
    match value {
        NewValue::Null | NewValue::Default => Ok(Parameter::Null),
        NewValue::Binary(bytes) => Ok(Parameter::Binary(bytes.clone())),
        // Without an affinity SQLite would keep "5" as a text where a number was.
        NewValue::Text(text)
            if column.class == ValueClass::Any
                && matches!(old, Some(CellValue::Number(_)))
                && is_plain_number(text) =>
        {
            number(text).ok_or_else(|| not_a_number(column, text))
        }
        NewValue::Text(text) => typed_text(target, column, text),
    }
}

fn typed_text(target: &EditTarget, column: &EditColumn, text: &str) -> Result<Parameter> {
    if !target.engine.is_mysql_family() {
        return Ok(Parameter::Text(text.to_string()));
    }
    let trimmed = text.trim();
    match column.class {
        ValueClass::Integer => trimmed
            .parse()
            .map(Parameter::Integer)
            .or_else(|_| trimmed.parse().map(Parameter::Unsigned))
            .map_err(|_| not_a_number(column, text)),
        ValueClass::Double => trimmed
            .parse()
            .map(Parameter::Real)
            .map_err(|_| not_a_number(column, text)),
        ValueClass::Bit => u64::from_str_radix(trimmed, 2)
            .map(Parameter::Unsigned)
            .map_err(|_| {
                DatabaseError::new(
                    ErrorKind::Statement,
                    format!("The column {} takes only the digits 0 and 1.", column.name),
                )
            }),
        _ => Ok(Parameter::Text(text.to_string())),
    }
}

fn number(text: &str) -> Option<Parameter> {
    if text.contains(['.', 'e', 'E']) {
        text.parse().ok().map(Parameter::Real)
    } else {
        text.parse().ok().map(Parameter::Integer)
    }
}

fn not_a_number(column: &EditColumn, text: &str) -> DatabaseError {
    DatabaseError::new(
        ErrorKind::Statement,
        format!(
            "\"{text}\" is not a number that fits into the column {}.",
            column.name
        ),
    )
}

/// A table as the catalog describes it.
struct Table {
    schema: Option<String>,
    name: String,
    columns: Vec<TableColumn>,
    /// Columns by name, the primary key first.
    keys: Vec<Vec<String>>,
    is_transactional: bool,
    has_row_id: bool,
}

struct TableColumn {
    name: String,
    /// PostgreSQL's `attnum`.
    number: Option<i64>,
    edit: EditColumn,
}

const ROW_ID_NAMES: [&str; 3] = ["rowid", "_rowid_", "oid"];

impl Connection {
    /// Finds out whether the rows of a result can be edited, and how.
    pub async fn edit_target(&self, columns: &[ResultColumn]) -> Result<Editability> {
        if self.is_read_only() {
            return Ok(Editability::ReadOnly(
                "This data source is read-only.".to_string(),
            ));
        }
        let origins: Vec<(usize, &ColumnOrigin)> = columns
            .iter()
            .enumerate()
            .filter_map(|(index, column)| Some((index, column.origin.as_ref()?)))
            .collect();
        let Some((_, first)) = origins.first() else {
            return Ok(Editability::ReadOnly(
                "This result does not show the columns of a table.".to_string(),
            ));
        };
        if !origins
            .iter()
            .all(|(_, origin)| is_same_table(first, origin))
        {
            return Ok(Editability::ReadOnly(
                "This result comes from more than one table.".to_string(),
            ));
        }
        let table = match first {
            ColumnOrigin::Numbered { table, .. } => self.postgres_table(*table).await?,
            ColumnOrigin::Named { schema, table, .. } if self.engine() == Engine::Sqlite => {
                self.sqlite_table(schema.as_deref(), table).await?
            }
            ColumnOrigin::Named { schema, table, .. } => {
                self.mysql_table(schema.as_deref(), table).await?
            }
        };
        Ok(match table {
            Some(table) => assemble(self.engine(), table, &origins),
            None => Editability::ReadOnly(
                "This result comes from a view or another object that is no table.".to_string(),
            ),
        })
    }

    /// How new rows go into a table, key or not. The columns are numbered as the table has them.
    pub async fn insert_target(&self, schema: &str, table: &str) -> Result<Arc<EditTarget>> {
        if self.is_read_only() {
            return Err(DatabaseError::new(
                ErrorKind::ReadOnly,
                "This data source is read-only.",
            ));
        }
        let engine = self.engine();
        let found = match engine {
            Engine::PostgreSql => {
                let rows = self
                    .fetch(format!(
                        "SELECT c.oid FROM pg_catalog.pg_class c
                        JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                        WHERE n.nspname = {} AND c.relname = {} AND c.relkind IN ('r', 'p')",
                        engine.string_literal(schema),
                        engine.string_literal(table)
                    ))
                    .await?;
                let oid = rows
                    .first()
                    .and_then(|row| row.number(0))
                    .and_then(|oid| u32::try_from(oid).ok());
                match oid {
                    Some(oid) => self.postgres_table(oid).await?,
                    None => None,
                }
            }
            Engine::MySql | Engine::MariaDb => self.mysql_table(Some(schema), table).await?,
            Engine::Sqlite => self.sqlite_table(Some(schema), table).await?,
        };
        let found = found.ok_or_else(|| {
            DatabaseError::new(ErrorKind::Statement, "There is no such table any more.")
        })?;
        Ok(Arc::new(EditTarget {
            engine,
            schema: found.schema,
            table: found.name,
            columns: found
                .columns
                .into_iter()
                .enumerate()
                .map(|(index, column)| EditColumn {
                    result_index: index,
                    ..column.edit
                })
                .collect(),
            is_transactional: found.is_transactional,
        }))
    }

    async fn postgres_table(&self, table: u32) -> Result<Option<Table>> {
        let version = self.server().version_number;
        let rows = self
            .fetch(format!(
                "SELECT n.nspname, c.relname
                FROM pg_catalog.pg_class c
                JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                WHERE c.oid = {table} AND c.relkind IN ('r', 'p')"
            ))
            .await?;
        let Some(names) = rows.first() else {
            return Ok(None);
        };
        let identity = if version >= 100_000 {
            "a.attidentity <> ''"
        } else {
            "false"
        };
        let generated = if version >= 120_000 {
            "a.attgenerated <> ''"
        } else {
            "false"
        };
        // The modifier -1 and not NULL: with NULL a `character(5)` is called `character`, and a
        // cast to that cuts the value to one character.
        let columns = self
            .fetch(format!(
                "SELECT a.attnum, a.attname, pg_catalog.format_type(a.atttypid, -1),
                    NOT a.attnotnull, pg_catalog.pg_get_expr(d.adbin, d.adrelid), {identity},
                    {generated}, a.atttypid = 17
                FROM pg_catalog.pg_attribute a
                LEFT JOIN pg_catalog.pg_attrdef d
                    ON d.adrelid = a.attrelid AND d.adnum = a.attnum
                WHERE a.attrelid = {table} AND a.attnum > 0 AND NOT a.attisdropped
                ORDER BY a.attnum"
            ))
            .await?;
        let key_length = if version >= 110_000 {
            "i.indnkeyatts"
        } else {
            "i.indnatts"
        };
        let keys = self
            .fetch(format!(
                "SELECT i.indexrelid, a.attname
                FROM pg_catalog.pg_index i
                CROSS JOIN LATERAL pg_catalog.generate_series(1, {key_length}) AS k(n)
                JOIN pg_catalog.pg_attribute a
                    ON a.attrelid = i.indrelid AND a.attnum = i.indkey[k.n - 1]
                WHERE i.indrelid = {table} AND i.indisunique AND i.indisvalid AND i.indimmediate
                    AND i.indpred IS NULL AND i.indexprs IS NULL
                ORDER BY i.indisprimary DESC, i.indexrelid, k.n"
            ))
            .await?;
        Ok(Some(Table {
            schema: names.optional(0),
            name: names.text(1),
            columns: columns
                .iter()
                .map(|row| {
                    let is_generated = row.flag(6);
                    TableColumn {
                        name: row.text(1),
                        number: row.number(0),
                        edit: EditColumn {
                            result_index: 0,
                            name: row.text(1),
                            type_name: row.text(2),
                            is_key: false,
                            is_nullable: row.flag(3),
                            default: row.optional(4).filter(|_| !is_generated),
                            is_auto_increment: row.flag(5),
                            is_generated,
                            is_binary: row.flag(7),
                            class: ValueClass::Text,
                        },
                    }
                })
                .collect(),
            keys: group_keys(&keys),
            is_transactional: true,
            has_row_id: false,
        }))
    }

    async fn mysql_table(&self, schema: Option<&str>, table: &str) -> Result<Option<Table>> {
        let engine = self.engine();
        let schema = match schema {
            Some(schema) => engine.string_literal(schema),
            None => "DATABASE()".to_string(),
        };
        let table_name = engine.string_literal(table);
        let condition = format!("t.TABLE_SCHEMA = {schema} AND t.TABLE_NAME = {table_name}");
        let rows = self
            .fetch(format!(
                "SELECT t.TABLE_SCHEMA, t.TABLE_NAME, t.ENGINE
                FROM information_schema.TABLES t
                WHERE {condition} AND t.TABLE_TYPE <> 'VIEW' AND t.TABLE_TYPE <> 'SEQUENCE'"
            ))
            .await?;
        let Some(names) = rows.first() else {
            return Ok(None);
        };
        let transactions = self
            .fetch(format!(
                "SELECT TRANSACTIONS FROM information_schema.ENGINES WHERE ENGINE = {}",
                engine.string_literal(&names.text(2))
            ))
            .await?;
        let columns = self
            .fetch(format!(
                "SELECT t.COLUMN_NAME, t.COLUMN_TYPE, t.DATA_TYPE, t.IS_NULLABLE,
                    t.COLUMN_DEFAULT, t.EXTRA
                FROM information_schema.COLUMNS t
                WHERE {condition} ORDER BY t.ORDINAL_POSITION"
            ))
            .await?;
        let keys = self
            .fetch(format!(
                "SELECT t.INDEX_NAME, t.COLUMN_NAME
                FROM information_schema.STATISTICS t
                WHERE {condition} AND t.NON_UNIQUE = 0
                ORDER BY t.INDEX_NAME <> 'PRIMARY', t.INDEX_NAME, t.SEQ_IN_INDEX"
            ))
            .await?;
        Ok(Some(Table {
            schema: names.optional(0),
            name: names.text(1),
            columns: columns
                .iter()
                .map(|row| {
                    let extra = row.text(5).to_ascii_uppercase();
                    let class = mysql_class(&row.text(2));
                    TableColumn {
                        name: row.text(0),
                        number: None,
                        edit: EditColumn {
                            result_index: 0,
                            name: row.text(0),
                            type_name: row.text(1),
                            is_key: false,
                            is_nullable: row.flag(3),
                            default: row.optional(4),
                            is_auto_increment: extra.contains("AUTO_INCREMENT"),
                            // `DEFAULT_GENERATED` is a default value that is an expression.
                            is_generated: ["VIRTUAL", "STORED", "PERSISTENT"]
                                .iter()
                                .any(|kind| extra.contains(kind)),
                            is_binary: class == ValueClass::Binary,
                            class,
                        },
                    }
                })
                .collect(),
            keys: group_keys(&keys),
            is_transactional: transactions.first().is_some_and(|row| row.flag(0)),
            has_row_id: false,
        }))
    }

    async fn sqlite_table(&self, schema: Option<&str>, table: &str) -> Result<Option<Table>> {
        let engine = Engine::Sqlite;
        let table_literal = engine.string_literal(table);
        let schema_condition = match schema {
            Some(schema) => format!(
                "AND schema = {} COLLATE NOCASE",
                engine.string_literal(schema)
            ),
            None => String::new(),
        };
        // The order in which SQLite itself looks for a name.
        let rows = self
            .fetch(format!(
                "SELECT schema, name, wr FROM pragma_table_list
                WHERE name = {table_literal} COLLATE NOCASE AND type = 'table' {schema_condition}
                ORDER BY schema <> 'temp', schema <> 'main', schema LIMIT 1"
            ))
            .await?;
        let Some(names) = rows.first() else {
            return Ok(None);
        };
        let arguments = format!(
            "{}, {}",
            engine.string_literal(&names.text(1)),
            engine.string_literal(&names.text(0))
        );
        let columns = self
            .fetch(format!(
                "SELECT name, type, \"notnull\", dflt_value, pk, hidden
                FROM pragma_table_xinfo({arguments}) ORDER BY cid"
            ))
            .await?;
        let mut primary_key: Vec<(i64, String)> = columns
            .iter()
            .filter_map(|row| Some((row.number(4).filter(|place| *place > 0)?, row.text(0))))
            .collect();
        primary_key.sort();
        let is_single_key = primary_key.len() == 1;
        let unique = self
            .fetch(format!(
                "SELECT l.name, i.name
                FROM pragma_index_list({arguments}) l,
                    pragma_index_info(l.name, {}) i
                WHERE l.\"unique\" = 1 AND l.partial = 0 AND l.origin <> 'pk'
                ORDER BY l.seq, i.seqno",
                engine.string_literal(&names.text(0))
            ))
            .await?;
        let mut keys = group_keys(&unique);
        if !primary_key.is_empty() {
            keys.insert(0, primary_key.into_iter().map(|(_, name)| name).collect());
        }
        Ok(Some(Table {
            schema: names.optional(0),
            name: names.text(1),
            columns: columns
                .iter()
                .map(|row| {
                    let type_name = row.text(1);
                    let is_key = row.number(4).is_some_and(|place| place > 0);
                    let has_no_affinity =
                        type_name.is_empty() || type_name.to_ascii_uppercase().contains("BLOB");
                    TableColumn {
                        name: row.text(0),
                        number: None,
                        edit: EditColumn {
                            result_index: 0,
                            name: row.text(0),
                            is_key: false,
                            is_nullable: !row.flag(2) && !is_key,
                            default: row.optional(3),
                            is_auto_increment: is_key
                                && is_single_key
                                && type_name.eq_ignore_ascii_case("INTEGER"),
                            is_generated: row.number(5).is_some_and(|hidden| hidden > 1),
                            is_binary: false,
                            class: if has_no_affinity {
                                ValueClass::Any
                            } else {
                                ValueClass::Text
                            },
                            type_name,
                        },
                    }
                })
                .collect(),
            keys,
            is_transactional: true,
            has_row_id: !names.flag(2),
        }))
    }
}

fn is_same_table(first: &ColumnOrigin, second: &ColumnOrigin) -> bool {
    match (first, second) {
        (
            ColumnOrigin::Named { schema, table, .. },
            ColumnOrigin::Named {
                schema: other_schema,
                table: other_table,
                ..
            },
        ) => schema == other_schema && table == other_table,
        (
            ColumnOrigin::Numbered { table, .. },
            ColumnOrigin::Numbered {
                table: other_table, ..
            },
        ) => table == other_table,
        _ => false,
    }
}

/// Rows of an index name and a column name. A key with an expression in it has no column name there
/// and is left out.
fn group_keys(rows: &[TextRow]) -> Vec<Vec<String>> {
    let mut keys: Vec<(String, Option<Vec<String>>)> = Vec::new();
    for row in rows {
        let index = row.text(0);
        if keys.last().is_none_or(|(name, _)| *name != index) {
            keys.push((index, Some(Vec::new())));
        }
        if let Some((_, key)) = keys.last_mut() {
            match row.optional(1) {
                Some(column) => {
                    if let Some(key) = key {
                        key.push(column);
                    }
                }
                None => *key = None,
            }
        }
    }
    keys.into_iter().filter_map(|(_, key)| key).collect()
}

fn mysql_class(data_type: &str) -> ValueClass {
    match data_type.to_ascii_lowercase().as_str() {
        "tinyint" | "smallint" | "mediumint" | "int" | "bigint" | "year" => ValueClass::Integer,
        "decimal" => ValueClass::Decimal,
        "double" => ValueClass::Double,
        "bit" => ValueClass::Bit,
        "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" => {
            ValueClass::Binary
        }
        "geometry" | "point" | "linestring" | "polygon" | "multipoint" | "multilinestring"
        | "multipolygon" | "geomcollection" | "geometrycollection" | "vector" => {
            ValueClass::Unwritable
        }
        _ => ValueClass::Text,
    }
}

fn assemble(engine: Engine, table: Table, origins: &[(usize, &ColumnOrigin)]) -> Editability {
    let mut columns = Vec::new();
    let mut seen = HashSet::new();
    let mut shows_row_id = false;
    for (index, origin) in origins {
        let found = table.columns.iter().find(|column| match origin {
            ColumnOrigin::Named { column: name, .. } => column.name.eq_ignore_ascii_case(name),
            ColumnOrigin::Numbered { column: number, .. } => {
                column.number == Some(i64::from(*number))
            }
        });
        let edit = match (found, origin) {
            (Some(column), _) => column.edit.clone(),
            (None, ColumnOrigin::Named { column: name, .. })
                if table.has_row_id
                    && ROW_ID_NAMES
                        .iter()
                        .any(|row_id| name.eq_ignore_ascii_case(row_id)) =>
            {
                shows_row_id = true;
                EditColumn {
                    result_index: *index,
                    name: "rowid".to_string(),
                    type_name: "INTEGER".to_string(),
                    is_key: false,
                    is_nullable: false,
                    default: None,
                    is_auto_increment: true,
                    is_generated: true,
                    is_binary: false,
                    class: ValueClass::Text,
                }
            }
            // SQLite reads an unknown name in quotes as a text.
            (None, _) => continue,
        };
        if !seen.insert(edit.name.clone()) {
            return Editability::ReadOnly(format!(
                "This result shows the column {} more than once.",
                edit.name
            ));
        }
        columns.push(EditColumn {
            result_index: *index,
            ..edit
        });
    }

    let is_usable = |key: &&Vec<String>| {
        !key.is_empty()
            && key.iter().all(|name| {
                table
                    .columns
                    .iter()
                    .any(|column| column.name == *name && !column.edit.is_nullable)
            })
    };
    let usable: Vec<&Vec<String>> = table.keys.iter().filter(is_usable).collect();
    let key = usable
        .iter()
        .find(|key| key.iter().all(|name| seen.contains(name)))
        .map(|key| (*key).clone())
        .or_else(|| shows_row_id.then(|| vec!["rowid".to_string()]));
    let Some(key) = key else {
        return Editability::ReadOnly(match usable.first() {
            Some(key) => format!(
                "To edit the rows, the result must show the key of the table: {}.",
                key.join(", ")
            ),
            None => "The table has no primary key and no unique key without NULL values, so Feather cannot tell its rows apart.".to_string(),
        });
    };
    for column in &mut columns {
        column.is_key = key.contains(&column.name);
    }
    Editability::Editable(Arc::new(EditTarget {
        engine,
        schema: table.schema,
        table: table.name,
        columns,
        is_transactional: table.is_transactional,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(result_index: usize, name: &str, type_name: &str, class: ValueClass) -> EditColumn {
        EditColumn {
            result_index,
            name: name.into(),
            type_name: type_name.into(),
            is_key: result_index == 0,
            is_nullable: result_index != 0,
            default: None,
            is_auto_increment: result_index == 0,
            is_generated: false,
            is_binary: false,
            class,
        }
    }

    fn target(engine: Engine) -> EditTarget {
        EditTarget {
            engine,
            schema: Some("shop".into()),
            table: "items".into(),
            columns: vec![
                column(0, "id", "bigint", ValueClass::Integer),
                column(1, "name", "text", ValueClass::Text),
            ],
            is_transactional: true,
        }
    }

    fn update() -> RowChange {
        RowChange::Update {
            row: vec![CellValue::text("5"), CellValue::text("it's")],
            values: vec![(1, NewValue::Text("new".into()))],
        }
    }

    #[test]
    fn an_update_compares_what_the_user_saw() {
        let query = change_query(&target(Engine::PostgreSql), &update()).unwrap();
        assert_eq!(
            query.sql,
            "UPDATE \"shop\".\"items\" SET \"name\" = $1::text::text \
             WHERE \"id\" = $2::text::bigint \
             AND (CASE WHEN \"name\" IS DISTINCT FROM NULL THEN pg_catalog.format('%s', \"name\") END) \
             COLLATE \"C\" IS NOT DISTINCT FROM $3::text \
             RETURNING (CASE WHEN \"id\" IS DISTINCT FROM NULL THEN pg_catalog.format('%s', \"id\") END), \
             (CASE WHEN \"name\" IS DISTINCT FROM NULL THEN pg_catalog.format('%s', \"name\") END)"
        );
        assert_eq!(
            query.parameters,
            [
                Parameter::Text("new".into()),
                Parameter::Text("5".into()),
                Parameter::Text("it's".into()),
            ]
        );

        let query = change_query(&target(Engine::MySql), &update()).unwrap();
        assert_eq!(
            query.sql,
            "UPDATE `shop`.`items` SET `name` = ? WHERE `id` = ? \
             AND CAST(CAST(`name` AS CHAR CHARACTER SET utf8mb4) AS BINARY) <=> CAST(? AS BINARY)"
        );
        // A number as a text would be compared as a float, which has too few digits.
        assert_eq!(query.parameters.get(1), Some(&Parameter::Integer(5)));

        let query = change_query(&target(Engine::Sqlite), &update()).unwrap();
        assert_eq!(
            query.sql,
            "UPDATE \"shop\".\"items\" SET \"name\" = ?1 WHERE \"id\" = ?2 \
             AND \"name\" COLLATE BINARY IS ?3 RETURNING \"id\", \"name\""
        );
    }

    #[test]
    fn null_empty_and_default_are_three_things() {
        let insert = |value| RowChange::Insert {
            values: vec![(1, value)],
        };
        let mysql = target(Engine::MySql);
        let sql = |change: &RowChange| {
            let query = change_query(&mysql, change).unwrap();
            (query.sql, query.parameters)
        };
        assert_eq!(
            sql(&insert(NewValue::Null)),
            (
                "INSERT INTO `shop`.`items` (`name`) VALUES (NULL)".into(),
                vec![]
            )
        );
        assert_eq!(
            sql(&insert(NewValue::Text(String::new()))),
            (
                "INSERT INTO `shop`.`items` (`name`) VALUES (?)".into(),
                vec![Parameter::Text(String::new())]
            )
        );
        assert_eq!(
            sql(&insert(NewValue::Default)),
            ("INSERT INTO `shop`.`items` () VALUES ()".into(), vec![])
        );
        let update = RowChange::Update {
            row: vec![CellValue::text("5"), CellValue::Null],
            values: vec![(1, NewValue::Default)],
        };
        assert_eq!(
            sql(&update).0,
            "UPDATE `shop`.`items` SET `name` = DEFAULT WHERE `id` = ? AND `name` IS NULL"
        );
    }

    #[test]
    fn the_preview_can_be_read() {
        let changes = [
            update(),
            RowChange::Insert {
                values: vec![(0, NewValue::Text("6".into())), (1, NewValue::Null)],
            },
            RowChange::Delete {
                row: vec![CellValue::text("7"), CellValue::Null],
            },
        ];
        assert_eq!(
            preview(&target(Engine::PostgreSql), &changes).unwrap(),
            "UPDATE shop.items SET name = 'new' WHERE id = 5 AND name = 'it''s';\n\
             INSERT INTO shop.items (id, name) VALUES (6, NULL);\n\
             DELETE FROM shop.items WHERE id = 7 AND name IS NULL;"
        );
    }

    #[test]
    fn a_value_that_was_not_loaded_whole_is_not_written_over() {
        let truncated = CellValue::Truncated {
            preview: "a".into(),
            length: 9,
            is_binary: false,
        };
        let change = RowChange::Update {
            row: vec![CellValue::text("5"), truncated.clone()],
            values: vec![(1, NewValue::Null)],
        };
        assert!(change_query(&target(Engine::PostgreSql), &change).is_err());
        let change = RowChange::Delete {
            row: vec![CellValue::text("5"), truncated],
        };
        assert!(
            change_query(&target(Engine::Sqlite), &change)
                .unwrap()
                .sql
                .starts_with("DELETE FROM \"shop\".\"items\" WHERE \"id\" = ?1 RETURNING")
        );
    }

    #[test]
    fn a_row_without_a_key_value_cannot_be_changed() {
        let change = RowChange::Delete {
            row: vec![CellValue::Null, CellValue::Null],
        };
        for engine in Engine::ALL {
            assert!(change_query(&target(engine), &change).is_err());
        }
    }

    #[test]
    fn mysql_finds_a_written_row_again() {
        let mysql = target(Engine::MySql);
        let insert = RowChange::Insert {
            values: vec![(1, NewValue::Text("a".into()))],
        };
        assert_eq!(
            changed_row_text_query(&mysql, &insert, Some(9)).as_deref(),
            Some("SELECT `id`, `name` FROM `shop`.`items` WHERE `id` = 9")
        );
        assert_eq!(changed_row_text_query(&mysql, &insert, None), None);
        let moved = RowChange::Update {
            row: vec![CellValue::text("5"), CellValue::Null],
            values: vec![(0, NewValue::Text("6".into()))],
        };
        assert_eq!(
            changed_row_text_query(&mysql, &moved, None).as_deref(),
            Some("SELECT `id`, `name` FROM `shop`.`items` WHERE `id` = 6")
        );
    }

    #[test]
    fn wrong_numbers_are_refused_before_mysql_changes_them() {
        let change = RowChange::Insert {
            values: vec![(0, NewValue::Text("12x".into()))],
        };
        assert!(change_query(&target(Engine::MySql), &change).is_err());
        let mut bits = target(Engine::MySql);
        bits.columns = vec![column(0, "b", "bit(3)", ValueClass::Bit)];
        let change = RowChange::Insert {
            values: vec![(0, NewValue::Text("101".into()))],
        };
        assert_eq!(
            change_query(&bits, &change).unwrap().parameters,
            [Parameter::Unsigned(5)]
        );
    }

    #[test]
    fn keys_with_an_expression_are_left_out() {
        let row = |index: &str, column: Option<&str>| {
            TextRow(vec![Some(index.into()), column.map(str::to_string)])
        };
        assert_eq!(
            group_keys(&[
                row("a", Some("x")),
                row("a", Some("y")),
                row("b", None),
                row("b", Some("z")),
                row("c", Some("z")),
            ]),
            [
                vec!["x".to_string(), "y".to_string()],
                vec!["z".to_string()]
            ]
        );
    }
}
