//! Takes over the keymap, the editor colour scheme and the density of an installed JetBrains IDE.
//! Nothing is written before the user confirms what the dialog shows.

mod color_scheme;
mod counterparts;
mod discovery;
mod import_modal;
mod keymap;
mod plan;
mod user_keymap;

#[cfg(test)]
mod tests;

use std::{path::PathBuf, sync::Arc};

use anyhow::{Context as _, Result, anyhow};
use fs::Fs;
use gpui::{App, AsyncApp, Global, actions};
use settings::{
    BaseKeymap, BaseKeymapContent, Settings as _, UiDensity, update_settings_file_with_completion,
};
use theme::{SystemAppearance, ThemeRegistry};
use theme_settings::{ThemeSelection, ThemeSettings};
use util::ResultExt as _;
use workspace::Workspace;

use crate::{
    color_scheme::ThemeImport, discovery::Ide, import_modal::ImportModal, plan::KeymapPlan,
};

actions!(
    zed,
    [
        /// Takes over the keymap, the editor colors and the UI density of an installed JetBrains IDE.
        ImportJetbrainsSettings
    ]
);

/// Whether something was imported since the start, for the check mark on the welcome page.
#[derive(Clone, Copy, Default)]
pub struct JetbrainsImportState {
    pub imported: bool,
}

impl Global for JetbrainsImportState {}

impl JetbrainsImportState {
    pub fn global(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_default()
    }
}

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace.register_action(|workspace, _: &ImportJetbrainsSettings, window, cx| {
            let fs = workspace.app_state().fs.clone();
            let handle = cx.weak_entity();
            workspace.toggle_modal(window, cx, |_window, cx| {
                ImportModal::new(fs, Places::of_this_computer(), handle, cx)
            });
        });
    })
    .detach();
}

/// What is read and written.
#[derive(Clone, Debug)]
struct Places {
    /// The folder that holds one folder for each installed IDE.
    jetbrains: Option<PathBuf>,
    keymap_file: PathBuf,
    /// The keymap file as it was before the first import into it.
    keymap_backup: PathBuf,
    themes_dir: PathBuf,
}

impl Places {
    fn of_this_computer() -> Self {
        Self {
            jetbrains: std::env::var_os("APPDATA")
                .map(|folder| PathBuf::from(folder).join("JetBrains")),
            keymap_file: paths::keymap_file().clone(),
            keymap_backup: paths::config_dir().join("keymap_before_jetbrains_import.json"),
            themes_dir: paths::themes_dir().clone(),
        }
    }
}

#[derive(Debug)]
struct KeymapPreview {
    plan: KeymapPlan,
    /// The user's bindings on keys that the import binds too.
    same_keys: Vec<String>,
}

/// What an import from one IDE would do. An error says why a part cannot be imported.
#[derive(Debug)]
struct Preview {
    keymap: Result<KeymapPreview, String>,
    colors: Result<ThemeImport, String>,
    density: Result<UiDensity, String>,
}

impl Preview {
    /// The colors and the density are one choice. An IDE with a color scheme that is built into it
    /// still has a density.
    fn has_look(&self) -> bool {
        self.colors.is_ok() || self.density.is_ok()
    }
}

#[derive(Clone, Copy)]
struct Choices {
    keymap: bool,
    /// The editor colors and the density.
    look: bool,
}

/// The keymap file's text, and whether the file exists.
async fn read_user_keymap(fs: &dyn Fs, places: &Places) -> Result<(String, bool)> {
    if !fs.is_file(&places.keymap_file).await {
        return Ok((settings::initial_keymap_content().to_string(), false));
    }
    let contents = fs.load(&places.keymap_file).await?;
    Ok((contents, true))
}

async fn preview_keymap(fs: &dyn Fs, places: &Places, ide: &Ide) -> Result<KeymapPreview> {
    let active = ide
        .keymap
        .as_ref()
        .map_err(|error| anyhow!(error.clone()))?;
    let source = keymap::load_keymap(fs, &ide.directory, active.as_deref()).await?;
    let plan = plan::plan(&source)?;
    let (contents, _) = read_user_keymap(fs, places).await?;
    let same_keys = user_keymap::same_keys(&contents, &plan)?;
    Ok(KeymapPreview { plan, same_keys })
}

