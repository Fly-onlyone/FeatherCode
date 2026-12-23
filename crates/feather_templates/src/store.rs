//! Where file templates are kept, in the layout of JetBrains IDEs: one file for each template in
//! `fileTemplates`, and `file.template.settings.xml` next to that folder for what a file cannot
//! say. The user has such a place in the configuration folder and a project in `.idea`.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result, anyhow, bail};
use feather_idea::{
    ElementPath, IdeaDocument, NewElement,
    document::{element_children, find_component},
    roxmltree::Node,
};
use fs::{CreateOptions, Fs, RemoveOptions, RenameOptions};
use futures::StreamExt as _;
use language::LineEnding;
use util::ResultExt as _;

use crate::create::check_file_component;

pub const TEMPLATES_FOLDER: &str = "fileTemplates";
pub const SETTINGS_FILE: &str = "file.template.settings.xml";

const SETTINGS_COMPONENT: &str = "ExportableFileTemplateSettings";
const SETTINGS_GROUP: &str = "default_templates";
/// What JetBrains puts between name and extension when the extension has a dot of its own.
const LONG_EXTENSION_DELIMITER: &str = "\u{0F0F}ext\u{0F0F}.";
/// Marks the further files of a template that creates several.
const CHILD_MARKER: &str = ".child.";
/// The ending that older versions of JetBrains IDEs add to every template file.
const OLD_ENDING: &str = ".ft";
const MAX_TEMPLATE_BYTES: u64 = 1024 * 1024;

const BUNDLED: &[(&str, &str, &str)] = &[
    ("HTML File", "html", HTML_FILE),
    ("JavaScript File", "js", "#[[$END$]]#\n"),
    ("Markdown Document", "md", "# ${NAME}\n\n#[[$END$]]#\n"),
    ("Python Script", "py", PYTHON_SCRIPT),
    ("Rust Module", "rs", "#[[$END$]]#\n"),
    ("Shell Script", "sh", SHELL_SCRIPT),
    ("TypeScript File", "ts", "#[[$END$]]#\n"),
];

const HTML_FILE: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>${NAME}</title>
</head>
<body>
#[[$END$]]#
</body>
</html>
"#;

const PYTHON_SCRIPT: &str = r#"def main():
    #[[$END$]]#pass


if __name__ == "__main__":
    main()
"#;

const SHELL_SCRIPT: &str = r#"#!/usr/bin/env bash
set -euo pipefail

#[[$END$]]#
"#;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TemplateKey {
    pub name: String,
    pub extension: String,
}

