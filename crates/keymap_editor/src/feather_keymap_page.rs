//! Feather: the page Keymap of the settings dialog. The actions stand in a tree by category with
//! their shortcuts, and the keymaps can be chosen, copied, renamed and deleted.
//!
//! `keymap.json` always holds the user's changes of the keymap in use, and nothing else. A copy
//! that is not in use waits in the folder `keymaps` beside it, with its comments.

use std::{cell::RefCell, collections::BTreeSet, ops::Range, path::PathBuf, rc::Rc, sync::Arc};

use anyhow::{Context as _, Result};
use collections::HashMap;
use editor::{Editor, EditorEvent};
use fs::Fs;
use gpui::{
    Action as _, App, AsyncApp, Context, Entity, FocusHandle, Focusable, KeyContext,
    KeybindingKeystroke, PromptLevel, ReadGlobal as _, ScrollStrategy, SharedString, Subscription,
    Task, UniformListScrollHandle, WeakEntity, Window, uniform_list,
};
use serde_json::{Value, json};
use settings::{BaseKeymap, KeybindSource, KeymapFile, Settings as _, SettingsStore};
use ui::{ContextMenu, DropdownMenu, Tooltip, prelude::*, right_click_menu};
use ui_input::InputField;
use util::ResultExt as _;
use workspace::WorkspaceSettings;

use super::{
    DeleteBinding, KeymapEventChannel, binding_is_unbound_by_unbind,
    disabled_binding_matches_context,
    feather_context_names::describe_context,
    keystroke_matches_partially, keystrokes_match_exactly, normalized_ctx_eq,
    ui_components::keystroke_input::{KeystrokeInput, StartRecording},
};

/// Gets the content of a file, `None` when there is none, and returns the new one, `None` to
/// remove the file.
pub type FileChange = Box<dyn FnOnce(Option<String>) -> Result<Option<String>>>;

/// Applies a [`FileChange`]. The settings dialog remembers what was there, for Cancel.
pub type ChangeFile = Rc<dyn Fn(PathBuf, FileChange, &mut App) -> Task<Result<()>>>;

pub fn saved_keymaps_dir() -> PathBuf {
    paths::config_dir().join("keymaps")
}

fn index_path() -> PathBuf {
    saved_keymaps_dir().join("index.json")
}

/// The changes on a built-in keymap, while a copy is in use.
fn own_path() -> PathBuf {
    saved_keymaps_dir().join("own.json")
}

#[derive(Clone, Debug, PartialEq)]
struct SavedKeymap {
    name: String,
    base: BaseKeymap,
    file: String,
}

#[derive(Clone, Debug, PartialEq)]
struct Index {
    /// The copy in use, `None` for a built-in keymap.
    active: Option<String>,
    own_base: BaseKeymap,
    keymaps: Vec<SavedKeymap>,
}

