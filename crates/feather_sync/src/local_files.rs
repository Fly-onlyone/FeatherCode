//! The settings of this computer: which parts of them are synced, and how a change from
//! another computer is written into them.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use fs::Fs;
use futures::StreamExt as _;
use serde_json::{Map, Value};
use settings::{
    find_value_range_in_json_text, infer_json_indent_size, parse_json_with_comments,
    replace_value_in_json_text,
};

use crate::{
    archive::{ItemValue, MAX_FILE_BYTES},
    setting_categories::{Category, classify, decode_pointer, synced_settings},
};

const KEYMAP_FILE: &str = "keymap.json";
const TASKS_FILE: &str = "tasks.json";
const DEBUG_FILE: &str = "debug.json";
const SNIPPETS_FOLDER: &str = "snippets";
const THEMES_FOLDER: &str = "themes";
const KEYMAPS_FOLDER: &str = "keymaps";

#[derive(Clone, Debug)]
pub(crate) struct LocalPaths {
    pub settings: PathBuf,
    pub keymap: PathBuf,
    pub tasks: PathBuf,
    pub debug_scenarios: PathBuf,
    pub snippets: PathBuf,
    pub themes: PathBuf,
    /// The copies of keymaps that are not in use.
    pub keymaps: PathBuf,
    /// What this computer knows about earlier syncs. Never synced itself.
    pub state: PathBuf,
}

impl LocalPaths {
    pub fn of_this_computer() -> Self {
        Self {
            settings: paths::settings_file().clone(),
            keymap: paths::keymap_file().clone(),
            tasks: paths::tasks_file().clone(),
            debug_scenarios: paths::debug_scenarios_file().clone(),
            snippets: paths::snippets_dir().clone(),
            themes: paths::themes_dir().clone(),
            keymaps: paths::config_dir().join(KEYMAPS_FOLDER),
            state: paths::data_dir().join("backup_and_sync.json"),
        }
    }

    pub fn is_synced_path(&self, path: &Path) -> bool {
        [
            &self.settings,
            &self.keymap,
            &self.tasks,
            &self.debug_scenarios,
        ]
        .into_iter()
        .any(|file| file == path)
            || [&self.snippets, &self.themes, &self.keymaps]
                .into_iter()
                .any(|folder| path.starts_with(folder))
    }

    fn file(&self, key: &str) -> Option<PathBuf> {
        classify(key)?;
        match key.split_once('/') {
            Some((SNIPPETS_FOLDER, name)) => Some(self.snippets.join(name)),
            Some((THEMES_FOLDER, name)) => Some(self.themes.join(name)),
            Some((KEYMAPS_FOLDER, name)) => Some(self.keymaps.join(name)),
            Some(_) => None,
            None => match key {
                KEYMAP_FILE => Some(self.keymap.clone()),
                TASKS_FILE => Some(self.tasks.clone()),
                DEBUG_FILE => Some(self.debug_scenarios.clone()),
                _ => None,
            },
        }
    }
}

/// Why something that is synced in general stays on this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeptBackReason {
    SetsEnvironment,
    HoldsCredentials,
    HoldsLocalPath,
    SyntaxError,
    TooLarge,
    UnusableName,
}

impl KeptBackReason {
    pub fn description(self) -> &'static str {
        match self {
            Self::SetsEnvironment => "it sets environment variables, which can hold passwords",
            Self::HoldsCredentials => "it seems to hold a password, a token or a key",
            Self::HoldsLocalPath => "it holds a path of this computer",
            Self::SyntaxError => "it cannot be read; look for a syntax error",
            Self::TooLarge => "it is too large",
            Self::UnusableName => "its name does not work on every computer",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct LocalContent {
    pub items: BTreeMap<String, ItemValue>,
    pub kept_back: BTreeMap<String, KeptBackReason>,
}

#[derive(Debug)]
pub(crate) enum LocalFilesError {
    SettingsSyntax,
    Other(anyhow::Error),
}

impl From<anyhow::Error> for LocalFilesError {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error)
    }
}

#[derive(Clone, Debug)]
enum LocalFile {
    Text(String),
    KeptBack(KeptBackReason),
}