impl TemplateKey {
    pub fn new(name: impl Into<String>, extension: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            extension: extension.into(),
        }
    }

    /// Checks what a user typed as the name and extension of a template.
    pub fn parse(name: &str, extension: &str) -> Result<Self, String> {
        let name = name.trim();
        let extension = extension.trim().trim_start_matches('.');
        if name.is_empty() {
            return Err("Enter a name for the template".to_string());
        }
        if name.starts_with('.') || name.contains(CHILD_MARKER) {
            return Err(format!("“{name}” cannot be the name of a template"));
        }
        if extension.is_empty() && name.contains('.') {
            return Err("A name with a dot needs an extension".to_string());
        }
        let key = Self::new(name, extension);
        check_file_component(&key.file_name())?;
        Ok(key)
    }

    pub fn from_file_name(file_name: &str) -> Self {
        let parts = file_name
            .split_once(LONG_EXTENSION_DELIMITER)
            .or_else(|| file_name.rsplit_once('.'));
        match parts {
            Some((name, extension)) => Self::new(name, extension),
            None => Self::new(file_name, ""),
        }
    }

    pub fn file_name(&self) -> String {
        if self.extension.is_empty() {
            self.name.clone()
        } else if self.extension.contains('.') {
            format!("{}{LONG_EXTENSION_DELIMITER}{}", self.name, self.extension)
        } else {
            format!("{}.{}", self.name, self.extension)
        }
    }

    /// Windows does not tell two files apart by their case, so templates are not either.
    pub fn id(&self) -> String {
        self.file_name().to_lowercase()
    }

    fn sort_key(&self) -> (String, String) {
        (self.name.to_lowercase(), self.extension.to_lowercase())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Bundled,
    User,
    Project,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Template {
    pub key: TemplateKey,
    pub origin: Origin,
    /// The content, or why the file cannot be used.
    pub text: Result<String, String>,
    /// A template for the name of the new file, from the settings file.
    pub file_name: Option<String>,
    pub has_more_files: bool,
}

pub fn bundled() -> Vec<Template> {
    BUNDLED
        .iter()
        .map(|(name, extension, text)| Template {
            key: TemplateKey::new(*name, *extension),
            origin: Origin::Bundled,
            text: Ok((*text).to_string()),
            file_name: None,
            has_more_files: false,
        })
        .collect()
}

pub fn bundled_template(key: &TemplateKey) -> Option<Template> {
    bundled()
        .into_iter()
        .find(|template| template.key.id() == key.id())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderContents {
    pub templates: Vec<Template>,
    /// The ids of the bundled templates the user removed.
    pub disabled: BTreeSet<String>,
    /// Why the settings file of this place was not read.
    pub settings_problem: Option<String>,
}

impl FolderContents {
    pub fn template(&self, key: &TemplateKey) -> Option<&Template> {
        self.templates
            .iter()
            .find(|template| template.key.id() == key.id())
    }
}

/// The templates of a project as far as the names of its files tell, which is all a menu needs.
pub fn listed_by_name<'a>(file_names: impl Iterator<Item = &'a str>) -> FolderContents {
    let templates = file_names
        .filter(|name| !name.starts_with('.') && !name.contains(CHILD_MARKER))
        .map(|name| Template {
            key: TemplateKey::from_file_name(name.strip_suffix(OLD_ENDING).unwrap_or(name)),
            origin: Origin::Project,
            text: Ok(String::new()),
            file_name: None,
            has_more_files: false,
        })
        .filter(|template| !template.key.name.is_empty())
        .collect();
    FolderContents {
        templates,
        ..FolderContents::default()
    }
}

/// The templates that can be used: a project's template hides the user's one of the same name,
/// which hides the bundled one.
pub fn combine(user: &FolderContents, project: &FolderContents) -> Vec<Template> {
    let mut combined = BTreeMap::new();
    let kept = bundled()
        .into_iter()
        .filter(|template| !user.disabled.contains(&template.key.id()));
    for template in kept
        .chain(user.templates.iter().cloned())
        .chain(project.templates.iter().cloned())
    {
        combined.insert(template.key.id(), template);
    }
    sorted(combined.into_values().collect())
}

/// One row of the settings page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub template: Template,
    /// There is a bundled template of this name.
    pub bundled: bool,
    /// The bundled template is changed by a file of the user.
    pub changed: bool,
    pub removed: bool,
}

/// The user's templates and the bundled ones, the removed ones included so they can be brought
/// back.
pub fn user_list(user: &FolderContents) -> Vec<Listed> {
    let mut list: BTreeMap<String, Listed> = bundled()
        .into_iter()
        .map(|template| {
            let id = template.key.id();
            let removed = user.disabled.contains(&id);
            let listed = Listed {
                template,
                bundled: true,
                changed: false,
                removed,
            };
            (id, listed)
        })
        .collect();
    for template in &user.templates {
        let id = template.key.id();
        let bundled = list.contains_key(&id);
        list.insert(
            id,
            Listed {
                template: template.clone(),
                bundled,
                changed: bundled,
                removed: false,
            },
        );
    }
    let mut list: Vec<Listed> = list.into_values().collect();
    list.sort_by_key(|listed| listed.template.key.sort_key());
    list
}

pub fn project_list(project: &FolderContents) -> Vec<Listed> {
    sorted(project.templates.clone())
        .into_iter()
        .map(|template| Listed {
            template,
            bundled: false,
            changed: false,
            removed: false,
        })
        .collect()
}

fn sorted(mut templates: Vec<Template>) -> Vec<Template> {
    templates.sort_by_key(|template| template.key.sort_key());
    templates
}

#[derive(Default)]
struct TemplateSettings {
    file_names: BTreeMap<String, String>,
    disabled: BTreeSet<String>,
}

fn settings_group<'a, 'input>(root: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    find_component(root, SETTINGS_COMPONENT).and_then(|component| {
        element_children(component).find(|child| child.has_tag_name(SETTINGS_GROUP))
    })
}

