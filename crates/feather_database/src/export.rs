//! Writes results as CSV, TSV, JSON or SQL, into a file straight from the database, or into a text
//! for the clipboard.

use crate::{
    CellValue, Connection, DatabaseError, Engine, ErrorKind, ExecutionEvent, ResultColumn, Row,
    RunOptions,
    engine::{hexadecimal, is_plain_number},
    error::Result,
};
use std::{
    borrow::Cow,
    collections::HashSet,
    io::{self, BufWriter, Write},
    path::Path,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Csv(CsvOptions),
    /// The text format of PostgreSQL's COPY and of `mysql --batch`: a tab, a line break and a
    /// backslash inside a value are escaped, and NULL is `\N`.
    Tsv {
        has_header: bool,
    },
    /// An array with one object for each row.
    Json,
    Inserts {
        engine: Engine,
        schema: Option<String>,
        table: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CsvOptions {
    pub separator: char,
    pub quoting: CsvQuoting,
    pub has_header: bool,
    /// What stands for NULL. A value with the same text gets quotes, so that the two stay apart.
    pub null_text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CsvQuoting {
    WhenNeeded,
    /// Everything but NULL.
    Always,
}

impl Default for CsvOptions {
    fn default() -> Self {
        Self {
            separator: ',',
            quoting: CsvQuoting::WhenNeeded,
            has_header: true,
            null_text: String::new(),
        }
    }
}

/// Runs the statement again and writes all of its rows, without the limits of the grid. The file
/// appears when it is complete: dropping the future cancels the statement and leaves nothing
/// behind. An existing file is replaced. Returns the number of rows, and tells it to `progress` in
/// between. Writing blocks, so run this on a background thread.
pub async fn export_to_file(
    connection: &Connection,
    statement: String,
    format: &ExportFormat,
    path: &Path,
    mut progress: impl FnMut(usize),
) -> Result<usize> {
    let failed = |error: io::Error| DatabaseError::local("Writing the file", error);
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    // The temporary file deletes itself when it is dropped.
    let mut file = tempfile::Builder::new()
        .prefix(".feather-export-")
        .tempfile_in(directory)
        .map_err(failed)?;
    let mut execution = connection
        .execute(vec![statement], RunOptions::unlimited())
        .map_err(|_| {
            DatabaseError::new(
                ErrorKind::Unsupported,
                "Feather does not export the result of a statement that can delete data.",
            )
        })?;
    let mut count = 0;
    {
        let mut writer = None;
        let mut buffer = BufWriter::new(file.as_file_mut());
        loop {
            match execution.next().await {
                Some(ExecutionEvent::Columns { columns, .. }) => {
                    if writer.is_some() {
                        return Err(DatabaseError::new(
                            ErrorKind::Unsupported,
                            "The statement has more than one result, and a file holds only one.",
                        ));
                    }
                    let mut new = RowWriter::new(format, &columns);
                    new.start(&mut buffer).map_err(failed)?;
                    writer = Some(new);
                }
                Some(ExecutionEvent::Rows { rows, .. }) => {
                    if let Some(writer) = &mut writer {
                        for row in &rows {
                            writer.row(&mut buffer, row).map_err(failed)?;
                        }
                    }
                    count += rows.len();
                    progress(count);
                }
                Some(ExecutionEvent::StatementFailed { error, .. }) => return Err(error),
                Some(ExecutionEvent::Finished { .. }) => break,
                Some(
                    ExecutionEvent::StatementStarted { .. }
                    | ExecutionEvent::Notice { .. }
                    | ExecutionEvent::ResultFinished { .. }
                    | ExecutionEvent::StatementFinished { .. },
                ) => {}
                None => return Err(DatabaseError::connection_lost()),
            }
        }
        let Some(writer) = writer else {
            return Err(DatabaseError::new(
                ErrorKind::Unsupported,
                "The statement returns no rows, so there is nothing to export.",
            ));
        };
        writer.finish(&mut buffer).map_err(failed)?;
        buffer.flush().map_err(failed)?;
    }
    file.as_file().sync_all().map_err(failed)?;
    file.persist(path).map_err(|error| failed(error.error))?;
    Ok(count)
}

/// Selected rows as text, for the clipboard.
pub fn render_rows(
    format: &ExportFormat,
    columns: &[ResultColumn],
    rows: &[Row],
) -> Result<String> {
    let mut text = Vec::new();
    let mut write = || -> io::Result<()> {
        let mut writer = RowWriter::new(format, columns);
        writer.start(&mut text)?;
        for row in rows {
            writer.row(&mut text, row)?;
        }
        writer.finish(&mut text)
    };
    write().map_err(|error| DatabaseError::local("Copying the rows", error))?;
    String::from_utf8(text).map_err(|error| DatabaseError::local("Copying the rows", error))
}

struct RowWriter<'a> {
    format: &'a ExportFormat,
    columns: Vec<Column>,
    /// What each row starts with: the part of an INSERT before the values.
    prefix: String,
    is_first: bool,
}

struct Column {
    name: String,
    is_numeric: bool,
    is_json: bool,
    is_boolean: bool,
}

impl<'a> RowWriter<'a> {
    fn new(format: &'a ExportFormat, columns: &[ResultColumn]) -> Self {
        let mut seen = HashSet::new();
        let columns: Vec<Column> = columns
            .iter()
            .map(|column| {
                let mut name = column.name.to_string();
                // An object of JSON cannot have the same name twice.
                if *format == ExportFormat::Json {
                    let mut number = 2;
                    while !seen.insert(name.clone()) {
                        name = format!("{}_{number}", column.name);
                        number += 1;
                    }
                }
                Column {
                    name,
                    is_numeric: column.is_numeric,
                    is_json: column.is_json,
                    is_boolean: column.is_boolean,
                }
            })
            .collect();
        let prefix = match format {
            ExportFormat::Inserts {
                engine,
                schema,
                table,
            } => {
                let names: Vec<String> = columns
                    .iter()
                    .map(|column| engine.quote_identifier(&column.name))
                    .collect();
                format!(
                    "INSERT INTO {} ({}) VALUES ",
                    engine.table_name(schema.as_deref(), table),
                    names.join(", ")
                )
            }
            ExportFormat::Csv(_) | ExportFormat::Tsv { .. } | ExportFormat::Json => String::new(),
        };
        Self {
            format,
            columns,
            prefix,
            is_first: true,
        }
    }

    fn start(&mut self, output: &mut impl Write) -> io::Result<()> {
        match self.format {
            ExportFormat::Csv(options) if options.has_header => {
                let names: Vec<String> = self
                    .columns
                    .iter()
                    .map(|column| csv_field(&column.name, options))
                    .collect();
                write!(output, "{}\r\n", self.join(&names, options.separator))
            }
            ExportFormat::Tsv { has_header: true } => {
                let names: Vec<String> = self
                    .columns
                    .iter()
                    .map(|column| tsv_field(&column.name))
                    .collect();
                writeln!(output, "{}", names.join("\t"))
            }
            ExportFormat::Json => write!(output, "["),
            ExportFormat::Csv(_) | ExportFormat::Tsv { .. } | ExportFormat::Inserts { .. } => {
                Ok(())
            }
        }
    }

    fn join(&self, fields: &[String], separator: char) -> String {
        let mut buffer = [0; 4];
        let separator: &str = separator.encode_utf8(&mut buffer);
        fields.join(separator)
    }

    fn row(&mut self, output: &mut impl Write, row: &Row) -> io::Result<()> {
        let is_first = std::mem::replace(&mut self.is_first, false);
        let values = self.columns.iter().zip(row);
        match self.format {
            ExportFormat::Csv(options) => {
                let fields: Vec<String> = values
                    .map(|(_, value)| match exported_text(value) {
                        Some(text) => csv_field(&text, options),
                        None => options.null_text.clone(),
                    })
                    .collect();
                write!(output, "{}\r\n", self.join(&fields, options.separator))
            }
            ExportFormat::Tsv { .. } => {
                let fields: Vec<String> = values
                    .map(|(_, value)| match exported_text(value) {
                        Some(text) => tsv_field(&text),
                        None => "\\N".to_string(),
                    })
                    .collect();
                writeln!(output, "{}", fields.join("\t"))
            }
            ExportFormat::Json => {
                write!(output, "{}\n  {{", if is_first { "" } else { "," })?;
                for (index, (column, value)) in values.enumerate() {
                    write!(
                        output,
                        "{}{}: {}",
                        if index == 0 { "" } else { ", " },
                        json_text(&column.name)?,
                        json_value(column, value)?
                    )?;
                }
                write!(output, "}}")
            }
            ExportFormat::Inserts { engine, .. } => {
                let literals: Vec<String> = values
                    .map(|(column, value)| sql_literal(*engine, column, value))
                    .collect();
                writeln!(output, "{}({});", self.prefix, literals.join(", "))
            }
        }
    }

    fn finish(&self, output: &mut impl Write) -> io::Result<()> {
        match self.format {
            ExportFormat::Json if self.is_first => writeln!(output, "]"),
            ExportFormat::Json => writeln!(output, "\n]"),
            ExportFormat::Csv(_) | ExportFormat::Tsv { .. } | ExportFormat::Inserts { .. } => {
                Ok(())
            }
        }
    }
}

/// `None` for NULL.
fn exported_text(value: &CellValue) -> Option<Cow<'_, str>> {
    value.display()
}

fn csv_field(text: &str, options: &CsvOptions) -> String {
    let needs_quotes = options.quoting == CsvQuoting::Always
        || text == options.null_text
        || text.contains(['"', '\r', '\n', options.separator])
        // Many readers cut these off.
        || text.starts_with(' ')
        || text.ends_with(' ');
    if needs_quotes {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

fn tsv_field(text: &str) -> String {
    let mut field = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\\' => field.push_str("\\\\"),
            '\t' => field.push_str("\\t"),
            '\n' => field.push_str("\\n"),
            '\r' => field.push_str("\\r"),
            other => field.push(other),
        }
    }
    field
}

fn json_text(text: &str) -> io::Result<String> {
    serde_json::to_string(text).map_err(io::Error::from)
}

fn json_value(column: &Column, value: &CellValue) -> io::Result<String> {
    Ok(match value {
        CellValue::Null => "null".to_string(),
        CellValue::Number(text) if is_plain_number(text) => text.to_string(),
        CellValue::Text(text) if column.is_numeric && is_plain_number(text) => text.to_string(),
        // The database has checked it, and its numbers can have more digits than Rust's.
        CellValue::Text(text)
            if column.is_json
                && serde_json::from_str::<&serde_json::value::RawValue>(text).is_ok() =>
        {
            text.to_string()
        }
        CellValue::Text(text) if column.is_boolean && &**text == "t" => "true".to_string(),
        CellValue::Text(text) if column.is_boolean && &**text == "f" => "false".to_string(),
        value => json_text(&exported_text(value).unwrap_or_default())?,
    })
}

fn sql_literal(engine: Engine, column: &Column, value: &CellValue) -> String {
    match value {
        CellValue::Null => "NULL".to_string(),
        CellValue::Number(text) => text.to_string(),
        CellValue::Text(text) if column.is_numeric && is_plain_number(text) => text.to_string(),
        CellValue::Text(text) => engine.string_literal(text),
        CellValue::Binary(bytes) if engine == Engine::PostgreSql => {
            // Without a cast, so that the text also fits into a column of another type.
            format!("'\\x{}'", hexadecimal(bytes))
        }
        CellValue::Binary(bytes) => engine.binary_literal(bytes),
        CellValue::Truncated { preview, .. } => engine.string_literal(preview),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn columns() -> Vec<ResultColumn> {
        let mut id = ResultColumn::new("id");
        id.is_numeric = true;
        vec![id, ResultColumn::new("na\"me")]
    }

    fn rows() -> Vec<Row> {
        vec![
            vec![CellValue::text("1"), CellValue::text("a,b\n\"c\"")],
            vec![CellValue::text("2"), CellValue::Null],
            vec![CellValue::text("3"), CellValue::text("")],
        ]
    }

    fn render(format: &ExportFormat) -> String {
        render_rows(format, &columns(), &rows()).unwrap()
    }

    #[test]
    fn csv_keeps_null_and_empty_apart() {
        assert_eq!(
            render(&ExportFormat::Csv(CsvOptions::default())),
            "id,\"na\"\"me\"\r\n1,\"a,b\n\"\"c\"\"\"\r\n2,\r\n3,\"\"\r\n"
        );
        assert_eq!(
            render(&ExportFormat::Csv(CsvOptions {
                separator: ';',
                quoting: CsvQuoting::Always,
                has_header: false,
                null_text: "NULL".into(),
            })),
            "\"1\";\"a,b\n\"\"c\"\"\"\r\n\"2\";NULL\r\n\"3\";\"\"\r\n"
        );
        let options = CsvOptions {
            null_text: "NULL".into(),
            ..CsvOptions::default()
        };
        assert_eq!(csv_field("NULL", &options), "\"NULL\"");
        assert_eq!(csv_field(" a", &options), "\" a\"");
        assert_eq!(csv_field("a b", &options), "a b");
    }

    #[test]
    fn tsv_escapes_what_would_break_a_line() {
        assert_eq!(
            render(&ExportFormat::Tsv { has_header: true }),
            "id\tna\"me\n1\ta,b\\n\"c\"\n2\t\\N\n3\t\n"
        );
        assert_eq!(tsv_field("a\tb\\N"), "a\\tb\\\\N");
    }

    #[test]
    fn json_can_be_read_again() {
        let text = render(&ExportFormat::Json);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&text).unwrap(),
            serde_json::json!([
                {"id": 1, "na\"me": "a,b\n\"c\""},
                {"id": 2, "na\"me": null},
                {"id": 3, "na\"me": ""},
            ])
        );
        assert_eq!(
            render_rows(&ExportFormat::Json, &columns(), &[]).unwrap(),
            "[]\n"
        );

        let mut json = ResultColumn::new("a");
        json.is_json = true;
        let mut boolean = ResultColumn::new("a");
        boolean.is_boolean = true;
        let text = render_rows(
            &ExportFormat::Json,
            &[json, boolean],
            &[vec![
                CellValue::text("{\"n\": 12345678901234567890.123}"),
                CellValue::text("t"),
            ]],
        )
        .unwrap();
        assert_eq!(
            text,
            "[\n  {\"a\": {\"n\": 12345678901234567890.123}, \"a_2\": true}\n]\n"
        );
    }

    #[test]
    fn inserts_run_on_their_engine() {
        let format = ExportFormat::Inserts {
            engine: Engine::MySql,
            schema: None,
            table: "t".into(),
        };
        assert_eq!(
            render_rows(
                &format,
                &columns(),
                &[
                    vec![CellValue::text("1"), CellValue::text("it's")],
                    vec![CellValue::Null, CellValue::Binary([1, 2].as_slice().into()),]
                ]
            )
            .unwrap(),
            "INSERT INTO `t` (`id`, `na\"me`) VALUES (1, 'it''s');\n\
             INSERT INTO `t` (`id`, `na\"me`) VALUES (NULL, X'0102');\n"
        );
    }
}
