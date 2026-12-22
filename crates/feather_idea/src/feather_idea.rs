//! Reads the XML that JetBrains IDEs keep in `.idea`, and changes it without touching a byte that
//! Feather does not own. Text in, text out: the caller does all file system work.

pub mod code_style;
pub mod document;
pub mod feather;
pub mod paths;
pub mod project;
pub mod run_configuration;

pub use document::{ElementPath, IdeaDocument, NewElement, TextForm};
pub use roxmltree;

/// What a JetBrains IDE writes into the `.gitignore` of a new `.idea` folder.
pub const NEW_FOLDER_GITIGNORE: &str = "# Default ignored files
/shelf/
/workspace.xml
# Editor-based HTTP Client requests
/httpRequests/
# Ignored default folder with query files
/queries/
# Datasource local storage ignored files
/dataSources/
/dataSources.local.xml
";