fn settings_entry(document: &IdeaDocument, key: &TemplateKey) -> Result<Option<ElementPath>> {
    let tree = document.tree()?;
    Ok(settings_group(tree.root_element()).and_then(|group| {
        element_children(group)
            .find(|entry| {
                entry
                    .attribute("name")
                    .is_some_and(|name| name.to_lowercase() == key.id())
            })
            .map(ElementPath::of)
    }))
}

fn read_settings(text: &str) -> Result<TemplateSettings> {
    let document = IdeaDocument::parse(text)?;
    let tree = document.tree()?;
    let mut settings = TemplateSettings::default();
    let Some(group) = settings_group(tree.root_element()) else {
        return Ok(settings);
    };
    for entry in element_children(group).filter(|child| child.has_tag_name("template")) {
        let Some(id) = entry.attribute("name").map(str::to_lowercase) else {
            continue;
        };
        if entry.attribute("enabled") == Some("false") {
            settings.disabled.insert(id.clone());
        }
        if let Some(file_name) = entry.attribute("file-name")
            && !file_name.is_empty()
        {
            settings.file_names.insert(id, file_name.to_string());
        }
    }
    Ok(settings)
}

/// The place of the user or of a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateFolder {
    /// Holds `fileTemplates` and the settings file.
    root: PathBuf,
    origin: Origin,
}

impl TemplateFolder {
    pub fn user() -> Self {
        Self {
            root: paths::config_dir().clone(),
            origin: Origin::User,
        }
    }

    pub fn project(worktree_root: &Path) -> Self {
        Self {
            root: worktree_root.join(".idea"),
            origin: Origin::Project,
        }
    }

    pub fn is_user(&self) -> bool {
        self.origin == Origin::User
    }

    pub fn templates_directory(&self) -> PathBuf {
        self.root.join(TEMPLATES_FOLDER)
    }

    pub fn settings_path(&self) -> PathBuf {
        self.root.join(SETTINGS_FILE)
    }

    fn template_path(&self, key: &TemplateKey) -> PathBuf {
        self.templates_directory().join(key.file_name())
    }

    /// The file an older JetBrains IDE wrote for a template.
    fn old_template_path(&self, key: &TemplateKey) -> PathBuf {
        self.templates_directory()
            .join(format!("{}{OLD_ENDING}", key.file_name()))
    }

    /// Reads all templates. A file that cannot be used is listed with the reason. The folders for
    /// other kinds of templates, such as `internal` and `includes`, are left alone.
    pub async fn load(&self, fs: &Arc<dyn Fs>) -> Result<FolderContents> {
        let mut contents = FolderContents::default();
        let mut settings = TemplateSettings::default();
        let settings_path = self.settings_path();
        if fs.is_file(&settings_path).await {
            let read = match fs.load(&settings_path).await {
                Ok(text) => read_settings(&text),
                Err(error) => Err(error),
            };
            match read {
                Ok(read) => settings = read,
                Err(error) => {
                    contents.settings_problem = Some(format!(
                        "{} could not be read: {error:#}",
                        settings_path.display()
                    ));
                }
            }
        }

        let directory = self.templates_directory();
        let mut file_names = BTreeSet::new();
        if fs.is_dir(&directory).await {
            let mut entries = fs
                .read_dir(&directory)
                .await
                .with_context(|| format!("Failed to read {}", directory.display()))?;
            while let Some(entry) = entries.next().await {
                let path = entry?;
                let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                    continue;
                };
                if !name.starts_with('.') && !fs.is_dir(&path).await {
                    file_names.insert(name.to_string());
                }
            }
        }