/// All synced files of this computer as they were at one moment.
#[derive(Clone, Debug)]
pub(crate) struct LocalSnapshot {
    /// The file as it is on the disk, `None` when there is none.
    settings_text: Option<String>,
    /// The same with the names that this version uses.
    current_settings_text: String,
    settings: Value,
    files: BTreeMap<String, LocalFile>,
    contents: BTreeMap<Category, LocalContent>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct FileChange {
    path: PathBuf,
    previous: Option<String>,
    text: Option<String>,
}

/// A change of the settings file, valid only while the file still holds `previous`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SettingsWrite {
    pub previous: Option<String>,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WriteOutcome {
    Written,
    /// Somebody else wrote the file since it was read. Nothing was changed.
    ChangedMeanwhile,
}

pub(crate) struct AppliedChanges {
    pub snapshot: LocalSnapshot,
    pub settings: Option<SettingsWrite>,
    pub files: Vec<FileChange>,
}

impl LocalSnapshot {
    pub async fn load(fs: &dyn Fs, paths: &LocalPaths) -> Result<Self, LocalFilesError> {
        let settings_text = load_optional(fs, &paths.settings).await?;
        let mut files = BTreeMap::new();
        for (key, path) in [
            (KEYMAP_FILE, &paths.keymap),
            (TASKS_FILE, &paths.tasks),
            (DEBUG_FILE, &paths.debug_scenarios),
        ] {
            if let Some(file) = load_file(fs, path).await? {
                files.insert(key.to_string(), file);
            }
        }
        for (folder, path) in [
            (SNIPPETS_FOLDER, &paths.snippets),
            (THEMES_FOLDER, &paths.themes),
            (KEYMAPS_FOLDER, &paths.keymaps),
        ] {
            if !fs.is_dir(path).await {
                continue;
            }
            let mut entries = fs.read_dir(path).await?;
            while let Some(entry) = entries.next().await {
                let entry = entry?;
                let is_json = entry
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
                if !is_json {
                    continue;
                }
                let name = entry
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let key = format!("{folder}/{name}");
                if classify(&key).is_none() {
                    files.insert(key, LocalFile::KeptBack(KeptBackReason::UnusableName));
                } else if let Some(file) = load_file(fs, &entry).await? {
                    files.insert(key, file);
                }
            }
        }
        Self::new(settings_text, files)
    }

    fn new(
        settings_text: Option<String>,
        files: BTreeMap<String, LocalFile>,
    ) -> Result<Self, LocalFilesError> {
        let text = settings_text.as_deref().unwrap_or_default();
        let current_settings_text = if text.trim().is_empty() {
            "{}\n".to_string()
        } else {
            // An older name of a setting is in no category. What makes this fail is reported
            // when the text is parsed.
            migrator::migrate_settings(text)
                .ok()
                .flatten()
                .unwrap_or_else(|| text.to_string())
        };
        let settings = parse_json_with_comments::<Value>(&current_settings_text)
            .ok()
            .filter(Value::is_object)
            .ok_or(LocalFilesError::SettingsSyntax)?;

        let mut contents = Category::ALL
            .into_iter()
            .map(|category| (category, LocalContent::default()))
            .collect::<BTreeMap<_, _>>();
        for (key, category, value) in synced_settings(&settings) {
            let content = contents.entry(category).or_default();
            match reason_to_keep_back(&value) {
                Some(reason) => {
                    content.kept_back.insert(key, reason);
                }
                None => {
                    content.items.insert(key, ItemValue::setting(value));
                }
            }
        }
        for (key, file) in &files {
            let category = match classify(key) {
                Some((_, category)) => category,
                None if key.starts_with(SNIPPETS_FOLDER) => Category::CodeEditing,
                None if key.starts_with(KEYMAPS_FOLDER) => Category::Keymap,
                None => Category::Ui,
            };
            let content = contents.entry(category).or_default();
            let reason = match file {
                LocalFile::Text(text) => file_reason_to_keep_back(key, text),
                LocalFile::KeptBack(reason) => Some(*reason),
            };
            match (reason, file) {
                (None, LocalFile::Text(text)) => {
                    content
                        .items
                        .insert(key.clone(), ItemValue::File(text.clone()));
                }
                (reason, _) => {
                    let reason = reason.unwrap_or(KeptBackReason::SyntaxError);
                    content.kept_back.insert(key.clone(), reason);
                }
            }
        }
        Ok(Self {
            settings_text,
            current_settings_text,
            settings,
            files,
            contents,
        })
    }

    pub fn content(&self, category: Category) -> &LocalContent {
        static EMPTY: LocalContent = LocalContent {
            items: BTreeMap::new(),
            kept_back: BTreeMap::new(),
        };
        self.contents.get(&category).unwrap_or(&EMPTY)
    }

