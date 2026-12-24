//! Talks to PostgreSQL, MySQL, MariaDB and SQLite, without a user interface.
//!
//! Statements, passwords, connection strings and values never go into a log from here.

mod browse;
mod completion;
mod connection;
pub mod credentials;
mod data_sources;
mod ddl;
mod delimited;
mod diagram;
mod edits;
mod engine;
mod error;
mod export;
mod jdbc;
mod lexer;
mod mysql;
mod network;
mod parameters;
mod plan;
mod postgres;
pub mod schema;
mod settings;
mod sqlite;
mod ssh;
mod statements;
mod tls;
mod value;

pub use browse::{
    Comparison, PageQuery, condition, count_rows, is_single_read, one_of, order_list,
    statement_page, table_page,
};
pub use completion::{CompletionItem, CompletionKind, Completions, complete};
pub use connection::{
    CancelHandle, Connection, Execution, ExecutionEvent, Limit, Notice, ResultSet, ResultSummary,
    RunOptions, ServerInfo, Submission, TransactionMode, TransactionState, Unconfirmed,
    test_connection,
};
pub use data_sources::{
    DataSource, DataSourceDocuments, DataSourceStore, DialectMapping, Support, dialect_mappings,
    dialect_of_file, set_dialect,
};
pub use ddl::{
    ForeignKey, NewColumn, SchemaChange, copied_columns, copied_value, foreign_keys,
    related_condition, row_count, schema_foreign_keys, statement as change_statement,
};
pub use delimited::{Field, parse_delimited};
pub use diagram::{
    DIAGRAM_HEADER_HEIGHT, DIAGRAM_ROW_HEIGHT, Diagram, DiagramColumn, DiagramRelation,
    DiagramTable, read_diagram,
};
pub use edits::{
    ConflictKind, EditColumn, EditTarget, Editability, NewValue, RowChange, RowConflict,
    SubmitError, SubmittedRow, browse_statement, preview,
};
pub use engine::Engine;
pub use error::{DatabaseError, ErrorKind};
pub use export::{CsvOptions, CsvQuoting, ExportFormat, export_to_file, render_rows};
pub use jdbc::{JdbcUrl, UnsupportedUrl};
pub use parameters::{Bound, Placeholder, bind, placeholders, value_literal};
pub use plan::{
    PlanNode, analyze_refusal, analyze_statement, explain_statement, read_analysis, read_plan,
};
pub use schema::{SchemaCache, SchemaSnapshot};
pub use settings::{
    ConnectionSettings, DEFAULT_CONNECT_TIMEOUT, DEFAULT_KEEP_ALIVE, HostAddress, Location,
    Password, SshSettings, TlsMode, TlsSettings,
};
pub use statements::{
    Classification, Danger, StatementKind, StatementRange, TransactionAction, classify,
    split_statements, statement_at,
};
pub use value::{CellValue, ColumnOrigin, ResultColumn, Row};
