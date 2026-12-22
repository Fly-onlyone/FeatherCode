//! Compares a JetBrains keymap with what Feather's bundled keymaps already do, and says which
//! bindings and unbinds the user's keymap needs.

use std::collections::{HashMap, HashSet};

use anyhow::{Context as _, Result};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::{
    counterparts::{COUNTERPARTS, Counterpart, Target},
    keymap::{Shortcut, SourceKeymap, canonical, keystroke, shortcut_keys},
};

/// The keymaps in force on Windows with the JetBrains base keymap, in the order they are loaded.
const BUNDLED: &[&str] = &[
    include_str!("../../../assets/keymaps/default-windows.json"),
    include_str!("../../../assets/keymaps/linux/jetbrains.json"),
    include_str!("../../../assets/keymaps/feather/jetbrains.json"),
];

#[derive(Deserialize)]
pub(crate) struct Section {
    #[serde(default)]
    pub context: String,
    #[serde(default)]
    pub use_key_equivalents: bool,
    #[serde(default)]
    pub bindings: Map<String, Value>,
    #[serde(default)]
    unbind: Map<String, Value>,
}

struct Bundled {
    context: String,
    keys: String,
    written_keys: String,
    /// `None` for a `null` binding, which silences the keys.
    action: Option<Value>,
    use_key_equivalents: bool,
}

struct BundledKeymaps(Vec<Bundled>);

impl BundledKeymaps {
    fn load() -> Result<Self> {
        let mut bindings: Vec<Bundled> = Vec::new();
        for text in BUNDLED {
            let sections = settings::parse_json_with_comments::<Vec<Section>>(text)
                .context("a bundled keymap cannot be read")?;
            for section in sections {
                let context = normalized_context(&section.context);
                for (written_keys, action) in &section.unbind {
                    let (Some(keys), Some(name)) = (canonical(written_keys), action_name(action))
                    else {
                        continue;
                    };
                    bindings.retain(|binding| {
                        !(binding.keys == keys
                            && binding.action.as_ref().and_then(action_name) == Some(name)
                            && (context.is_empty() || binding.context == context))
                    });
                }
                for (written_keys, action) in section.bindings {
                    let Some(keys) = canonical(&written_keys) else {
                        continue;
                    };
                    bindings.push(Bundled {
                        context: context.clone(),
                        keys,
                        written_keys,
                        action: (!action.is_null()).then_some(action),
                        use_key_equivalents: section.use_key_equivalents,
                    });
                }
            }
        }
        Ok(Self(bindings))
    }

    /// What the keys do in exactly this context.
    fn effective(&self, context: &str, keys: &str) -> Option<&Value> {
        let context = normalized_context(context);
        self.0
            .iter()
            .rev()
            .find(|binding| binding.context == context && binding.keys == keys)
            .and_then(|binding| binding.action.as_ref())
    }

    /// Every binding of these keys to the action of this name.
    fn bindings_of<'a>(
        &'a self,
        keys: &'a str,
        name: &'a str,
    ) -> impl Iterator<Item = &'a Bundled> {
        self.0.iter().filter(move |binding| {
            binding.keys == keys && binding.action.as_ref().and_then(action_name) == Some(name)
        })
    }

    /// The action as the keymaps first write it, with its arguments.
    fn value_of(&self, name: &str) -> Option<&Value> {
        self.0
            .iter()
            .filter_map(|binding| binding.action.as_ref())
            .find(|action| action_name(action) == Some(name))
    }
}

fn normalized_context(context: &str) -> String {
    context.split_whitespace().collect()
}

fn action_name(action: &Value) -> Option<&str> {
    match action {
        Value::String(name) => Some(name),
        Value::Array(items) => items.first()?.as_str(),
        _ => None,
    }
}

/// The name in a counterpart's action, which may be written with arguments.
fn target_name(action: &str) -> Result<String> {
    if !action.starts_with('[') {
        return Ok(action.to_string());
    }
    let value: Value = serde_json::from_str(action)?;
    action_name(&value)
        .map(str::to_string)
        .with_context(|| format!("no action name in {action}"))
}