    /// Works out the files after the given items were set or, where the value is `None`,
    /// removed. Everything else in the files stays as it is.
    pub fn apply(
        &self,
        paths: &LocalPaths,
        changes: &BTreeMap<String, Option<ItemValue>>,
    ) -> Result<AppliedChanges> {
        let mut setting_changes = Vec::new();
        let mut file_changes = Vec::new();
        let mut files = self.files.clone();
        for (key, value) in changes {
            match value {
                Some(ItemValue::File(text)) => {
                    let path = paths.file(key).context("not a synced file")?;
                    file_changes.push(FileChange {
                        path,
                        previous: self.file_text(key),
                        text: Some(text.clone()),
                    });
                    files.insert(key.clone(), LocalFile::Text(text.clone()));
                }
                Some(ItemValue::Setting(value)) => {
                    let path = decode_pointer(key).context("not a setting")?;
                    setting_changes.push((path, Some(value)));
                }
                None if key.starts_with('/') => {
                    let path = decode_pointer(key).context("not a setting")?;
                    setting_changes.push((path, None));
                }
                None => {
                    let path = paths.file(key).context("not a synced file")?;
                    file_changes.push(FileChange {
                        path,
                        previous: self.file_text(key),
                        text: None,
                    });
                    files.remove(key);
                }
            }
        }

        // Where names differ only in case, the removed and the written file can be the same one.
        file_changes.sort_by_key(|change| change.text.is_some());

        let settings_text = if setting_changes.is_empty() {
            None
        } else {
            Some(edit_settings_text(
                &self.current_settings_text,
                &self.settings,
                &setting_changes,
            )?)
        };
        let snapshot = Self::new(
            settings_text.clone().or_else(|| self.settings_text.clone()),
            files,
        )
        .map_err(|error| match error {
            LocalFilesError::SettingsSyntax => anyhow::anyhow!("the changed settings are invalid"),
            LocalFilesError::Other(error) => error,
        })?;
        Ok(AppliedChanges {
            snapshot,
            settings: settings_text.map(|text| SettingsWrite {
                previous: self.settings_text.clone(),
                text,
            }),
            files: file_changes,
        })
    }

