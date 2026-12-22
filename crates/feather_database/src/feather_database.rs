//! Talks to PostgreSQL, MySQL, MariaDB and SQLite, without a user interface.
//!
//! Statements, passwords, connection strings and values never go into a log from here.

mod completion;
mod connection;
pub mod credentials;
mod data_sources;
mod edits;
mod engine;
mod error;
mod export;
mod jdbc;
mod lexer;
mod mysql;
mod network;
mod postgres;
pub mod schema;
mod settings;
mod sqlite;
mod ssh;
mod statements;
mod tls;
mod value;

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
pub use edits::{
    ConflictKind, EditColumn, EditTarget, Editability, NewValue, RowChange, RowConflict,
    SubmitError, SubmittedRow, browse_statement, preview,
};
pub use engine::Engine;
pub use error::{DatabaseError, ErrorKind};
pub use export::{CsvOptions, CsvQuoting, ExportFormat, export_to_file, render_rows};
pub use jdbc::{JdbcUrl, UnsupportedUrl};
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
