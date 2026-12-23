//! Finds the settings folders of the installed JetBrains IDEs and reads which keymap and which
//! colour scheme each one uses.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use feather_idea::{
    IdeaDocument,
    document::{element_children, find_component},
};
use fs::Fs;
use futures::StreamExt as _;
use settings::UiDensity;

#[derive(Clone, Debug)]
pub(crate) struct Ide {
    pub name: String,
    pub directory: PathBuf,
    version: (u32, u32),
    /// `None` when the IDE has not chosen one. An error says why the choice cannot be read.
    pub keymap: Result<Option<String>, String>,
    pub color_scheme: Result<Option<String>, String>,
    pub density: Result<UiDensity, String>,
}

/// The IDEs below `root`, newest first. A folder that does not exist holds none.
pub(crate) async fn find_ides(fs: &dyn Fs, root: &Path) -> Result<Vec<Ide>> {
    if !fs.is_dir(root).await {
        return Ok(Vec::new());
    }
    let mut entries = fs
        .read_dir(root)
        .await
        .with_context(|| format!("cannot list {}", root.display()))?;

    let mut ides = Vec::new();
    while let Some(entry) = entries.next().await {
        let directory = entry?;
        let Some((product, version)) = directory
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(split_folder_name)
        else {
            continue;
        };
        let options = directory.join("options");
        if !fs.is_dir(&options).await {
            continue;
        }

        let keymap = active_choice(
            fs,
            &[
                options.join("windows").join("keymap.xml"),
                options.join("keymap.xml"),
            ],
            "KeymapManager",
            "active_keymap",
        )
        .await;
        let color_scheme = active_choice(
            fs,
            &[
                options.join("windows").join("colors.scheme.xml"),
                options.join("colors.scheme.xml"),
            ],
            "EditorColorsManagerImpl",
            "global_color_scheme",
        )
        .await;
        let density = read_density(fs, &options.join("ui.lnf.xml")).await;

        ides.push(Ide {
            name: format!("{} {}.{}", display_name(&product), version.0, version.1),
            directory,
            version,
            keymap,
            color_scheme,
            density,
        });
    }

    ides.sort_by(|left, right| {
        right
            .version
            .cmp(&left.version)
            .then_with(|| left.name.cmp(&right.name))
    });
    Ok(ides)
}

/// `RustRover2026.3` is the product `RustRover` in version 2026.3.
fn split_folder_name(name: &str) -> Option<(String, (u32, u32))> {
    let start = name.find(|character: char| character.is_ascii_digit())?;
    let (product, version) = name.split_at(start);
    if product.is_empty()
        || !product
            .chars()
            .all(|character| character.is_ascii_alphabetic())
    {
        return None;
    }
    let (year, release) = version.split_once('.')?;
    if year.len() != 4 {
        return None;
    }
    Some((
        product.to_string(),
        (year.parse().ok()?, release.parse().ok()?),
    ))
}

fn display_name(product: &str) -> &str {
    match product {
        "IntelliJIdea" => "IntelliJ IDEA",
        "IdeaIC" => "IntelliJ IDEA Community",
        "PyCharmCE" => "PyCharm Community",
        other => other,
    }
}

async fn active_choice(
    fs: &dyn Fs,
    files: &[PathBuf],
    component: &str,
    element: &str,
) -> Result<Option<String>, String> {
    for file in files {
        if !fs.is_file(file).await {
            continue;
        }
        let name = read_choice(fs, file, component, element)
            .await
            .map_err(|error| format!("Cannot read {}: {error:#}", file.display()))?;
        if name.is_some() {
            return Ok(name);
        }
    }
    Ok(None)
}

async fn read_choice(
    fs: &dyn Fs,
    file: &Path,
    component: &str,
    element: &str,
) -> Result<Option<String>> {
    let document = IdeaDocument::parse(fs.load(file).await?)?;
    let tree = document.tree()?;
    let name = find_component(tree.root_element(), component).and_then(|component| {
        element_children(component)
            .find(|child| child.has_tag_name(element))
            .and_then(|child| child.attribute("name"))
    });
    Ok(name.map(str::to_string))
}

/// The IDE writes its density only when it is not the default one.
async fn read_density(fs: &dyn Fs, file: &Path) -> Result<UiDensity, String> {
    if !fs.is_file(file).await {
        return Ok(UiDensity::Default);
    }
    let read = async {
        let document = IdeaDocument::parse(fs.load(file).await?)?;
        let tree = document.tree()?;
        let is_compact =
            find_component(tree.root_element(), "UISettings").is_some_and(|component| {
                element_children(component).any(|child| {
                    child.has_tag_name("option")
                        && child.attribute("name") == Some("UI_DENSITY")
                        && child.attribute("value") == Some("COMPACT")
                })
            });
        anyhow::Ok(is_compact)
    };
    match read.await {
        Ok(true) => Ok(UiDensity::Compact),
        Ok(false) => Ok(UiDensity::Default),
        Err(error) => Err(format!("Cannot read {}: {error:#}", file.display())),
    }
}
