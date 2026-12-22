//! Feather: which folder of a project holds its settings.

use gpui::{App, Global};
use util::rel_path::RelPath;

const IDEA_FOLDER: &str = ".idea";
/// JetBrains IDEs fill these with their own copies of file contents. Nothing here reads them.
const UNWALKED_IDEA_FOLDERS: &[&str] = &["shelf", "httpRequests", "dataSources", "queries"];

/// The app sets [`ProjectFolder::Idea`] once at start. Without that the folder is `.zed`, on which
/// upstream's tests rely. It is a global of the app and not of the process, so tests that run side
/// by side in one process can differ.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProjectFolder {
    #[default]
    Zed,
    Idea,
}

impl Global for ProjectFolder {}

impl ProjectFolder {
    pub fn get(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_default()
    }

    /// The file with the project's settings, for texts that the user reads.
    pub fn settings_file(self) -> &'static str {
        match self {
            Self::Zed => ".zed/settings.json",
            Self::Idea => ".idea/feather.xml",
        }
    }

    /// The name of the file with the project's debug configurations, for labels.
    pub fn debug_file_name(self) -> &'static str {
        match self {
            Self::Zed => "debug.json",
            Self::Idea => "feather.xml",
        }
    }

    /// Whether a directory is scanned even when Git ignores it.
    pub fn is_force_scanned(self, directory: &RelPath) -> bool {
        match self {
            Self::Zed => directory.file_name() == Some(paths::local_settings_folder_name()),
            Self::Idea => {
                directory.components().next() == Some(IDEA_FOLDER) && !self.is_unwalked(directory)
            }
        }
    }

    /// Whether a directory stays unloaded until the user expands it.
    pub fn is_unwalked(self, directory: &RelPath) -> bool {
        let mut components = directory.components();
        self == Self::Idea
            && components.next() == Some(IDEA_FOLDER)
            && components.any(|component| UNWALKED_IDEA_FOLDERS.contains(&component))
    }

    /// Whether a directory name is that of either folder.
    pub fn is_name(name: &str) -> bool {
        name == paths::local_settings_folder_name() || name == IDEA_FOLDER
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel_path(path: &str) -> &RelPath {
        RelPath::from_unix_str(path).unwrap()
    }

    #[test]
    fn idea_is_scanned_without_its_bulky_folders() {
        let idea = ProjectFolder::Idea;
        for directory in [".idea", ".idea/codeStyles", ".idea/.idea.App/.idea"] {
            assert!(idea.is_force_scanned(rel_path(directory)), "{directory}");
            assert!(!idea.is_unwalked(rel_path(directory)), "{directory}");
        }
        for directory in [".idea/shelf", ".idea/.idea.App/.idea/shelf/change"] {
            assert!(!idea.is_force_scanned(rel_path(directory)), "{directory}");
            assert!(idea.is_unwalked(rel_path(directory)), "{directory}");
        }
        for directory in ["", ".zed", "shelf", "nested/.idea"] {
            assert!(!idea.is_force_scanned(rel_path(directory)), "{directory}");
            assert!(!idea.is_unwalked(rel_path(directory)), "{directory}");
        }
    }

    #[test]
    fn zed_is_the_default() {
        let folder = ProjectFolder::default();
        assert!(folder.is_force_scanned(rel_path("nested/.zed")));
        assert!(!folder.is_force_scanned(rel_path(".idea")));
        assert!(!folder.is_unwalked(rel_path(".idea/shelf")));
    }
}