        let parents: BTreeSet<String> = file_names
            .iter()
            .filter_map(|name| name.split_once(CHILD_MARKER))
            .map(|(parent, _)| parent.to_lowercase())
            .collect();
        for file_name in &file_names {
            if file_name.contains(CHILD_MARKER) {
                continue;
            }
            let shown_name = match file_name.strip_suffix(OLD_ENDING) {
                Some(current) if file_names.contains(current) => continue,
                Some(current) if !current.is_empty() => current,
                _ => file_name,
            };
            let key = TemplateKey::from_file_name(shown_name);
            if key.name.is_empty() {
                continue;
            }
            let id = key.id();
            contents.templates.push(Template {
                text: read_template(fs, &directory.join(file_name)).await,
                file_name: settings.file_names.get(&id).cloned(),
                has_more_files: parents.contains(&id),
                origin: self.origin,
                key,
            });
        }
        contents.templates = sorted(std::mem::take(&mut contents.templates));
        contents.disabled = settings.disabled;
        Ok(contents)
    }

    /// Writes the content of a template, keeping the line breaks its file has.
    pub async fn save(&self, fs: &Arc<dyn Fs>, key: &TemplateKey, text: &str) -> Result<()> {
        let path = self.template_path(key);
        let line_ending = if fs.is_file(&path).await {
            fs.load(&path)
                .await
                .log_err()
                .map(|previous| LineEnding::detect(&previous))
        } else {
            None
        };
        let text = crate::template_language::normalize_line_breaks(text);
        let text = match line_ending.unwrap_or_default() {
            LineEnding::Unix => text,
            LineEnding::Windows => text.replace('\n', "\r\n"),
        };
        fs.create_dir(&self.templates_directory()).await?;
        fs.atomic_write(path, text)
            .await
            .with_context(|| format!("Failed to save the template “{}”", key.file_name()))
    }

    /// Saves a new template. Refuses a name that is taken in this place.
    pub async fn create(&self, fs: &Arc<dyn Fs>, key: &TemplateKey, text: &str) -> Result<()> {
        let contents = self.load(fs).await?;
        let taken = contents.template(key).is_some()
            || (self.is_user()
                && bundled_template(key).is_some()
                && !contents.disabled.contains(&key.id()));
        if taken {
            bail!("A template named “{}” already exists", key.file_name());
        }
        if self.is_user() && bundled_template(key).is_some() {
            self.set_disabled(fs, key, false).await?;
        }
        self.save(fs, key, text).await
    }

    pub async fn rename(
        &self,
        fs: &Arc<dyn Fs>,
        from: &TemplateKey,
        to: &TemplateKey,
    ) -> Result<()> {
        if from == to {
            return Ok(());
        }
        let contents = self.load(fs).await?;
        if from.id() != to.id()
            && (contents.template(to).is_some()
                || (self.is_user() && bundled_template(to).is_some()))
        {
            bail!("A template named “{}” already exists", to.file_name());
        }
        if self.is_user() && bundled_template(from).is_some() {
            bail!("A bundled template cannot be renamed; copy it instead");
        }
        let options = RenameOptions {
            overwrite: from.id() == to.id(),
            ..RenameOptions::default()
        };
        let old_path = self.old_template_path(from);
        let mut source = self.template_path(from);
        if !fs.is_file(&source).await {
            source = old_path.clone();
        }
        fs.rename(&source, &self.template_path(to), options)
            .await
            .with_context(|| format!("Failed to rename the template “{}”", from.file_name()))?;
        // Left alone, it would come back under the old name.
        if fs.is_file(&old_path).await {
            fs.trash(&old_path, RemoveOptions::default()).await?;
        }
        let to = to.file_name();
        self.edit_settings(fs, |document| {
            if let Some(entry) = settings_entry(document, from)? {
                document.set_attribute(&entry, "name", &to)?;
            }
            Ok(())
        })
        .await
    }

    /// Moves the template's file to the recycle bin. A bundled template stays away until it is
    /// reset.
    pub async fn remove(&self, fs: &Arc<dyn Fs>, key: &TemplateKey) -> Result<()> {
        self.trash_file(fs, key).await?;
        if self.is_user() && bundled_template(key).is_some() {
            self.set_disabled(fs, key, true).await
        } else {
            self.edit_settings(fs, |document| {
                if let Some(entry) = settings_entry(document, key)? {
                    document.remove_element(&entry)?;
                }
                Ok(())
            })
            .await
        }
    }

    /// Brings a bundled template back as it was delivered.
    pub async fn reset(&self, fs: &Arc<dyn Fs>, key: &TemplateKey) -> Result<()> {
        if !self.is_user() || bundled_template(key).is_none() {
            return Err(anyhow!("“{}” is not a bundled template", key.file_name()));
        }
        self.trash_file(fs, key).await?;
        self.set_disabled(fs, key, false).await
    }

    async fn trash_file(&self, fs: &Arc<dyn Fs>, key: &TemplateKey) -> Result<()> {
        for path in [self.template_path(key), self.old_template_path(key)] {
            if fs.is_file(&path).await {
                fs.trash(&path, RemoveOptions::default())
                    .await
                    .with_context(|| {
                        format!("Failed to remove the template “{}”", key.file_name())
                    })?;
            }
        }
        Ok(())
    }

    async fn set_disabled(
        &self,
        fs: &Arc<dyn Fs>,
        key: &TemplateKey,
        disabled: bool,
    ) -> Result<()> {
        let name = key.file_name();
        self.edit_settings(fs, |document| {
            match (settings_entry(document, key)?, disabled) {
                (Some(entry), true) => document.set_attribute(&entry, "enabled", "false"),
                (Some(entry), false) => document.remove_attribute(&entry, "enabled"),
                (None, false) => Ok(()),
                (None, true) => {
                    let component = document.find_or_create_component(SETTINGS_COMPONENT)?;
                    let existing = {
                        let tree = document.tree()?;
                        settings_group(tree.root_element()).map(ElementPath::of)
                    };
                    let group = match existing {
                        Some(group) => group,
                        None => {
                            document.add_element(&component, &NewElement::new(SETTINGS_GROUP))?
                        }
                    };
                    let entry = NewElement::new("template")
                        .attribute("name", name.clone())
                        .attribute("reformat", "true")
                        .attribute("live-template-enabled", "false")
                        .attribute("enabled", "false");
                    document.add_element(&group, &entry)?;
                    Ok(())
                }
            }
        })
        .await
    }

    /// Changes the settings file without touching what `edit` does not. A file that cannot be read
    /// is never written over.
    async fn edit_settings(
        &self,
        fs: &Arc<dyn Fs>,
        edit: impl FnOnce(&mut IdeaDocument) -> Result<()>,
    ) -> Result<()> {
        let path = self.settings_path();
        let previous = if fs.is_file(&path).await {
            Some(fs.load(&path).await?)
        } else {
            None
        };
        let mut document = match &previous {
            Some(text) => IdeaDocument::parse(text.clone())
                .with_context(|| format!("Failed to read {}", path.display()))?,
            None if self.is_user() => IdeaDocument::create(&NewElement::new("application"))?,
            None => IdeaDocument::new_project()?,
        };
        let unchanged = document.text().to_string();
        edit(&mut document)?;
        if document.text() == unchanged {
            return Ok(());
        }
        if previous.is_none() {
            fs.create_dir(&self.root).await?;
            // Fails instead of overwriting a file that appeared in the meantime.
            fs.create_file(&path, CreateOptions::default()).await?;
        }
        fs.atomic_write(path.clone(), document.into_text())
            .await
            .with_context(|| format!("Failed to write {}", path.display()))
    }
}

