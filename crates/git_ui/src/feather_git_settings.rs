//! Feather: the settings of version control that the original editor does not have.

use settings::{
    CreatedFiles, DeletedFiles, ProtectedBranches, RegisterSetting, Settings, SettingsContent,
};

#[derive(Clone, Debug, RegisterSetting)]
pub struct FeatherGitSettings {
    pub when_files_are_created: CreatedFiles,
    pub when_files_are_deleted: DeletedFiles,
    /// Names and patterns of the branches that a forced push must not overwrite.
    pub protected_branches: Vec<String>,
}

impl Settings for FeatherGitSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let git = content.git.as_ref();
        let protected_branches: ProtectedBranches = git
            .and_then(|git| git.protected_branches.clone())
            .unwrap_or_default();
        Self {
            when_files_are_created: git
                .and_then(|git| git.when_files_are_created)
                .unwrap_or_default(),
            when_files_are_deleted: git
                .and_then(|git| git.when_files_are_deleted)
                .unwrap_or_default(),
            protected_branches: protected_branches.patterns().map(str::to_string).collect(),
        }
    }
}