    fn file_text(&self, key: &str) -> Option<String> {
        let file = self.files.get(key).or_else(|| {
            self.files
                .iter()
                .find(|(other, _)| other.eq_ignore_ascii_case(key))
                .map(|(_, file)| file)
        })?;
        match file {
            LocalFile::Text(text) => Some(text.clone()),
            LocalFile::KeptBack(_) => None,
        }
    }
}

/// Whether the settings file can be read. Without a file the defaults apply, which is fine.
pub(crate) async fn settings_are_readable(fs: &dyn Fs, paths: &LocalPaths) -> bool {
    match load_optional(fs, &paths.settings).await {
        Ok(text) => LocalSnapshot::new(text, BTreeMap::new()).is_ok(),
        Err(_) => false,
    }
}

pub(crate) async fn write_settings(
    fs: &dyn Fs,
    path: &Path,
    write: &SettingsWrite,
) -> Result<WriteOutcome> {
    let current = load_optional(fs, path).await?;
    if current != write.previous {
        return Ok(WriteOutcome::ChangedMeanwhile);
    }
    write_text(fs, path, write.text.clone()).await?;
    Ok(WriteOutcome::Written)
}

/// Whether the files still are as they were read.
pub(crate) async fn files_are_unchanged(fs: &dyn Fs, changes: &[FileChange]) -> Result<bool> {
    for change in changes {
        if load_optional(fs, &change.path).await? != change.previous {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) async fn write_files(fs: &dyn Fs, changes: Vec<FileChange>) -> Result<()> {
    for change in changes {
        match change.text {
            Some(text) => write_text(fs, &change.path, text).await?,
            None => {
                fs.remove_file(
                    &change.path,
                    fs::RemoveOptions {
                        recursive: false,
                        ignore_if_not_exists: true,
                    },
                )
                .await
                .with_context(|| format!("failed to remove {:?}", change.path))?;
            }
        }
    }
    Ok(())
}

async fn write_text(fs: &dyn Fs, path: &Path, text: String) -> Result<()> {
    // A link to the user's own collection of settings files stays a link.
    let target = if fs.is_file(path).await {
        fs.canonicalize(path).await?
    } else {
        if let Some(folder) = path.parent() {
            fs.create_dir(folder).await?;
        }
        path.to_path_buf()
    };
    fs.atomic_write(target, text)
        .await
        .with_context(|| format!("failed to write {path:?}"))
}

async fn load_optional(fs: &dyn Fs, path: &Path) -> Result<Option<String>> {
    match fs.metadata(path).await? {
        Some(metadata) if !metadata.is_dir => Ok(Some(
            fs.load(path)
                .await
                .with_context(|| format!("failed to read {path:?}"))?,
        )),
        _ => Ok(None),
    }
}

async fn load_file(fs: &dyn Fs, path: &Path) -> Result<Option<LocalFile>> {
    let Some(metadata) = fs.metadata(path).await? else {
        return Ok(None);
    };
    if metadata.is_dir {
        return Ok(None);
    }
    if metadata.len > MAX_FILE_BYTES {
        return Ok(Some(LocalFile::KeptBack(KeptBackReason::TooLarge)));
    }
    let bytes = fs
        .load_bytes(path)
        .await
        .with_context(|| format!("failed to read {path:?}"))?;
    Ok(Some(match String::from_utf8(bytes) {
        Ok(text) => LocalFile::Text(text),
        Err(_) => LocalFile::KeptBack(KeptBackReason::SyntaxError),
    }))
}

fn file_reason_to_keep_back(key: &str, text: &str) -> Option<KeptBackReason> {
    if text.trim().is_empty() {
        return None;
    }
    let Ok(value) = parse_json_with_comments::<Value>(text) else {
        return Some(KeptBackReason::SyntaxError);
    };
    let runs_programs = [TASKS_FILE, DEBUG_FILE].contains(&key);
    if runs_programs && sets_environment(&value) {
        return Some(KeptBackReason::SetsEnvironment);
    }
    if runs_programs && has_named_secret(&value) {
        return Some(KeptBackReason::HoldsCredentials);
    }
    // The text and not the value, because a comment is synced too.
    has_address_with_credentials(text).then_some(KeptBackReason::HoldsCredentials)
}

fn reason_to_keep_back(value: &Value) -> Option<KeptBackReason> {
    if has_named_secret(value) || any_string(value, &has_address_with_credentials) {
        Some(KeptBackReason::HoldsCredentials)
    } else if any_string(value, &is_local_path) {
        Some(KeptBackReason::HoldsLocalPath)
    } else {
        None
    }
}

fn any_string(value: &Value, matches: &dyn Fn(&str) -> bool) -> bool {
    match value {
        Value::String(text) => matches(text),
        Value::Array(items) => items.iter().any(|item| any_string(item, matches)),
        Value::Object(object) => object
            .iter()
            .any(|(key, value)| matches(key) || any_string(value, matches)),
        _ => false,
    }
}

fn any_entry(value: &Value, matches: &dyn Fn(&str, &Value) -> bool) -> bool {
    match value {
        Value::Array(items) => items.iter().any(|item| any_entry(item, matches)),
        Value::Object(object) => object
            .iter()
            .any(|(key, value)| matches(key, value) || any_entry(value, matches)),
        _ => false,
    }
}

fn sets_environment(value: &Value) -> bool {
    any_entry(value, &|key, value| {
        let is_environment =
            key.eq_ignore_ascii_case("env") || key.eq_ignore_ascii_case("environment");
        is_environment
            && match value {
                Value::Object(variables) => !variables.is_empty(),
                Value::Array(variables) => !variables.is_empty(),
                _ => false,
            }
    })
}

fn has_named_secret(value: &Value) -> bool {
    const NAMES: [&str; 11] = [
        "apikey",
        "token",
        "accesstoken",
        "authtoken",
        "password",
        "passwd",
        "passphrase",
        "secret",
        "clientsecret",
        "authorization",
        "credentials",
    ];
    any_entry(value, &|key, value| {
        let name = key.replace(['_', '-', '.', ' '], "").to_lowercase();
        NAMES.contains(&name.as_str())
            && match value {
                Value::String(text) => !text.is_empty(),
                Value::Object(object) => !object.is_empty(),
                _ => false,
            }
    })
}

/// Finds `scheme://user:password@host`.
fn has_address_with_credentials(text: &str) -> bool {
    text.split("://").skip(1).any(|rest| {
        rest.split(|character: char| {
            character.is_whitespace() || r#"/?#"'`<>\"#.contains(character)
        })
        .next()
        .is_some_and(|authority| authority.contains('@'))
    })
}

fn is_local_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    let has_drive = matches!(bytes, [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic());
    has_drive
        || ["\\\\", "~/", "~\\", "/home/", "/Users/", "/root/"]
            .iter()
            .any(|prefix| text.starts_with(prefix))
}

/// Changes single values in the text of a settings file. Comments, the order of the settings
/// and settings that this version does not know stay as they are.
fn edit_settings_text(
    text: &str,
    settings: &Value,
    changes: &[(Vec<String>, Option<&Value>)],
) -> Result<String> {
    let mut text = text.to_string();
    let mut expected = settings.clone();
    let indent = infer_json_indent_size(&text);
    for (path, value) in changes {
        match value {
            Some(value) => {
                let previous = value_at(&expected, path).cloned();
                set_value_in_text(
                    &mut text,
                    &mut path.clone(),
                    indent,
                    previous.as_ref(),
                    value,
                );
                set_value(&mut expected, path, (*value).clone());
            }
            None => {
                let mut path = path.as_slice();
                while remove_value(&mut expected, path) {
                    replace_in_text(&mut text, path, 0, None);
                    let Some((_, parent)) = path.split_last() else {
                        break;
                    };
                    if parent.is_empty() || !is_bare_empty_object(&text, &expected, parent) {
                        break;
                    }
                    path = parent;
                }
            }
        }
    }
    let written = parse_json_with_comments::<Value>(&text)
        .context("the changed settings file would not be readable")?;
    ensure!(
        written == expected,
        "the settings file could not be changed safely"
    );
    Ok(text)
}

fn set_value_in_text(
    text: &mut String,
    path: &mut Vec<String>,
    indent: usize,
    previous: Option<&Value>,
    value: &Value,
) {
    if previous == Some(value) {
        return;
    }
    // Key by key, so that comments inside the object survive.
    if let (Some(Value::Object(previous)), Value::Object(object)) = (previous, value) {
        for key in previous.keys() {
            if !object.contains_key(key) {
                path.push(key.clone());
                replace_in_text(text, path, 0, None);
                path.pop();
            }
        }
        for (key, value) in object {
            path.push(key.clone());
            set_value_in_text(text, path, indent, previous.get(key), value);
            path.pop();
        }
        return;
    }
    replace_in_text(text, path, indent, Some(value));
}

fn replace_in_text(text: &mut String, path: &[String], indent: usize, value: Option<&Value>) {
    let (range, replacement) = replace_value_in_json_text(text, path, indent, value, None);
    text.replace_range(range, &replacement);
}

fn is_bare_empty_object(text: &str, settings: &Value, path: &[String]) -> bool {
    value_at(settings, path)
        .and_then(Value::as_object)
        .is_some_and(Map::is_empty)
        && find_value_range_in_json_text(text, path)
            .and_then(|range| text.get(range))
            .is_some_and(|object| {
                object
                    .trim_matches(|character: char| {
                        character.is_whitespace() || "{}".contains(character)
                    })
                    .is_empty()
            })
}

fn value_at<'a>(settings: &'a Value, path: &[String]) -> Option<&'a Value> {
    path.iter()
        .try_fold(settings, |value, key| value.as_object()?.get(key))
}

/// Makes an object of a parent that is something else, as the text editing does too.
fn set_value(settings: &mut Value, path: &[String], value: Value) {
    let Some((first, rest)) = path.split_first() else {
        *settings = value;
        return;
    };
    if !settings.is_object() {
        *settings = Value::Object(Map::new());
    }
    if let Some(object) = settings.as_object_mut() {
        set_value(
            object.entry(first.clone()).or_insert(Value::Null),
            rest,
            value,
        );
    }
}

/// Returns whether there was a value.
fn remove_value(settings: &mut Value, path: &[String]) -> bool {
    let Some((last, parents)) = path.split_last() else {
        return false;
    };
    let mut parent = settings;
    for key in parents {
        let Some(child) = parent
            .as_object_mut()
            .and_then(|object| object.get_mut(key))
        else {
            return false;
        };
        parent = child;
    }
    parent
        .as_object_mut()
        .is_some_and(|object| object.remove(last).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn edit(text: &str, path: &[&str], value: Option<Value>) -> String {
        let settings = parse_json_with_comments::<Value>(text).expect("valid settings");
        let path = path.iter().map(ToString::to_string).collect::<Vec<_>>();
        edit_settings_text(text, &settings, &[(path, value.as_ref())]).expect("an edit")
    }

    #[test]
    fn test_editing_keeps_comments() {
        let text = r#"{
  // Size
  "tab_size": 2, // two
  "terminal": {
    // Font
    "font_size": 12,
  },
}
"#;
        assert_eq!(
            edit(text, &["tab_size"], Some(json!(4))),
            text.replace("\"tab_size\": 2", "\"tab_size\": 4")
        );
        let removed = edit(text, &["terminal", "font_size"], None);
        assert!(removed.contains("// Font"), "{removed}");
        assert!(!removed.contains("font_size"), "{removed}");
        let added = edit(
            text,
            &["languages", "C/C++"],
            Some(json!({ "tab_size": 8 })),
        );
        for comment in ["// Size", "// two", "// Font"] {
            assert!(added.contains(comment), "{added}");
        }
    }

    #[test]
    fn test_editing_removes_what_became_empty() {
        let text =
            r#"{ "tab_size": 2, "profiles": { "Work": { "settings": { "vim_mode": true } } } }"#;
        let edited = edit(text, &["profiles", "Work", "settings", "vim_mode"], None);
        let edited = parse_json_with_comments::<Value>(&edited).expect("valid settings");
        assert_eq!(edited, json!({ "tab_size": 2 }));
    }

    #[test]
    fn test_editing_an_empty_file() {
        let edited = edit("{}\n", &["terminal", "font_size"], Some(json!(9)));
        let edited = parse_json_with_comments::<Value>(&edited).expect("valid settings");
        assert_eq!(edited, json!({ "terminal": { "font_size": 9 } }));
    }

    #[test]
    fn test_an_edit_that_cannot_be_made_is_refused() {
        // The second value counts, but the first one would be changed.
        let text = r#"{ "tab_size": 2, "tab_size": 3 }"#;
        let settings = parse_json_with_comments::<Value>(text).expect("valid settings");
        assert_eq!(settings, json!({ "tab_size": 3 }));
        let value = json!(4);
        let changes = [(vec!["tab_size".to_string()], Some(&value))];
        assert!(edit_settings_text(text, &settings, &changes).is_err());
    }

    #[test]
    fn test_setting_values_that_stay() {
        for (value, reason) in [
            (json!(4), None),
            (json!("**/*.pem"), None),
            (json!("https://example.com/@scope/name"), None),
            (json!(["--stdin", "/c"]), None),
            (
                json!({ "a": ["https://me:pass@example.com/x"] }),
                Some(KeptBackReason::HoldsCredentials),
            ),
            (
                json!({ "options": { "api_key": "abc" } }),
                Some(KeptBackReason::HoldsCredentials),
            ),
            (json!({ "options": { "api_key": "" } }), None),
            (
                json!({ "external": { "command": "C:\\Tools\\format.exe" } }),
                Some(KeptBackReason::HoldsLocalPath),
            ),
            (
                json!("/home/me/format"),
                Some(KeptBackReason::HoldsLocalPath),
            ),
        ] {
            assert_eq!(reason_to_keep_back(&value), reason, "{value}");
        }
    }

    #[test]
    fn test_files_that_stay() {
        for (key, text, reason) in [
            (TASKS_FILE, "", None),
            (TASKS_FILE, "// nothing\n[]", None),
            (TASKS_FILE, r#"[{ "label": "a", "env": {} }]"#, None),
            (
                TASKS_FILE,
                r#"[{ "label": "a", "env": { "A": "b" } }]"#,
                Some(KeptBackReason::SetsEnvironment),
            ),
            (
                DEBUG_FILE,
                r#"[{ "config": { "environment": [{ "name": "A", "value": "b" }] } }]"#,
                Some(KeptBackReason::SetsEnvironment),
            ),
            (
                DEBUG_FILE,
                r#"[{ "password": "b" }]"#,
                Some(KeptBackReason::HoldsCredentials),
            ),
            (
                KEYMAP_FILE,
                "// https://me:pass@example.com\n[]",
                Some(KeptBackReason::HoldsCredentials),
            ),
            (KEYMAP_FILE, "[", Some(KeptBackReason::SyntaxError)),
        ] {
            assert_eq!(file_reason_to_keep_back(key, text), reason, "{text}");
        }
    }
}