async fn read_template(fs: &Arc<dyn Fs>, path: &Path) -> Result<String, String> {
    let unreadable = |error: anyhow::Error| format!("could not be read: {error:#}");
    let metadata = fs.metadata(path).await.map_err(unreadable)?;
    if metadata.is_some_and(|metadata| metadata.len > MAX_TEMPLATE_BYTES) {
        return Err("is larger than 1 MB".to_string());
    }
    let bytes = fs.load_bytes(path).await.map_err(unreadable)?;
    String::from_utf8(bytes).map_err(|_| "is not UTF-8 text".to_string())
}

#[cfg(test)]
mod tests {
    use fs::FakeFs;
    use gpui::TestAppContext;
    use serde_json::json;
    use util::path;

    use super::*;

    fn names(templates: &[Template]) -> Vec<(String, Origin)> {
        templates
            .iter()
            .map(|template| (template.key.file_name(), template.origin))
            .collect()
    }

    async fn places(
        tree: serde_json::Value,
        cx: &mut TestAppContext,
    ) -> (Arc<dyn Fs>, TemplateFolder, TemplateFolder) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/places"), tree).await;
        let user = TemplateFolder {
            root: PathBuf::from(path!("/places/config")),
            origin: Origin::User,
        };
        let project = TemplateFolder::project(Path::new(path!("/places/project")));
        (fs, user, project)
    }

    #[test]
    fn test_file_names_of_templates() {
        for (file_name, name, extension) in [
            ("Rust Module.rs", "Rust Module", "rs"),
            ("a.b.rs", "a.b", "rs"),
            ("View\u{0F0F}ext\u{0F0F}.blade.php", "View", "blade.php"),
            ("Dockerfile", "Dockerfile", ""),
        ] {
            let key = TemplateKey::from_file_name(file_name);
            assert_eq!(key, TemplateKey::new(name, extension));
            assert_eq!(key.file_name(), file_name);
        }
        assert_eq!(
            TemplateKey::parse(" View ", ".blade.php"),
            Ok(TemplateKey::new("View", "blade.php"))
        );
        for (name, extension) in [
            ("", "rs"),
            (".hidden", "rs"),
            ("a/b", "rs"),
            ("a", "r/s"),
            ("a.child.0", "rs"),
            ("CON", "rs"),
            ("a:b", ""),
            ("a.b", ""),
        ] {
            assert!(
                TemplateKey::parse(name, extension).is_err(),
                "{name:?} {extension:?}"
            );
        }
    }

    #[gpui::test]
    async fn test_loading_a_folder(cx: &mut TestAppContext) {
        let (fs, user, _) = places(
            json!({
                "config": {
                    "fileTemplates": {
                        "Good.rs": "mod ${NAME};",
                        "Old.py.ft": "old",
                        "Both.py.ft": "old",
                        "Both.py": "new",
                        "Many.java": "parent",
                        "Many.java.child.0.java": "child",
                        ".hidden": "x",
                        "internal": { "Class.java": "x" },
                        "includes": { "File Header.java": "x" },
                    },
                    "file.template.settings.xml": concat!(
                        "<application>\n  <component name=\"ExportableFileTemplateSettings\">\n",
                        "    <default_templates>\n",
                        "      <template name=\"Good.rs\" file-name=\"${NAME}_good\" />\n",
                        "      <template name=\"Rust Module.rs\" enabled=\"false\" />\n",
                        "    </default_templates>\n  </component>\n</application>"
                    ),
                },
            }),
            cx,
        )
        .await;
        fs.atomic_write(
            user.template_path(&TemplateKey::new("Empty", "txt")),
            String::new(),
        )
        .await
        .expect("written");

        let contents = user.load(&fs).await.expect("loaded");
        assert_eq!(
            contents
                .templates
                .iter()
                .map(|template| template.key.file_name())
                .collect::<Vec<_>>(),
            ["Both.py", "Empty.txt", "Good.rs", "Many.java", "Old.py"]
        );
        let good = contents
            .template(&TemplateKey::new("good", "RS"))
            .expect("found without regard to case");
        assert_eq!(good.file_name.as_deref(), Some("${NAME}_good"));
        assert_eq!(
            contents
                .template(&TemplateKey::new("Both", "py"))
                .and_then(|template| template.text.clone().ok()),
            Some("new".to_string())
        );
        assert!(
            contents
                .template(&TemplateKey::new("Many", "java"))
                .is_some_and(|template| template.has_more_files)
        );
        assert!(contents.disabled.contains("rust module.rs"));
        assert_eq!(contents.settings_problem, None);
    }

    #[gpui::test]
    async fn test_broken_files_are_listed_or_reported(cx: &mut TestAppContext) {
        let (fs, user, _) = places(
            json!({ "config": { "file.template.settings.xml": "<application>" } }),
            cx,
        )
        .await;
        fs.create_dir(&user.templates_directory())
            .await
            .expect("created");
        fs.write(
            &user.template_path(&TemplateKey::new("Binary", "rs")),
            &[0xff, 0xfe, 0x00],
        )
        .await
        .expect("written");

        let contents = user.load(&fs).await.expect("loaded");
        assert!(contents.settings_problem.is_some());
        assert_eq!(
            contents
                .template(&TemplateKey::new("Binary", "rs"))
                .map(|template| template.text.clone()),
            Some(Err("is not UTF-8 text".to_string()))
        );

        // The settings file that cannot be read is not written over.
        let key = TemplateKey::new("Rust Module", "rs");
        user.remove(&fs, &key).await.expect_err("refused");
        assert_eq!(
            fs.load(&user.settings_path()).await.expect("still there"),
            "<application>"
        );
    }

    #[gpui::test]
    async fn test_project_hides_user_hides_bundled(cx: &mut TestAppContext) {
        let (fs, user, project) = places(
            json!({
                "config": { "fileTemplates": {
                    "Rust Module.rs": "user",
                    "Own.rs": "user",
                    "Shared.rs": "user",
                }},
                "project": { ".idea": { "fileTemplates": {
                    "shared.rs": "project",
                    "HTML File.html": "project",
                }}},
            }),
            cx,
        )
        .await;
        let user_contents = user.load(&fs).await.expect("loaded");
        let project_contents = project.load(&fs).await.expect("loaded");
        let combined = combine(&user_contents, &project_contents);
        assert_eq!(
            names(&combined),
            [
                ("HTML File.html".to_string(), Origin::Project),
                ("JavaScript File.js".to_string(), Origin::Bundled),
                ("Markdown Document.md".to_string(), Origin::Bundled),
                ("Own.rs".to_string(), Origin::User),
                ("Python Script.py".to_string(), Origin::Bundled),
                ("Rust Module.rs".to_string(), Origin::User),
                ("shared.rs".to_string(), Origin::Project),
                ("Shell Script.sh".to_string(), Origin::Bundled),
                ("TypeScript File.ts".to_string(), Origin::Bundled),
            ]
        );
    }

    #[gpui::test]
    async fn test_removing_and_resetting_a_bundled_template(cx: &mut TestAppContext) {
        let (fs, user, _) = places(json!({}), cx).await;
        let key = TemplateKey::new("Python Script", "py");
        let listed = |contents: &FolderContents| {
            user_list(contents)
                .into_iter()
                .find(|listed| listed.template.key == key)
                .expect("a bundled template is always listed")
        };

        user.save(&fs, &key, "changed").await.expect("saved");
        let contents = user.load(&fs).await.expect("loaded");
        assert!(listed(&contents).changed);

        user.remove(&fs, &key).await.expect("removed");
        let contents = user.load(&fs).await.expect("loaded");
        assert!(listed(&contents).removed);
        assert!(
            !combine(&contents, &FolderContents::default())
                .iter()
                .any(|template| template.key == key)
        );
        let settings = fs.load(&user.settings_path()).await.expect("written");
        assert!(
            settings.contains(
                "<template name=\"Python Script.py\" reformat=\"true\" \
                 live-template-enabled=\"false\" enabled=\"false\" />"
            ),
            "{settings}"
        );

        user.reset(&fs, &key).await.expect("reset");
        let contents = user.load(&fs).await.expect("loaded");
        let row = listed(&contents);
        assert!(!row.removed && !row.changed);
        assert_eq!(
            Some(row.template.text),
            bundled_template(&key).map(|template| template.text)
        );
    }

    #[gpui::test]
    async fn test_creating_renaming_and_removing(cx: &mut TestAppContext) {
        let (fs, user, project) = places(
            json!({ "project": { ".idea": {
                "file.template.settings.xml": concat!(
                    "<project version=\"4\">\n",
                    "  <component name=\"ExportableFileTemplateSettings\">\n",
                    "    <default_templates>\n",
                    "      <template name=\"A.rs\" file-name=\"x\" />\n",
                    "    </default_templates>\n",
                    "    <includes_templates />\n",
                    "  </component>\n",
                    "</project>"
                ),
            }}}),
            cx,
        )
        .await;
        let a = TemplateKey::new("A", "rs");
        let b = TemplateKey::new("B", "rs");
        project.create(&fs, &a, "one\ntwo").await.expect("created");
        project
            .create(&fs, &a, "other")
            .await
            .expect_err("the name is taken");
        user.create(&fs, &TemplateKey::new("rust module", "rs"), "x")
            .await
            .expect_err("a bundled template has the name");

        project.rename(&fs, &a, &b).await.expect("renamed");
        let contents = project.load(&fs).await.expect("loaded");
        let renamed = contents.template(&b).expect("under its new name");
        assert_eq!(renamed.file_name.as_deref(), Some("x"));
        assert_eq!(contents.template(&a), None);
        project.create(&fs, &a, "new").await.expect("free again");
        project
            .rename(&fs, &a, &b)
            .await
            .expect_err("the name is taken");

        project.remove(&fs, &b).await.expect("removed");
        let settings = fs.load(&project.settings_path()).await.expect("kept");
        assert!(!settings.contains("B.rs"), "{settings}");
        assert!(settings.contains("<includes_templates />"), "{settings}");
    }

    #[gpui::test]
    async fn test_saving_keeps_line_breaks(cx: &mut TestAppContext) {
        let (fs, user, _) = places(
            json!({ "config": { "fileTemplates": { "Unix.txt": "a\nb\n" } } }),
            cx,
        )
        .await;
        let key = TemplateKey::new("Unix", "txt");
        user.save(&fs, &key, "a\nc\n").await.expect("saved");
        assert_eq!(
            fs.load(&user.template_path(&key)).await.expect("read"),
            "a\nc\n"
        );
    }
}
