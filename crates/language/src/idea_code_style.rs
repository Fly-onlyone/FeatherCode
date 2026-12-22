//! Feather: the code style of a project's `.idea/codeStyles`. It ranks above the settings and below
//! `.editorconfig`, as in JetBrains IDEs.

use crate::{LanguageName, language_settings::LanguageSettings};
use collections::HashMap;
use gpui::{App, BorrowAppContext as _, Global};
use settings::{SettingsStore, WorktreeId};
use std::num::NonZeroU32;
use util::rel_path::RelPath;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodeStyle {
    pub indent_size: Option<NonZeroU32>,
    pub tab_size: Option<NonZeroU32>,
    pub use_tabs: Option<bool>,
    pub right_margin: Option<NonZeroU32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectCodeStyle {
    /// Every language that has a code style of its own in JetBrains IDEs. Such a language never
    /// falls back to `file_types` or `other_files`.
    pub languages: HashMap<LanguageName, CodeStyle>,
    /// By file extension.
    pub file_types: HashMap<String, CodeStyle>,
    pub other_files: CodeStyle,
}

#[derive(Default)]
struct ProjectCodeStyles(HashMap<WorktreeId, ProjectCodeStyle>);

impl Global for ProjectCodeStyles {}

impl ProjectCodeStyle {
    pub fn set(worktree_id: WorktreeId, style: Option<Self>, cx: &mut App) {
        let styles = &mut cx.default_global::<ProjectCodeStyles>().0;
        let changed = match style {
            Some(style) => styles.insert(worktree_id, style.clone()) != Some(style),
            None => styles.remove(&worktree_id).is_some(),
        };
        if changed {
            // Everything that caches language settings observes the settings store.
            cx.update_global::<SettingsStore, _>(|_, _| {});
        }
    }

    pub(crate) fn get(worktree_id: WorktreeId, cx: &App) -> Option<&Self> {
        cx.try_global::<ProjectCodeStyles>()?.0.get(&worktree_id)
    }

    fn style_for(&self, path: &RelPath, language_name: Option<&LanguageName>) -> CodeStyle {
        language_name
            .and_then(|name| self.languages.get(name))
            .or_else(|| self.file_types.get(path.extension()?))
            .copied()
            .unwrap_or(self.other_files)
    }

    pub(crate) fn merge_into(
        &self,
        settings: &mut LanguageSettings,
        path: &RelPath,
        language_name: Option<&LanguageName>,
    ) {
        let style = self.style_for(path, language_name);
        if let Some(use_tabs) = style.use_tabs {
            settings.hard_tabs = use_tabs;
        }
        // The editor has one number for the width of an indent and of a tab character. With tabs
        // both are the tab, and with spaces only the indent is visible.
        let width = if settings.hard_tabs {
            style.tab_size.or(style.indent_size)
        } else {
            style.indent_size
        };
        if let Some(width) = width {
            settings.tab_size = width;
        }
        if let Some(right_margin) = style.right_margin {
            settings.preferred_line_length = right_margin.get();
        }
    }
}