fn target_value(action: &str, bundled: &BundledKeymaps) -> Result<Value> {
    if action.starts_with('[') {
        return Ok(serde_json::from_str(action)?);
    }
    Ok(bundled
        .value_of(action)
        .cloned()
        .unwrap_or_else(|| Value::String(action.to_string())))
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PlannedBinding {
    pub context: &'static str,
    pub keys: String,
    pub action: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PlannedUnbinding {
    pub keys: String,
    pub action: Value,
    pub use_key_equivalents: bool,
}

#[derive(Debug, Default)]
pub(crate) struct KeymapPlan {
    pub keymap_name: String,
    pub bindings: Vec<PlannedBinding>,
    pub unbindings: Vec<PlannedUnbinding>,
    pub taken_over: usize,
    pub removed: usize,
    /// Actions of the keymap that Feather has no action for, with their shortcuts.
    pub without_counterpart: Vec<String>,
    /// Shortcuts of known actions that cannot be taken over, with the reason.
    pub left_out: Vec<String>,
    /// A parent keymap built into the IDE, whose changes are not part of this plan.
    pub missing_parent: Option<String>,
}

fn action_for(entry: &Counterpart, target: &Target, keys: &str) -> &'static str {
    match entry.shifted {
        Some(shifted) if keys.contains("shift-") => shifted,
        _ => target.action,
    }
}

fn default_keys(entry: &Counterpart) -> Vec<String> {
    entry
        .defaults
        .iter()
        .filter_map(|java| canonical(&keystroke(java)?))
        .collect()
}

/// The shortcuts of an action as keys to write and their canonical form.
fn written_and_canonical(shortcuts: &[Shortcut]) -> Vec<(String, String)> {
    let mut result: Vec<(String, String)> = Vec::new();
    for keys in shortcuts.iter().filter_map(shortcut_keys) {
        let Some(canonical) = canonical(&keys) else {
            continue;
        };
        if !result.iter().any(|(_, existing)| *existing == canonical) {
            result.push((keys, canonical));
        }
    }
    result
}

fn describe(shortcut: &Shortcut) -> String {
    match shortcut {
        Shortcut::Keys { first, second } => {
            shortcut_keys(shortcut).unwrap_or_else(|| match second {
                Some(second) => format!("{first}, {second}"),
                None => first.clone(),
            })
        }
        Shortcut::Mouse(stroke) => format!("mouse {stroke}"),
        Shortcut::Gesture(stroke) => format!("gesture {stroke}"),
    }
}

pub(crate) fn plan(source: &SourceKeymap) -> Result<KeymapPlan> {
    let bundled = BundledKeymaps::load()?;
    let mut plan = KeymapPlan {
        keymap_name: source.name.clone(),
        missing_parent: source.missing_parent.clone(),
        ..Default::default()
    };

    // What some action still does after the import must not be unbound.
    let mut kept: HashSet<(String, String)> = HashSet::new();
    for entry in COUNTERPARTS {
        let keys = match source.overrides.get(entry.id) {
            Some(shortcuts) => written_and_canonical(shortcuts)
                .into_iter()
                .map(|(_, canonical)| canonical)
                .collect(),
            None => default_keys(entry),
        };
        for keys in keys {
            for target in entry.targets {
                let name = target_name(action_for(entry, target, &keys))?;
                kept.insert((keys.clone(), name));
            }
        }
    }

    // Which action has been given the keys in a context.
    let mut claimed: HashMap<(&'static str, String), (&'static str, Value)> = HashMap::new();
    for entry in COUNTERPARTS {
        let Some(shortcuts) = source.overrides.get(entry.id) else {
            continue;
        };
        for shortcut in shortcuts {
            if shortcut_keys(shortcut).is_none() {
                plan.left_out.push(format!(
                    "{}: Feather cannot use {}",
                    entry.id,
                    describe(shortcut)
                ));
            }
        }
        let defaults = default_keys(entry);
        let new = written_and_canonical(shortcuts);

        let mut names = Vec::new();
        for target in entry.targets {
            names.push(target_name(target.action)?);
        }
        if let Some(shifted) = entry.shifted {
            names.push(target_name(shifted)?);
        }
        names.extend(entry.also.iter().map(|name| name.to_string()));

        for keys in defaults
            .iter()
            .filter(|keys| !new.iter().any(|(_, new_keys)| new_keys == *keys))
        {
            let mut unbound = false;
            for name in &names {
                if kept.contains(&(keys.clone(), name.clone())) {
                    continue;
                }
                for binding in bundled.bindings_of(keys, name) {
                    let Some(action) = binding.action.clone() else {
                        continue;
                    };
                    let unbinding = PlannedUnbinding {
                        keys: binding.written_keys.clone(),
                        action,
                        use_key_equivalents: binding.use_key_equivalents,
                    };
                    unbound = true;
                    if !plan.unbindings.contains(&unbinding) {
                        plan.unbindings.push(unbinding);
                    }
                }
            }
            if unbound {
                plan.removed += 1;
            }
        }

        // Feather's keymaps already stand for IntelliJ's own shortcuts.
        for (keys, chord) in new.iter().filter(|(_, chord)| !defaults.contains(chord)) {
            let mut given = false;
            for target in entry.targets {
                let value = target_value(action_for(entry, target, chord), &bundled)?;
                for &context in target.contexts {
                    match claimed.get(&(context, chord.clone())) {
                        Some((_, existing)) if *existing == value => given = true,
                        Some((winner, _)) => {
                            let message = format!(
                                "{keys}: {winner} and {} both use it, so only {winner} gets it",
                                entry.id
                            );
                            if !plan.left_out.contains(&message) {
                                plan.left_out.push(message);
                            }
                        }
                        None => {
                            claimed.insert((context, chord.clone()), (entry.id, value.clone()));
                            given = true;
                            if bundled.effective(context, chord) != Some(&value) {
                                plan.bindings.push(PlannedBinding {
                                    context,
                                    keys: keys.clone(),
                                    action: value.clone(),
                                });
                            }
                        }
                    }
                }
            }
            if given {
                plan.taken_over += 1;
            }
        }
    }

    for (id, shortcuts) in &source.overrides {
        if COUNTERPARTS.iter().any(|entry| entry.id == id) {
            continue;
        }
        plan.without_counterpart.push(if shortcuts.is_empty() {
            format!("{id} (shortcut removed)")
        } else {
            let shortcuts = shortcuts.iter().map(describe).collect::<Vec<_>>();
            format!("{id}: {}", shortcuts.join(", "))
        });
    }

    Ok(plan)
}