impl Index {
    fn parse(text: Option<&str>, base: BaseKeymap) -> Result<Self> {
        let Some(text) = text else {
            return Ok(Self {
                active: None,
                own_base: base,
                keymaps: Vec::new(),
            });
        };
        let value: Value = settings::parse_json_with_comments(text)
            .context("the list of your keymaps cannot be read")?;
        let text_of = |value: &Value, key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        };
        let keymaps = value
            .get("keymaps")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|keymap| {
                let file = text_of(keymap, "file")?;
                // A name that leaves the folder is not one that was written here.
                (!file.contains(['/', '\\'])).then_some(SavedKeymap {
                    name: text_of(keymap, "name")?,
                    base: BaseKeymap::from_names(&text_of(keymap, "base")?),
                    file,
                })
            })
            .collect();
        Ok(Self {
            active: text_of(&value, "active"),
            own_base: text_of(&value, "own_base")
                .map_or(base, |name| BaseKeymap::from_names(&name)),
            keymaps,
        })
    }

    fn to_text(&self) -> Result<String> {
        let keymaps: Vec<Value> = self
            .keymaps
            .iter()
            .map(|keymap| {
                json!({
                    "name": keymap.name,
                    "base": keymap.base.to_string(),
                    "file": keymap.file,
                })
            })
            .collect();
        Ok(serde_json::to_string_pretty(&json!({
            "active": self.active,
            "own_base": self.own_base.to_string(),
            "keymaps": keymaps,
        }))?)
    }

    fn find(&self, name: &str) -> Option<&SavedKeymap> {
        self.keymaps.iter().find(|keymap| keymap.name == name)
    }

    /// Why `name` cannot be given to a copy, other than the one called `current`.
    fn refusal(&self, name: &str, current: Option<&str>) -> Option<&'static str> {
        if name.is_empty() {
            Some("A keymap needs a name.")
        } else if current != Some(name)
            && (self.find(name).is_some() || BaseKeymap::names().any(|base| base == name))
        {
            Some("There is a keymap with this name already.")
        } else {
            None
        }
    }

    fn free_file(&self, name: &str) -> String {
        let stem: String = name
            .chars()
            .map(|character| {
                if character.is_alphanumeric() {
                    character.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let taken = |file: &str| {
            file == "index.json"
                || file == "own.json"
                || self.keymaps.iter().any(|keymap| keymap.file == file)
        };
        let mut file = format!("{stem}.json");
        let mut number = 1;
        while taken(&file) {
            number += 1;
            file = format!("{stem}-{number}.json");
        }
        file
    }
}

/// A keymap that can be chosen.
#[derive(Clone, Debug)]
pub enum KeymapChoice {
    BuiltIn(BaseKeymap),
    /// A copy of the user, by its name.
    Saved(String),
}

/// The names of the copies of the user.
pub fn saved_keymap_names(fs: Arc<dyn Fs>, cx: &App) -> Task<Result<Vec<String>>> {
    cx.spawn(async move |_| {
        if !fs.is_file(&index_path()).await {
            return Ok(Vec::new());
        }
        let text = fs.load(&index_path()).await?;
        let index = Index::parse(Some(&text), BaseKeymap::default())?;
        Ok(index
            .keymaps
            .into_iter()
            .map(|keymap| keymap.name)
            .collect())
    })
}

/// Chooses a keymap outside of the settings dialog, where nothing is taken back by a Cancel.
pub fn use_keymap(fs: Arc<dyn Fs>, choice: KeymapChoice, cx: &App) -> Task<Result<()>> {
    let change_file: ChangeFile = Rc::new({
        let fs = fs.clone();
        move |path: PathBuf, change: FileChange, cx: &mut App| {
            let fs = fs.clone();
            cx.spawn(async move |_| {
                let previous = if fs.is_file(&path).await {
                    Some(fs.load(&path).await?)
                } else {
                    None
                };
                let new_text = change(previous.clone())?;
                if new_text == previous {
                    return Ok(());
                }
                match new_text {
                    Some(text) => {
                        if let Some(parent) = path.parent() {
                            fs.create_dir(parent).await?;
                        }
                        fs.atomic_write(path, text).await
                    }
                    None => fs.remove_file(&path, Default::default()).await,
                }
            })
        }
    });
    let change = match choice {
        KeymapChoice::BuiltIn(base) => SchemeChange::Use(base),
        KeymapChoice::Saved(name) => SchemeChange::UseSaved(name),
    };
    let files = Files { change_file, fs };
    cx.spawn(async move |cx| files.apply(change, cx).await)
}

#[derive(Clone, Debug)]
enum SchemeChange {
    Use(BaseKeymap),
    UseSaved(String),
    Duplicate(String),
    Rename(String, String),
    Delete(String),
    Restore,
}

#[derive(Clone)]
struct Files {
    change_file: ChangeFile,
    fs: Arc<dyn Fs>,
}

impl Files {
    async fn change(&self, path: PathBuf, change: FileChange, cx: &mut AsyncApp) -> Result<()> {
        cx.update(|cx| (self.change_file)(path, change, cx)).await
    }

    /// Reads behind the writes that are still waiting.
    async fn read(&self, path: PathBuf, cx: &mut AsyncApp) -> Result<Option<String>> {
        let found = Rc::new(RefCell::new(None));
        let target = found.clone();
        self.change(
            path,
            Box::new(move |previous| {
                target.borrow_mut().clone_from(&previous);
                Ok(previous)
            }),
            cx,
        )
        .await?;
        Ok(found.take())
    }

    async fn write(&self, path: PathBuf, text: Option<String>, cx: &mut AsyncApp) -> Result<()> {
        self.change(path, Box::new(move |_| Ok(text)), cx).await
    }

    fn set_base(&self, base: BaseKeymap, cx: &mut AsyncApp) {
        let fs = self.fs.clone();
        cx.update(|cx| {
            SettingsStore::global(cx).update_settings_file(fs, move |content, _| {
                content.base_keymap = Some(base.into());
            });
        });
    }

    /// Every file that is written over has been read and kept first.
    async fn apply(&self, change: SchemeChange, cx: &mut AsyncApp) -> Result<()> {
        let base = cx.update(|cx| *BaseKeymap::get_global(cx));
        let mut index = Index::parse(self.read(index_path(), cx).await?.as_deref(), base)?;
        let keymap_file = paths::keymap_file().clone();
        let initial = || settings::initial_keymap_content().into_owned();
        let current = self
            .read(keymap_file.clone(), cx)
            .await?
            .unwrap_or_else(initial);
        let folder = saved_keymaps_dir();
        let active_file = index
            .active
            .as_deref()
            .and_then(|name| index.find(name))
            .map(|keymap| folder.join(&keymap.file));

        match change {
            SchemeChange::Use(new_base) => {
                if let Some(active_file) = active_file {
                    let own = self.read(own_path(), cx).await?.unwrap_or_else(initial);
                    self.write(active_file, Some(current), cx).await?;
                    self.write(keymap_file, Some(own), cx).await?;
                    index.active = None;
                }
                index.own_base = new_base;
                self.set_base(new_base, cx);
            }
            SchemeChange::UseSaved(name) => {
                if index.active.as_deref() == Some(name.as_str()) {
                    return Ok(());
                }
                let keymap = index
                    .find(&name)
                    .context("there is no such keymap")?
                    .clone();
                let text = self
                    .read(folder.join(&keymap.file), cx)
                    .await?
                    .with_context(|| format!("the file of “{name}” is missing"))?;
                match active_file {
                    Some(active_file) => self.write(active_file, Some(current), cx).await?,
                    None => {
                        index.own_base = base;
                        self.write(own_path(), Some(current), cx).await?;
                    }
                }
                self.write(keymap_file, Some(text), cx).await?;
                index.active = Some(name);
                self.set_base(keymap.base, cx);
            }
            SchemeChange::Duplicate(name) => {
                if let Some(refusal) = index.refusal(&name, None) {
                    anyhow::bail!(refusal);
                }
                match active_file {
                    Some(active_file) => self.write(active_file, Some(current.clone()), cx).await?,
                    None => {
                        index.own_base = base;
                        self.write(own_path(), Some(current.clone()), cx).await?;
                    }
                }
                let file = index.free_file(&name);
                self.write(folder.join(&file), Some(current), cx).await?;
                index.keymaps.push(SavedKeymap {
                    name: name.clone(),
                    base,
                    file,
                });
                index.active = Some(name);
            }
            SchemeChange::Rename(from, to) => {
                if let Some(refusal) = index.refusal(&to, Some(&from)) {
                    anyhow::bail!(refusal);
                }
                if let Some(keymap) = index.keymaps.iter_mut().find(|keymap| keymap.name == from) {
                    keymap.name = to.clone();
                }
                if index.active.as_deref() == Some(from.as_str()) {
                    index.active = Some(to);
                }
            }
            SchemeChange::Delete(name) => {
                let keymap = index
                    .find(&name)
                    .context("there is no such keymap")?
                    .clone();
                if index.active.as_deref() == Some(name.as_str()) {
                    let own = self.read(own_path(), cx).await?.unwrap_or_else(initial);
                    self.write(keymap_file, Some(own), cx).await?;
                    index.active = None;
                    self.set_base(index.own_base, cx);
                }
                self.write(folder.join(&keymap.file), None, cx).await?;
                index.keymaps.retain(|keymap| keymap.name != name);
            }
            SchemeChange::Restore => {
                return self.write(keymap_file, Some(initial()), cx).await;
            }
        }
        self.write(index_path(), Some(index.to_text()?), cx).await
    }
}

#[derive(Clone, Debug)]
struct Shortcut {
    keystrokes: Rc<[KeybindingKeystroke]>,
    text: SharedString,
    context: Option<SharedString>,
    source: KeybindSource,
    arguments: Option<SharedString>,
}

impl Shortcut {
    fn target<'a>(&'a self, action: &'a str) -> settings::KeybindUpdateTarget<'a> {
        settings::KeybindUpdateTarget {
            context: self.context.as_ref().map(|context| context.as_ref()),
            keystrokes: &self.keystrokes,
            action_name: action,
            action_arguments: self.arguments.as_ref().map(|arguments| arguments.as_ref()),
        }
    }

    fn is_same(&self, other: &Self) -> bool {
        self.looks_same(other) && self.context == other.context
    }

    /// Where the shortcut works, in plain words.
    fn place(context: Option<&str>) -> String {
        context.map_or_else(
            || "Everywhere".to_string(),
            |context| describe_context(context, &mut Vec::new()),
        )
    }

    /// Whether the two are one shortcut to the user, who sees no context.
    fn looks_same(&self, other: &Self) -> bool {
        keystrokes_match_exactly(&self.keystrokes, &other.keystrokes)
            && self.arguments == other.arguments
    }
}

#[derive(Clone)]
struct ActionRow {
    name: &'static str,
    category: SharedString,
    title: SharedString,
    /// In the order of precedence, the weakest first.
    shortcuts: Vec<Shortcut>,
}

impl ActionRow {
    /// Each shortcut once, as the user sees it.
    fn shown(&self) -> Vec<&Shortcut> {
        let mut shown: Vec<&Shortcut> = Vec::new();
        for shortcut in self.shortcuts.iter().rev() {
            if !shown.iter().any(|other| other.looks_same(shortcut)) {
                shown.push(shortcut);
            }
        }
        shown.reverse();
        shown
    }
}

/// The category and the name of an action, from `editor::MoveUp` as `Editor` and `Move up`.
fn names_of(action_name: &str) -> (SharedString, SharedString) {
    let humanized = command_palette::humanize_action_name(action_name);
    let (category, title) = humanized
        .split_once(": ")
        .unwrap_or(("other", humanized.as_str()));
    let category = category.strip_prefix("feather ").unwrap_or(category);
    let capitalized = |text: &str| {
        let mut characters = text.chars();
        characters.next().map_or_else(String::new, |first| {
            first.to_uppercase().chain(characters).collect()
        })
    };
    (
        capitalized(category.trim()).into(),
        capitalized(title.trim()).into(),
    )
}

fn actions_of(cx: &App) -> Vec<ActionRow> {
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    let bindings: Vec<&gpui::KeyBinding> = keymap.bindings().collect();
    let mut shortcuts: HashMap<&'static str, Vec<Shortcut>> = HashMap::default();
    for (index, &binding) in bindings.iter().enumerate() {
        if gpui::is_unbind(binding.action())
            || gpui::is_no_action(binding.action())
            || binding_is_unbound_by_unbind(binding, index, &bindings)
        {
            continue;
        }
        let switched_off = bindings.iter().skip(index + 1).any(|later| {
            gpui::is_no_action(later.action())
                && keystrokes_match_exactly(later.keystrokes(), binding.keystrokes())
                && disabled_binding_matches_context(later, binding)
        });
        if switched_off {
            continue;
        }
        shortcuts
            .entry(binding.action().name())
            .or_default()
            .push(Shortcut {
                keystrokes: Rc::from(binding.keystrokes()),
                text: ui::text_for_keybinding_keystrokes(binding.keystrokes(), cx).into(),
                context: binding
                    .predicate()
                    .map(|predicate| predicate.to_string().into()),
                source: binding
                    .meta()
                    .map(KeybindSource::from_meta)
                    .unwrap_or(KeybindSource::Unknown),
                arguments: binding.action_input(),
            });
    }

    let mut rows: Vec<ActionRow> = cx
        .all_action_names()
        .iter()
        .filter(|&&name| name != gpui::NoAction.name() && !name.ends_with("::Unbind"))
        // They are for the development of Feather itself.
        .filter(|&&name| !name.starts_with("dev::") && !name.starts_with("remote_debug::"))
        .map(|&name| {
            let (category, title) = names_of(name);
            ActionRow {
                name,
                category,
                title,
                shortcuts: shortcuts.remove(name).unwrap_or_default(),
            }
        })
        .collect();
    rows.sort_by(|first, second| {
        (&first.category, &first.title).cmp(&(&second.category, &second.title))
    });
    rows
}

fn contexts_overlap(first: Option<&str>, second: Option<&str>) -> bool {
    let (Some(first), Some(second)) = (first, second) else {
        return true;
    };
    match (
        gpui::KeyBindingContextPredicate::parse(first),
        gpui::KeyBindingContextPredicate::parse(second),
    ) {
        (Ok(first), Ok(second)) => normalized_ctx_eq(&first, &second),
        _ => first == second,
    }
}

/// The bindings of other actions that take the same keys in an overlapping place.
fn conflicts(
    rows: &[ActionRow],
    action: &str,
    keystrokes: &[KeybindingKeystroke],
    context: Option<&str>,
) -> Vec<(&'static str, SharedString, Shortcut)> {
    let mut found: Vec<(&'static str, SharedString, Shortcut)> = Vec::new();
    for row in rows.iter().filter(|row| row.name != action) {
        for shortcut in &row.shortcuts {
            let is_user = shortcut.source == KeybindSource::User;
            let taken = keystrokes_match_exactly(&shortcut.keystrokes, keystrokes)
                && contexts_overlap(shortcut.context.as_deref(), context);
            let listed = found.iter().any(|(name, _, other)| {
                *name == row.name
                    && other.is_same(shortcut)
                    && (other.source == KeybindSource::User) == is_user
            });
            if taken && !listed {
                found.push((row.name, row.title.clone(), shortcut.clone()));
            }
        }
    }
    // A user's entry is removed before the default under it is switched off.
    found.sort_by_key(|(_, _, shortcut)| shortcut.source != KeybindSource::User);
    found
}

fn matches_shortcut(row: &ActionRow, query: &[KeybindingKeystroke]) -> bool {
    row.shortcuts.iter().any(|shortcut| {
        !query.is_empty()
            && shortcut.keystrokes.windows(query.len()).any(|window| {
                query
                    .iter()
                    .zip(window)
                    .all(|(query, keystroke)| keystroke_matches_partially(query, keystroke))
            })
    })
}

fn matches_name(row: &ActionRow, query: &str) -> bool {
    let name = format!("{} {} {}", row.category, row.title, row.name).to_lowercase();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| name.contains(word))
}

/// What the file of the user must hold so that `action` has its shortcuts of the keymap again.
/// Entries of other actions, and comments, stay.
fn without_action(
    mut contents: String,
    action: &str,
    aliases: &HashMap<&'static str, &'static str>,
) -> Result<String> {
    let tab_size = settings::infer_json_indent_size(&contents);
    loop {
        let sections: Vec<Value> = settings::parse_json_with_comments(&contents)
            .context("keymap.json has a mistake and is left as it is")?;
        let found = sections.iter().enumerate().find_map(|(index, section)| {
            let entries = |kind: &str| section.get(kind).and_then(Value::as_object);
            let count = entries("bindings").map_or(0, |entries| entries.len())
                + entries("unbind").map_or(0, |entries| entries.len());
            ["bindings", "unbind"].into_iter().find_map(|kind| {
                entries(kind)?.iter().find_map(|(keys, value)| {
                    let name = match value {
                        Value::String(name) => name.as_str(),
                        Value::Array(items) => items.first()?.as_str()?,
                        _ => return None,
                    };
                    let name = aliases.get(name).copied().unwrap_or(name);
                    (name == action).then(|| (index, kind, keys.clone(), count))
                })
            })
        });
        let Some((index, kind, keys, count)) = found else {
            return Ok(contents);
        };
        let whole_section: &[&str] = &[];
        let entry = [kind, keys.as_str()];
        let path = if count == 1 {
            whole_section
        } else {
            &entry[..]
        };
        let (range, replacement): (Range<usize>, String) =
            settings::replace_top_level_array_value_in_json_text(
                &contents, path, None, None, index, tab_size,
            );
        let previous = contents.clone();
        contents.replace_range(range, &replacement);
        anyhow::ensure!(contents != previous, "keymap.json could not be changed");
    }
}

enum Row {
    Category(SharedString, bool),
    Action(usize),
}

struct Adding {
    action: &'static str,
    title: SharedString,
    input: Entity<KeystrokeInput>,
    context_field: Entity<InputField>,
    _subscription: Subscription,
}

enum Naming {
    Duplicate,
    Rename(String),
    /// The abbreviation of this action, which Search Everywhere finds it by.
    Abbreviation(&'static str),
}

/// The abbreviations of an action: the entries of `command_aliases` that name it.
fn abbreviations_of(action: &str, cx: &App) -> Vec<String> {
    let mut abbreviations: Vec<String> = WorkspaceSettings::get_global(cx)
        .command_aliases
        .iter()
        .filter(|(_, target)| {
            let target: &str = (*target).as_ref();
            target == action
        })
        .map(|(abbreviation, _)| abbreviation.clone())
        .collect();
    abbreviations.sort();
    abbreviations
}

/// Gives an action one more abbreviation, or takes one away.
fn set_abbreviation(
    content: &mut settings::SettingsContent,
    action: &str,
    abbreviation: &str,
    is_added: bool,
) {
    let aliases = &mut content.workspace.command_aliases;
    if is_added {
        aliases.insert(
            abbreviation.to_string(),
            settings::CommandAliasTarget::new(action),
        );
    } else {
        aliases.remove(abbreviation);
    }
}

pub struct KeymapPage {
    files: Files,
    rows: Vec<ActionRow>,
    index: Option<Index>,
    search: Entity<Editor>,
    shortcut_search: Entity<KeystrokeInput>,
    by_shortcut: bool,
    expanded: BTreeSet<SharedString>,
    selected: Option<&'static str>,
    adding: Option<Adding>,
    naming: Option<Naming>,
    name_field: Entity<InputField>,
    error: Option<SharedString>,
    /// Told after a change, so that the dialog can offer Apply.
    on_change: Rc<dyn Fn(&mut App)>,
    focus_handle: FocusHandle,
    scroll_handle: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl KeymapPage {
    pub fn new(
        fs: Arc<dyn Fs>,
        change_file: ChangeFile,
        on_change: Rc<dyn Fn(&mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Search by action name", window, cx);
            editor
        });
        let shortcut_search = cx.new(|cx| {
            let mut input = KeystrokeInput::new(None, window, cx);
            input.set_search(true);
            input
        });
        let name_field = cx.new(|cx| InputField::new(window, cx, "Name").tab_index(0));
        let subscriptions = vec![
            cx.subscribe(&search, |_, _, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    cx.notify();
                }
            }),
            cx.subscribe(&shortcut_search, |_, _, _: &(), cx| cx.notify()),
            cx.observe_global::<KeymapEventChannel>(|this, cx| {
                this.rows = actions_of(cx);
                cx.notify();
            }),
            cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
        ];
        let mut this = Self {
            files: Files { change_file, fs },
            rows: actions_of(cx),
            index: None,
            search,
            shortcut_search,
            by_shortcut: false,
            expanded: BTreeSet::new(),
            selected: None,
            adding: None,
            naming: None,
            name_field,
            error: None,
            on_change,
            focus_handle: cx.focus_handle(),
            scroll_handle: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        this.load_index(cx);
        this
    }

    fn load_index(&mut self, cx: &mut Context<Self>) {
        let files = self.files.clone();
        cx.spawn(async move |this, cx| {
            let base = cx.update(|cx| *BaseKeymap::get_global(cx));
            let index = files
                .read(index_path(), cx)
                .await
                .and_then(|text| Index::parse(text.as_deref(), base));
            this.update(cx, |this, cx| {
                match index {
                    Ok(index) => this.index = Some(index),
                    Err(error) => this.error = Some(format!("{error:#}").into()),
                }
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    fn change_scheme(&mut self, change: SchemeChange, cx: &mut Context<Self>) {
        self.error = None;
        self.naming = None;
        let files = self.files.clone();
        cx.spawn(async move |this, cx| {
            let result = files.apply(change, cx).await;
            this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.error = Some(format!("The keymap was not changed: {error:#}").into());
                }
                this.load_index(cx);
                (this.on_change)(cx);
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    /// Changes `keymap.json` through `edit`, which gets the content or the initial one.
    fn change_keymap(
        &mut self,
        edit: impl 'static + FnOnce(String) -> Result<String>,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        let change: FileChange = Box::new(move |previous| {
            let contents =
                previous.unwrap_or_else(|| settings::initial_keymap_content().into_owned());
            edit(contents).map(Some)
        });
        let written = (self.files.change_file)(paths::keymap_file().clone(), change, cx);
        cx.spawn(async move |this, cx| {
            let result = written.await;
            this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.error = Some(format!("The shortcut was not changed: {error:#}").into());
                }
                (this.on_change)(cx);
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    fn row(&self, action: &str) -> Option<&ActionRow> {
        self.rows.iter().find(|row| row.name == action)
    }

    fn start_adding(&mut self, action: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.row(action) else {
            return;
        };
        let title = row.title.clone();
        // A new shortcut applies where the action's own ones do.
        let context = row
            .shortcuts
            .last()
            .and_then(|shortcut| shortcut.context.clone())
            .unwrap_or_default();
        let input = cx.new(|cx| KeystrokeInput::new(None, window, cx));
        let context_field = cx.new(|cx| {
            let field = InputField::new(window, cx, "Everywhere")
                .label("Where (key context)")
                .tab_index(0);
            field.set_text(&context, window, cx);
            field
        });
        let subscription = cx.subscribe(&input, |_, _, _: &(), cx| cx.notify());
        input.update(cx, |input, cx| {
            input.start_recording(&StartRecording, window, cx)
        });
        self.error = None;
        self.selected = Some(action);
        self.adding = Some(Adding {
            action,
            title,
            input,
            context_field,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn new_shortcut(&self, cx: &App) -> Option<(Vec<KeybindingKeystroke>, Option<String>)> {
        let adding = self.adding.as_ref()?;
        let keystrokes = adding.input.read(cx).keystrokes().to_vec();
        let context = adding.context_field.read(cx).text(cx).trim().to_string();
        Some((keystrokes, (!context.is_empty()).then_some(context)))
    }

    fn confirm_adding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(action) = self.adding.as_ref().map(|adding| adding.action) else {
            return;
        };
        let Some((keystrokes, context)) = self.new_shortcut(cx) else {
            return;
        };
        let refusal = if keystrokes.is_empty() {
            Some("Press the shortcut first.")
        } else if context
            .as_deref()
            .is_some_and(|context| gpui::KeyBindingContextPredicate::parse(context).is_err())
        {
            Some("The key context is not one that can be read.")
        } else if cx.build_action(action, None).is_err() {
            Some("This action needs arguments. Add its shortcut in keymap.json.")
        } else {
            None
        };
        if let Some(refusal) = refusal {
            self.error = Some(refusal.into());
            cx.notify();
            return;
        }
        let others = conflicts(&self.rows, action, &keystrokes, context.as_deref());
        if others.is_empty() {
            self.add_shortcut(action, keystrokes, context, Vec::new(), cx);
            return;
        }
        let names: Vec<&str> = others
            .iter()
            .map(|(_, title, _)| title.as_ref())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let detail = format!(
            "This shortcut is already assigned to other actions. Do you want to remove the other \
             assignments?\n\nAlready assigned to: {}",
            names.join(", ")
        );
        let answer = window.prompt(
            PromptLevel::Warning,
            "Warning",
            Some(&detail),
            &["Remove", "Keep", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let answer = answer.await?;
            this.update(cx, |this, cx| match answer {
                0 => this.add_shortcut(action, keystrokes, context, others, cx),
                1 => this.add_shortcut(action, keystrokes, context, Vec::new(), cx),
                _ => {}
            })
        })
        .detach_and_log_err(cx);
    }

    fn add_shortcut(
        &mut self,
        action: &'static str,
        keystrokes: Vec<KeybindingKeystroke>,
        context: Option<String>,
        removed: Vec<(&'static str, SharedString, Shortcut)>,
        cx: &mut Context<Self>,
    ) {
        self.adding = None;
        let mapper = cx.keyboard_mapper().clone();
        let aliases = cx.deprecated_actions_to_preferred_actions().clone();
        let os = cx.platform_info().os;
        self.change_keymap(
            move |mut contents| {
                let tab_size = settings::infer_json_indent_size(&contents);
                for (other, _, shortcut) in &removed {
                    contents = KeymapFile::update_keybinding(
                        settings::KeybindUpdateOperation::Remove {
                            target: shortcut.target(other),
                            target_keybind_source: shortcut.source,
                        },
                        contents,
                        tab_size,
                        mapper.as_ref(),
                        &aliases,
                        os,
                    )?;
                }
                KeymapFile::update_keybinding(
                    settings::KeybindUpdateOperation::add(settings::KeybindUpdateTarget {
                        context: context.as_deref(),
                        keystrokes: &keystrokes,
                        action_name: action,
                        action_arguments: None,
                    }),
                    contents,
                    tab_size,
                    mapper.as_ref(),
                    &aliases,
                    os,
                )
            },
            cx,
        );
        cx.notify();
    }

    fn remove_shortcut(
        &mut self,
        action: &'static str,
        shortcut: Shortcut,
        cx: &mut Context<Self>,
    ) {
        // Every binding behind the shortcut goes, in every context, the user's first.
        let mut bindings: Vec<Shortcut> = self
            .row(action)
            .map(|row| {
                row.shortcuts
                    .iter()
                    .filter(|other| other.looks_same(&shortcut))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        bindings.sort_by_key(|binding| {
            (
                binding.source != KeybindSource::User,
                binding.context.clone(),
            )
        });
        bindings.dedup_by_key(|binding| {
            (
                binding.source == KeybindSource::User,
                binding.context.clone(),
            )
        });

        let mapper = cx.keyboard_mapper().clone();
        let aliases = cx.deprecated_actions_to_preferred_actions().clone();
        let os = cx.platform_info().os;
        self.change_keymap(
            move |mut contents| {
                let tab_size = settings::infer_json_indent_size(&contents);
                for binding in &bindings {
                    contents = KeymapFile::update_keybinding(
                        settings::KeybindUpdateOperation::Remove {
                            target: binding.target(action),
                            target_keybind_source: binding.source,
                        },
                        contents,
                        tab_size,
                        mapper.as_ref(),
                        &aliases,
                        os,
                    )?;
                }
                Ok(contents)
            },
            cx,
        );
    }

    fn reset_action(&mut self, action: &'static str, cx: &mut Context<Self>) {
        let aliases = cx.deprecated_actions_to_preferred_actions().clone();
        self.change_keymap(
            move |contents| without_action(contents, action, &aliases),
            cx,
        );
    }

    fn user_shortcuts(&self) -> usize {
        self.rows
            .iter()
            .flat_map(|row| &row.shortcuts)
            .filter(|shortcut| shortcut.source == KeybindSource::User)
            .count()
    }

    /// Asks first and names what is lost.
    fn ask_then(
        &mut self,
        title: String,
        detail: String,
        answer_label: &'static str,
        change: SchemeChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &title,
            Some(&detail),
            &[answer_label, "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await? == 0 {
                this.update(cx, |this, cx| this.change_scheme(change, cx))?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn visible_rows(&self, cx: &App) -> Vec<Row> {
        let name_query = self.search.read(cx).text(cx);
        let keystrokes = if self.by_shortcut {
            self.shortcut_search.read(cx).keystrokes().to_vec()
        } else {
            Vec::new()
        };
        let searching = !name_query.trim().is_empty() || !keystrokes.is_empty();
        let mut visible = Vec::new();
        let mut category: Option<&SharedString> = None;
        for (index, row) in self.rows.iter().enumerate() {
            if !matches_name(row, &name_query)
                || (!keystrokes.is_empty() && !matches_shortcut(row, &keystrokes))
            {
                continue;
            }
            let expanded = searching || self.expanded.contains(&row.category);
            if category != Some(&row.category) {
                category = Some(&row.category);
                visible.push(Row::Category(row.category.clone(), expanded));
            }
            if expanded {
                visible.push(Row::Action(index));
            }
        }
        visible
    }

    fn move_selection(&mut self, step: isize, cx: &mut Context<Self>) {
        let visible = self.visible_rows(cx);
        let actions: Vec<(usize, &'static str)> = visible
            .iter()
            .enumerate()
            .filter_map(|(position, row)| match row {
                Row::Action(index) => self.rows.get(*index).map(|row| (position, row.name)),
                Row::Category(..) => None,
            })
            .collect();
        let current = actions
            .iter()
            .position(|(_, name)| Some(*name) == self.selected);
        let next = match current {
            Some(current) => current
                .saturating_add_signed(step)
                .min(actions.len().saturating_sub(1)),
            None => 0,
        };
        if let Some(&(position, name)) = actions.get(next) {
            self.selected = Some(name);
            self.scroll_handle
                .scroll_to_item(position, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn set_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        let category = self
            .selected
            .and_then(|action| self.row(action))
            .map(|row| row.category.clone());
        match category {
            Some(category) if expanded => {
                self.expanded.insert(category);
            }
            Some(category) => {
                self.expanded.remove(&category);
            }
            // Without a selection, the whole tree opens or closes.
            None if expanded => {
                self.expanded = self.rows.iter().map(|row| row.category.clone()).collect();
            }
            None => self.expanded.clear(),
        }
        cx.notify();
    }

    fn render_row(&self, row: &Row, position: usize, cx: &mut Context<Self>) -> AnyElement {
        match row {
            Row::Category(category, expanded) => {
                let category = category.clone();
                h_flex()
                    .id(("keymap-category", position))
                    .h_6()
                    .w_full()
                    .px_2()
                    .gap_1()
                    .cursor_pointer()
                    .child(
                        Icon::new(if *expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(IconSize::Small)
                        .color(Color::Muted),
                    )
                    .child(Label::new(category.clone()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.expanded.remove(&category) {
                            this.expanded.insert(category.clone());
                        }
                        this.selected = None;
                        cx.notify();
                    }))
                    .into_any_element()
            }
            Row::Action(index) => {
                let Some(action) = self.rows.get(*index) else {
                    return gpui::Empty.into_any_element();
                };
                let name = action.name;
                let shortcuts: Vec<Shortcut> = action.shown().into_iter().cloned().collect();
                let abbreviations = abbreviations_of(name, cx);
                let text = shortcuts
                    .iter()
                    .map(|shortcut| shortcut.text.to_string())
                    .chain(
                        abbreviations
                            .iter()
                            .map(|abbreviation| format!("“{abbreviation}”")),
                    )
                    .collect::<Vec<_>>()
                    .join(",  ");
                let is_selected = self.selected == Some(name);
                let item = h_flex()
                    .id(("keymap-action", position))
                    .h_6()
                    .w_full()
                    .pl_8()
                    .pr_2()
                    .gap_2()
                    .justify_between()
                    .when(is_selected, |this| {
                        this.bg(cx.theme().colors().element_selected)
                    })
                    // The name keeps its room, and many shortcuts are cut off.
                    .child(div().flex_none().child(Label::new(action.title.clone())))
                    .child(
                        h_flex().min_w_0().justify_end().child(
                            Label::new(text)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        ),
                    )
                    .tooltip(Tooltip::text(name))
                    .on_click(
                        cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                            this.selected = Some(name);
                            if event.click_count() > 1 {
                                this.start_adding(name, window, cx);
                            } else {
                                window.focus(&this.focus_handle, cx);
                            }
                            cx.notify();
                        }),
                    );
                let page = cx.weak_entity();
                right_click_menu(("keymap-menu", position))
                    .trigger(move |_, _, _| item)
                    .menu(move |window, cx| {
                        action_menu(
                            page.clone(),
                            name,
                            shortcuts.clone(),
                            abbreviations.clone(),
                            window,
                            cx,
                        )
                    })
                    .into_any_element()
            }
        }
    }

    fn render_keymaps(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let base = *BaseKeymap::get_global(cx);
        let index = self.index.clone();
        let active = index.as_ref().and_then(|index| index.active.clone());
        let label: SharedString = active.clone().unwrap_or_else(|| base.to_string()).into();
        let page = cx.weak_entity();
        let saved: Vec<String> = index
            .iter()
            .flat_map(|index| &index.keymaps)
            .map(|keymap| keymap.name.clone())
            .collect();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for (name, base) in BaseKeymap::OPTIONS {
                let page = page.clone();
                menu = menu.entry(name, None, move |_, cx| {
                    page.update(cx, |this, cx| {
                        this.change_scheme(SchemeChange::Use(base), cx)
                    })
                    .log_err();
                });
            }
            if !saved.is_empty() {
                menu = menu.separator();
            }
            for name in saved.clone() {
                let page = page.clone();
                menu = menu.entry(name.clone(), None, move |_, cx| {
                    page.update(cx, |this, cx| {
                        this.change_scheme(SchemeChange::UseSaved(name.clone()), cx)
                    })
                    .log_err();
                });
            }
            menu
        });
        let button = |id: &'static str, label: &'static str| {
            Button::new(id, label)
                .style(ButtonStyle::OutlinedGhost)
                .tab_index(0_isize)
        };
        let changes = self.user_shortcuts();

        h_flex()
            .gap_2()
            .flex_wrap()
            .child(Label::new("Keymap:"))
            .child(DropdownMenu::new("keymap-scheme", label.clone(), menu).tab_index(0))
            .child(
                button("keymap-duplicate", "Duplicate").on_click(cx.listener({
                    let label = label.clone();
                    move |this, _, window, cx| {
                        this.naming = Some(Naming::Duplicate);
                        let name = format!("{label} copy");
                        this.name_field
                            .update(cx, |field, cx| field.set_text(&name, window, cx));
                        window.focus(&this.name_field.focus_handle(cx), cx);
                        cx.notify();
                    }
                })),
            )
            .when_some(active, |this, active| {
                this.child(button("keymap-rename", "Rename").on_click(cx.listener({
                    let active = active.clone();
                    move |this, _, window, cx| {
                        this.naming = Some(Naming::Rename(active.clone()));
                        this.name_field
                            .update(cx, |field, cx| field.set_text(&active, window, cx));
                        window.focus(&this.name_field.focus_handle(cx), cx);
                        cx.notify();
                    }
                })))
                .child(button("keymap-delete", "Delete").on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.ask_then(
                            format!("Delete the keymap “{active}”?"),
                            format!("Its {changes} shortcuts of yours are lost."),
                            "Delete",
                            SchemeChange::Delete(active.clone()),
                            window,
                            cx,
                        )
                    },
                )))
            })
            .when(changes > 0, |this| {
                this.child(
                    button("keymap-restore", "Restore Defaults").on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.ask_then(
                                format!("Restore the defaults of “{label}”?"),
                                format!(
                                    "Your {changes} changed shortcuts, and anything else in \
                                 keymap.json, are removed."
                                ),
                                "Restore",
                                SchemeChange::Restore,
                                window,
                                cx,
                            )
                        },
                    )),
                )
            })
            .into_any_element()
    }

    fn confirm_name(&mut self, cx: &mut Context<Self>) {
        let name = self.name_field.read(cx).text(cx).trim().to_string();
        let change = match &self.naming {
            Some(Naming::Duplicate) => SchemeChange::Duplicate(name),
            Some(Naming::Rename(from)) => SchemeChange::Rename(from.clone(), name),
            Some(Naming::Abbreviation(action)) => {
                let action = *action;
                self.add_abbreviation(action, name, cx);
                return;
            }
            None => return,
        };
        self.change_scheme(change, cx);
    }

    fn add_abbreviation(
        &mut self,
        action: &'static str,
        abbreviation: String,
        cx: &mut Context<Self>,
    ) {
        let owner = WorkspaceSettings::get_global(cx)
            .command_aliases
            .get(&abbreviation)
            .map(|target| target.as_ref().to_string());
        let refusal = if abbreviation.is_empty() {
            Some("Type the abbreviation first.".to_string())
        } else {
            owner
                .filter(|owner| owner != action)
                .map(|owner| format!("The abbreviation is taken by “{}”.", names_of(&owner).1))
        };
        if let Some(refusal) = refusal {
            self.error = Some(refusal.into());
            cx.notify();
            return;
        }
        self.naming = None;
        self.error = None;
        self.write_abbreviation(action, abbreviation, true, cx);
    }

    fn write_abbreviation(
        &mut self,
        action: &'static str,
        abbreviation: String,
        is_added: bool,
        cx: &mut Context<Self>,
    ) {
        SettingsStore::global(cx).update_settings_file(self.files.fs.clone(), move |content, _| {
            set_abbreviation(content, action, &abbreviation, is_added);
        });
        (self.on_change)(cx);
        cx.notify();
    }

    fn start_abbreviation(
        &mut self,
        action: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected = Some(action);
        self.error = None;
        self.naming = Some(Naming::Abbreviation(action));
        self.name_field
            .update(cx, |field, cx| field.set_text("", window, cx));
        let focus_handle = self.name_field.focus_handle(cx);
        // The menu that asked for the field takes the focus back when it closes.
        window.defer(cx, move |window, cx| window.focus(&focus_handle, cx));
        cx.notify();
    }

    fn render_adding(&self, adding: &Adding, cx: &mut Context<Self>) -> AnyElement {
        let others = self
            .new_shortcut(cx)
            .filter(|(keystrokes, _)| !keystrokes.is_empty())
            .map(|(keystrokes, context)| {
                conflicts(&self.rows, adding.action, &keystrokes, context.as_deref())
            })
            .unwrap_or_default();
        let names = others
            .iter()
            .map(|(_, title, _)| title.as_ref())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(", ");
        v_flex()
            .gap_2()
            .p_2()
            .border_1()
            .rounded_sm()
            .border_color(cx.theme().colors().border)
            .child(Label::new(format!("Keyboard Shortcut: {}", adding.title)))
            .child(adding.input.clone())
            .child(adding.context_field.clone())
            .child(
                Label::new(format!(
                    "Works in: {}",
                    Shortcut::place(
                        self.new_shortcut(cx)
                            .and_then(|(_, context)| context)
                            .as_deref()
                    )
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
            .when(!names.is_empty(), |this| {
                this.child(
                    Label::new(format!("Already assigned to: {names}"))
                        .size(LabelSize::Small)
                        .color(Color::Warning),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("keymap-add-ok", "OK")
                            .style(ButtonStyle::Filled)
                            .tab_index(0_isize)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.confirm_adding(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("keymap-add-cancel", "Cancel")
                            .style(ButtonStyle::Outlined)
                            .tab_index(0_isize)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.adding = None;
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_selected(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.selected.and_then(|action| self.row(action)) else {
            return Label::new("Select an action to change its shortcuts.")
                .size(LabelSize::Small)
                .color(Color::Muted)
                .into_any_element();
        };
        let name = row.name;
        let has_own = row
            .shortcuts
            .iter()
            .any(|shortcut| shortcut.source == KeybindSource::User);
        let shortcuts: Vec<Shortcut> = row.shown().into_iter().cloned().collect();
        h_flex()
            .gap_2()
            .flex_wrap()
            .child(
                Button::new("keymap-add", "Add Keyboard Shortcut")
                    .style(ButtonStyle::Outlined)
                    .tab_index(0_isize)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.start_adding(name, window, cx)),
                    ),
            )
            .children(
                shortcuts
                    .into_iter()
                    .enumerate()
                    .map(|(position, shortcut)| {
                        let contexts: BTreeSet<Option<SharedString>> = row
                            .shortcuts
                            .iter()
                            .filter(|other| other.looks_same(&shortcut))
                            .map(|other| other.context.clone())
                            .collect();
                        let places = contexts
                            .iter()
                            .map(|context| Shortcut::place(context.as_deref()))
                            .collect::<BTreeSet<_>>()
                            .into_iter()
                            .collect::<Vec<_>>()
                            .join("; ");
                        // The key context as keymap.json has it.
                        let written: SharedString = contexts
                            .iter()
                            .map(|context| context.as_deref().unwrap_or("Everywhere"))
                            .collect::<Vec<_>>()
                            .join(", ")
                            .into();
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new(
                                    ("keymap-remove", position),
                                    format!("Remove {}", shortcut.text),
                                )
                                .style(ButtonStyle::OutlinedGhost)
                                .tab_index(0_isize)
                                .tooltip(Tooltip::text(written.clone()))
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.remove_shortcut(name, shortcut.clone(), cx)
                                    },
                                )),
                            )
                            .child(
                                div()
                                    .id(("keymap-place", position))
                                    .child(
                                        Label::new(places)
                                            .size(LabelSize::Small)
                                            .color(Color::Muted),
                                    )
                                    .tooltip(Tooltip::text(written)),
                            )
                    }),
            )
            // A removed default leaves no binding behind, so this is offered for every action.
            .child(
                Button::new("keymap-reset", "Reset Shortcuts")
                    .style(ButtonStyle::OutlinedGhost)
                    .tab_index(0_isize)
                    .when(has_own, |this| this.color(Color::Accent))
                    .on_click(cx.listener(move |this, _, _, cx| this.reset_action(name, cx))),
            )
            .into_any_element()
    }
}

fn action_menu(
    page: WeakEntity<KeymapPage>,
    name: &'static str,
    shortcuts: Vec<Shortcut>,
    abbreviations: Vec<String>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    ContextMenu::build(window, cx, move |menu, _, _| {
        let add = page.clone();
        let mut menu = menu.entry("Add Keyboard Shortcut", None, move |window, cx| {
            add.update(cx, |this, cx| this.start_adding(name, window, cx))
                .log_err();
        });
        for shortcut in shortcuts.clone() {
            let page = page.clone();
            menu = menu.entry(format!("Remove {}", shortcut.text), None, move |_, cx| {
                page.update(cx, |this, cx| {
                    this.remove_shortcut(name, shortcut.clone(), cx)
                })
                .log_err();
            });
        }
        let abbreviate = page.clone();
        menu = menu.entry("Add Abbreviation…", None, move |window, cx| {
            abbreviate
                .update(cx, |this, cx| this.start_abbreviation(name, window, cx))
                .log_err();
        });
        for abbreviation in abbreviations.clone() {
            let page = page.clone();
            menu = menu.entry(
                format!("Remove Abbreviation “{abbreviation}”"),
                None,
                move |_, cx| {
                    page.update(cx, |this, cx| {
                        this.write_abbreviation(name, abbreviation.clone(), false, cx)
                    })
                    .log_err();
                },
            );
        }
        let reset = page.clone();
        menu.entry("Reset Shortcuts", None, move |_, cx| {
            reset
                .update(cx, |this, cx| this.reset_action(name, cx))
                .log_err();
        })
    })
}

impl Focusable for KeymapPage {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for KeymapPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let keymaps = self.render_keymaps(window, cx);
        let count = self.visible_rows(cx).len();
        let mut key_context = KeyContext::new_with_defaults(cx.platform_info().os);
        key_context.add("FeatherKeymap");
        key_context.add("menu");
        let bottom = match &self.adding {
            Some(adding) => self.render_adding(adding, cx),
            None => self.render_selected(cx),
        };

        v_flex()
            .size_full()
            .gap_2()
            .child(keymaps)
            .when(self.naming.is_some(), |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .on_action(
                            cx.listener(|this, _: &menu::Confirm, _, cx| this.confirm_name(cx)),
                        )
                        .on_action(cx.listener(|this, _: &menu::Cancel, _, cx| {
                            this.naming = None;
                            cx.notify();
                        }))
                        .child(Label::new(match self.naming {
                            Some(Naming::Abbreviation(_)) => "Abbreviation:",
                            _ => "Keymap name:",
                        }))
                        .child(div().w(rems(20.)).child(self.name_field.clone()))
                        .child(
                            Button::new("keymap-name-ok", "OK")
                                .style(ButtonStyle::Filled)
                                .tab_index(0_isize)
                                .on_click(cx.listener(|this, _, _, cx| this.confirm_name(cx))),
                        )
                        .child(
                            Button::new("keymap-name-cancel", "Cancel")
                                .style(ButtonStyle::Outlined)
                                .tab_index(0_isize)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.naming = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .border_1()
                            .border_color(cx.theme().colors().border)
                            .child(self.search.clone()),
                    )
                    .when(self.by_shortcut, |this| {
                        this.child(div().w(rems(18.)).child(self.shortcut_search.clone()))
                    })
                    .child(
                        IconButton::new("keymap-find-by-shortcut", IconName::Keyboard)
                            .tab_index(0_isize)
                            .toggle_state(self.by_shortcut)
                            .aria_label("Find Actions by Shortcut")
                            .tooltip(Tooltip::text("Find Actions by Shortcut"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.by_shortcut = !this.by_shortcut;
                                if this.by_shortcut {
                                    this.shortcut_search.update(cx, |input, cx| {
                                        input.start_recording(&StartRecording, window, cx)
                                    });
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(
                v_flex()
                    .id("keymap-tree")
                    .flex_1()
                    .min_h(rems(8.))
                    .rounded_sm()
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .key_context(key_context)
                    .track_focus(&self.focus_handle.clone().tab_index(0).tab_stop(true))
                    .on_action(
                        cx.listener(|this, _: &menu::SelectNext, _, cx| this.move_selection(1, cx)),
                    )
                    .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| {
                        this.move_selection(-1, cx)
                    }))
                    .on_action(
                        cx.listener(|this, _: &menu::SelectChild, _, cx| {
                            this.set_expanded(true, cx)
                        }),
                    )
                    .on_action(cx.listener(|this, _: &menu::SelectParent, _, cx| {
                        this.set_expanded(false, cx)
                    }))
                    .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                        if let Some(action) = this.selected {
                            this.start_adding(action, window, cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &DeleteBinding, _, cx| {
                        let last =
                            this.selected
                                .and_then(|action| this.row(action))
                                .and_then(|row| {
                                    let shortcut =
                                        row.shown().last().map(|&shortcut| shortcut.clone());
                                    Some(row.name).zip(shortcut)
                                });
                        if let Some((name, shortcut)) = last {
                            this.remove_shortcut(name, shortcut, cx);
                        }
                    }))
                    .child(
                        uniform_list(
                            "keymap-actions",
                            count,
                            cx.processor(|this, range: Range<usize>, _, cx| {
                                let rows = this.visible_rows(cx);
                                range
                                    .filter_map(|position| {
                                        let row = rows.get(position)?;
                                        Some(this.render_row(row, position, cx))
                                    })
                                    .collect()
                            }),
                        )
                        .size_full()
                        .track_scroll(&self.scroll_handle),
                    ),
            )
            .children(
                self.error
                    .clone()
                    .map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
            )
            .child(bottom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resetting_an_action_keeps_the_others_and_the_comments() {
        let contents = "// mine\n[\n  {\n    \"context\": \"Editor\",\n    \"bindings\": {\n      \"ctrl-1\": \"editor::MoveUp\",\n      \"ctrl-2\": \"editor::MoveDown\"\n    }\n  },\n  {\n    \"unbind\": {\n      \"ctrl-3\": \"editor::MoveUp\"\n    }\n  }\n]\n";

        let result = without_action(contents.to_string(), "editor::MoveUp", &HashMap::default())
            .expect("changed");

        assert!(result.starts_with("// mine"));
        assert!(!result.contains("editor::MoveUp"));
        assert!(result.contains("\"ctrl-2\": \"editor::MoveDown\""));
        KeymapFile::parse(&result).expect("still a keymap");
    }

    #[test]
    fn an_abbreviation_is_a_command_alias() {
        let mut content = settings::SettingsContent::default();
        set_abbreviation(&mut content, "editor::Format", "fmt", true);
        assert_eq!(
            content.workspace.command_aliases.get("fmt"),
            Some(&settings::CommandAliasTarget::new("editor::Format"))
        );
        set_abbreviation(&mut content, "editor::Format", "fmt", false);
        assert!(content.workspace.command_aliases.is_empty());
    }

    #[test]
    fn a_broken_keymap_is_not_written_over() {
        assert!(without_action("[{".into(), "editor::MoveUp", &HashMap::default()).is_err());
    }

    #[test]
    fn the_list_of_keymaps_keeps_names_apart() {
        let mut index = Index::parse(None, BaseKeymap::JetBrains).expect("a new list");
        assert_eq!(index.refusal("", None), Some("A keymap needs a name."));
        assert!(index.refusal("JetBrains", None).is_some());
        index.keymaps.push(SavedKeymap {
            name: "Mine".into(),
            base: BaseKeymap::JetBrains,
            file: index.free_file("Mine"),
        });
        index.active = Some("Mine".into());

        assert!(index.refusal("Mine", None).is_some());
        assert_eq!(index.refusal("Mine", Some("Mine")), None);
        assert_eq!(index.free_file("mine"), "mine-2.json");
        assert_eq!(index.free_file("own"), "own-2.json");

        let text = index.to_text().expect("written");
        assert_eq!(
            Index::parse(Some(&text), BaseKeymap::Zed).expect("read"),
            index
        );
    }

    #[test]
    fn a_list_cannot_name_a_file_elsewhere() {
        let text = r#"{"keymaps": [{"name": "x", "base": "JetBrains", "file": "../x.json"}]}"#;
        assert!(
            Index::parse(Some(text), BaseKeymap::Zed)
                .expect("read")
                .keymaps
                .is_empty()
        );
    }

    #[test]
    fn action_names_read_as_category_and_name() {
        assert_eq!(
            names_of("feather_database::CloneRow").0.as_ref(),
            "Database"
        );
        let (category, title) = names_of("editor::MoveUp");
        assert_eq!(category.as_ref(), "Editor");
        assert_eq!(title.as_ref(), "Move up");
    }
}
