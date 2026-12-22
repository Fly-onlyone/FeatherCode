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