async fn preview_colors(fs: &dyn Fs, ide: &Ide) -> Result<ThemeImport> {
    let active = ide
        .color_scheme
        .as_ref()
        .map_err(|error| anyhow!(error.clone()))?
        .as_ref()
        .context("The IDE uses its own default color scheme, which is built into it.")?;
    let scheme = color_scheme::load_scheme(fs, &ide.directory, active)
        .await?
        .with_context(|| {
            format!(
                "The color scheme “{active}” is built into the IDE or a plugin, \
                so there is no file to read."
            )
        })?;
    color_scheme::theme_from_scheme(&scheme)
}

async fn load_preview(fs: &dyn Fs, places: &Places, ide: &Ide) -> Preview {
    Preview {
        keymap: preview_keymap(fs, places, ide)
            .await
            .map_err(|error| format!("{error:#}")),
        colors: preview_colors(fs, ide)
            .await
            .map_err(|error| format!("{error:#}")),
        density: ide.density.clone(),
    }
}

/// Writes what the user chose. All of it is worked out before the first file changes, so that a
/// broken file changes nothing.
async fn import(
    fs: Arc<dyn Fs>,
    places: &Places,
    preview: &Preview,
    choices: Choices,
    cx: &mut AsyncApp,
) -> Result<()> {
    let mut keymap_change = None;
    if choices.keymap {
        let preview = preview
            .keymap
            .as_ref()
            .map_err(|error| anyhow!(error.clone()))?;
        let (contents, existed) = read_user_keymap(fs.as_ref(), places).await?;
        let block = user_keymap::render_block(&preview.plan)?;
        if let Some(new_contents) = user_keymap::merge(&contents, block.as_ref())? {
            let backup = (existed && !user_keymap::has_block(&contents)).then_some(contents);
            keymap_change = Some((new_contents, backup));
        }
    }
    let (theme, density) = if choices.look {
        match (&preview.colors, &preview.density) {
            (Err(error), Err(_)) => return Err(anyhow!(error.clone())),
            (colors, density) => (
                colors.as_ref().ok().cloned(),
                density.as_ref().ok().copied(),
            ),
        }
    } else {
        (None, None)
    };

    if let Some((new_contents, backup)) = keymap_change {
        if let Some(folder) = places.keymap_file.parent() {
            fs.create_dir(folder).await?;
        }
        if let Some(backup) = backup {
            fs.atomic_write(places.keymap_backup.clone(), backup)
                .await
                .context("cannot keep a copy of keymap.json")?;
        }
        fs.atomic_write(places.keymap_file.clone(), new_contents)
            .await
            .context("cannot write keymap.json")?;
    }

    if let Some(theme) = &theme {
        fs.create_dir(&places.themes_dir).await?;
        let file = places.themes_dir.join(&theme.file_name);
        let unchanged = fs.is_file(&file).await && fs.load(&file).await? == theme.json;
        if !unchanged {
            fs.atomic_write(file, theme.json.clone())
                .await
                .context("cannot write the theme file")?;
        }
    }

    let update = cx.update(|cx| {
        // The theme is selected below, before the watcher of the themes folder has seen it.
        if let Some(theme) = &theme {
            theme_settings::load_user_theme(&ThemeRegistry::global(cx), theme.json.as_bytes())
                .log_err();
        }
        let set_base_keymap =
            choices.keymap && *BaseKeymap::get_global(cx) != BaseKeymap::JetBrains;
        let is_compact = ThemeSettings::get_global(cx).ui_density == theme::UiDensity::Compact;
        let density = density.filter(|density| (*density == UiDensity::Compact) != is_compact);
        if !set_base_keymap && theme.is_none() && density.is_none() {
            return None;
        }
        let selected = theme.map(|theme| (theme.name, theme.appearance));
        Some(update_settings_file_with_completion(
            fs.clone(),
            cx,
            move |content, cx| {
                if set_base_keymap {
                    content.base_keymap = Some(BaseKeymapContent::JetBrains);
                }
                if density.is_some() {
                    content.theme.ui_density = density;
                }
                let Some((name, appearance)) = selected else {
                    return;
                };
                // Without a choice of its own the file would get this theme for light and dark.
                if content.theme.theme.is_none() {
                    content.theme.theme = Some(match ThemeSettings::get_global(cx).theme.clone() {
                        ThemeSelection::Static(name) => settings::ThemeSelection::Static(name),
                        ThemeSelection::Dynamic { mode, light, dark } => {
                            settings::ThemeSelection::Dynamic { mode, light, dark }
                        }
                    });
                }
                theme_settings::set_theme(
                    content,
                    name,
                    appearance,
                    SystemAppearance::global(cx).0,
                );
            },
        ))
    });
    if let Some(update) = update {
        update.await.context("the settings were not saved")??;
    }
    Ok(())
}
