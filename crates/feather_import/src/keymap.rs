//! Reads a JetBrains keymap, which holds only what differs from its parent, and turns its
//! keystrokes into the ones Feather's keymap writes.

use std::{collections::BTreeMap, path::Path};

use anyhow::{Context as _, Result, bail};
use feather_idea::{IdeaDocument, document::element_children};
use fs::Fs;
use futures::StreamExt as _;
use gpui::{Keystroke, OperatingSystem};

/// The keymap every other one descends from. It is built into the IDE.
pub(crate) const DEFAULT_KEYMAP: &str = "$default";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Shortcut {
    Keys {
        first: String,
        second: Option<String>,
    },
    Mouse(String),
    Gesture(String),
}

#[derive(Debug)]
pub(crate) struct KeymapXml {
    pub name: String,
    pub parent: Option<String>,
    /// An action without shortcuts takes away those it would inherit.
    pub actions: Vec<(String, Vec<Shortcut>)>,
}

/// A keymap with its user-made parents folded into it: what differs from `$default`.
#[derive(Debug, Default)]
pub(crate) struct SourceKeymap {
    pub name: String,
    pub overrides: BTreeMap<String, Vec<Shortcut>>,
    /// A parent that is built into the IDE, so that its changes cannot be read.
    pub missing_parent: Option<String>,
}

pub(crate) fn parse_keymap(text: String) -> Result<KeymapXml> {
    let document = IdeaDocument::parse(text)?;
    let tree = document.tree()?;
    let root = tree.root_element();
    if !root.has_tag_name("keymap") {
        bail!("this is not a keymap file");
    }
    let name = root
        .attribute("name")
        .context("the keymap has no name")?
        .to_string();

    let mut actions = Vec::new();
    for action in element_children(root).filter(|child| child.has_tag_name("action")) {
        let id = action
            .attribute("id")
            .context("an action of the keymap has no id")?;
        let mut shortcuts = Vec::new();
        for shortcut in element_children(action) {
            let required = |attribute: &str| {
                shortcut
                    .attribute(attribute)
                    .map(str::to_string)
                    .with_context(|| format!("a shortcut of `{id}` has no `{attribute}`"))
            };
            match shortcut.tag_name().name() {
                "keyboard-shortcut" => shortcuts.push(Shortcut::Keys {
                    first: required("first-keystroke")?,
                    second: shortcut.attribute("second-keystroke").map(str::to_string),
                }),
                "mouse-shortcut" => shortcuts.push(Shortcut::Mouse(required("keystroke")?)),
                "keyboard-gesture-shortcut" => {
                    shortcuts.push(Shortcut::Gesture(required("keystroke")?))
                }
                _ => {}
            }
        }
        actions.push((id.to_string(), shortcuts));
    }

    Ok(KeymapXml {
        name,
        parent: root.attribute("parent").map(str::to_string),
        actions,
    })
}

/// The keymap called `active` in `ide_directory`. `None` stands for the default.
pub(crate) async fn load_keymap(
    fs: &dyn Fs,
    ide_directory: &Path,
    active: Option<&str>,
) -> Result<SourceKeymap> {
    let name = active.unwrap_or(DEFAULT_KEYMAP);
    if name == DEFAULT_KEYMAP {
        return Ok(SourceKeymap {
            name: name.to_string(),
            ..Default::default()
        });
    }

    let (mut files, mut broken) = (Vec::new(), None);
    let directory = ide_directory.join("keymaps");
    if fs.is_dir(&directory).await {
        let mut entries = fs.read_dir(&directory).await?;
        while let Some(entry) = entries.next().await {
            let path = entry?;
            if path.extension().is_none_or(|extension| extension != "xml") {
                continue;
            }
            match fs.load(&path).await.and_then(parse_keymap) {
                Ok(keymap) => files.push(keymap),
                Err(error) => {
                    broken = Some(format!("Cannot read {}: {error:#}", path.display()));
                }
            }
        }
    }

    let mut chain = Vec::new();
    let mut next = name.to_string();
    // Taking each file out of the list ends a chain that leads back into itself.
    while let Some(index) = files.iter().position(|keymap| keymap.name == next) {
        let keymap = files.swap_remove(index);
        next = keymap
            .parent
            .clone()
            .unwrap_or_else(|| DEFAULT_KEYMAP.to_string());
        chain.push(keymap);
    }

    if next != DEFAULT_KEYMAP
        && let Some(broken) = broken
    {
        bail!(broken);
    }
    if chain.is_empty() {
        bail!("The keymap “{name}” is built into the IDE, so there is no file to read.");
    }

    let mut overrides = BTreeMap::new();
    for keymap in chain.into_iter().rev() {
        overrides.extend(keymap.actions);
    }
    Ok(SourceKeymap {
        name: name.to_string(),
        overrides,
        missing_parent: (next != DEFAULT_KEYMAP).then_some(next),
    })
}

/// Turns a Java keystroke such as `control alt BACK_SPACE` into `ctrl-alt-backspace`. `None` for
/// keys that Feather's keymap cannot name.
pub(crate) fn keystroke(java: &str) -> Option<String> {
    let (mut control, mut alt, mut meta, mut shift) = (false, false, false, false);
    let mut key = None;
    for word in java.split_whitespace() {
        match word.to_ascii_lowercase().as_str() {
            "control" | "ctrl" => control = true,
            "alt" => alt = true,
            "meta" => meta = true,
            "shift" => shift = true,
            "pressed" => {}
            "released" | "typed" | "altgraph" => return None,
            _ if key.is_none() => key = Some(key_name(&word.to_ascii_uppercase())?),
            _ => return None,
        }
    }

    let mut result = String::new();
    for (held, prefix) in [
        (control, "ctrl-"),
        (alt, "alt-"),
        (meta, "win-"),
        (shift, "shift-"),
    ] {
        if held {
            result.push_str(prefix);
        }
    }
    result.push_str(&key?);
    Some(result)
}

/// The name Feather gives the key that Java calls `VK_<java>`. Keys of the number pad are those
/// of the main block, as Windows reports them to Feather.
fn key_name(java: &str) -> Option<String> {
    let mut characters = java.chars();
    if let (Some(character), None) = (characters.next(), characters.next()) {
        return character
            .is_ascii_alphanumeric()
            .then(|| character.to_ascii_lowercase().to_string());
    }
    if let Some(number) = java
        .strip_prefix('F')
        .and_then(|number| number.parse::<u8>().ok())
    {
        return (1..=24).contains(&number).then(|| format!("f{number}"));
    }
    if let Some(digit) = java
        .strip_prefix("NUMPAD")
        .and_then(|number| number.parse::<u8>().ok())
    {
        return (digit <= 9).then(|| digit.to_string());
    }
    let name = match java {
        "ENTER" => "enter",
        "ESCAPE" => "escape",
        "TAB" => "tab",
        "SPACE" => "space",
        "BACK_SPACE" => "backspace",
        "DELETE" => "delete",
        "INSERT" => "insert",
        "HOME" => "home",
        "END" => "end",
        "PAGE_UP" => "pageup",
        "PAGE_DOWN" => "pagedown",
        "UP" | "KP_UP" => "up",
        "DOWN" | "KP_DOWN" => "down",
        "LEFT" | "KP_LEFT" => "left",
        "RIGHT" | "KP_RIGHT" => "right",
        "CONTEXT_MENU" => "menu",
        "PERIOD" | "DECIMAL" => ".",
        "COMMA" => ",",
        "SLASH" | "DIVIDE" => "/",
        "BACK_SLASH" => "\\",
        "SEMICOLON" => ";",
        "QUOTE" => "'",
        "BACK_QUOTE" => "`",
        "OPEN_BRACKET" => "[",
        "CLOSE_BRACKET" => "]",
        "MINUS" | "SUBTRACT" => "-",
        "EQUALS" => "=",
        "PLUS" | "ADD" => "+",
        "MULTIPLY" | "ASTERISK" => "*",
        "EXCLAMATION_MARK" => "!",
        "AT" => "@",
        "NUMBER_SIGN" => "#",
        "DOLLAR" => "$",
        "CIRCUMFLEX" => "^",
        "AMPERSAND" => "&",
        "LEFT_PARENTHESIS" => "(",
        "RIGHT_PARENTHESIS" => ")",
        "UNDERSCORE" => "_",
        "COLON" => ":",
        "QUOTEDBL" => "\"",
        "LESS" => "<",
        "GREATER" => ">",
        "BRACELEFT" => "{",
        "BRACERIGHT" => "}",
        _ => return None,
    };
    Some(name.to_string())
}

/// The keys of a shortcut as a keymap file writes them, or `None` when Feather has no way to
/// write them.
pub(crate) fn shortcut_keys(shortcut: &Shortcut) -> Option<String> {
    match shortcut {
        Shortcut::Keys { first, second } => {
            let first = keystroke(first)?;
            match second {
                Some(second) => Some(format!("{first} {}", keystroke(second)?)),
                None => Some(first),
            }
        }
        Shortcut::Mouse(_) | Shortcut::Gesture(_) => None,
    }
}

/// A form in which two ways to write the same keys are equal: `ctrl-{` and `ctrl-shift-[` are one
/// chord to Windows, which reports the character that Shift makes.
pub(crate) fn canonical(keys: &str) -> Option<String> {
    let strokes = keys
        .split_whitespace()
        .map(|source| {
            let mut stroke = Keystroke::parse_with_os(source, OperatingSystem::Windows).ok()?;
            let base = match stroke.key.as_str() {
                "!" => Some("1"),
                "@" => Some("2"),
                "#" => Some("3"),
                "$" => Some("4"),
                "%" => Some("5"),
                "^" => Some("6"),
                "&" => Some("7"),
                "*" => Some("8"),
                "(" => Some("9"),
                ")" => Some("0"),
                "_" => Some("-"),
                "+" => Some("="),
                "{" => Some("["),
                "}" => Some("]"),
                "|" => Some("\\"),
                ":" => Some(";"),
                "\"" => Some("'"),
                "<" => Some(","),
                ">" => Some("."),
                "?" => Some("/"),
                "~" => Some("`"),
                _ => None,
            };
            if let Some(base) = base {
                stroke.key = base.to_string();
                stroke.modifiers.shift = true;
            }
            Some(stroke.unparse(OperatingSystem::Windows))
        })
        .collect::<Option<Vec<_>>>()?;
    (!strokes.is_empty()).then(|| strokes.join(" "))
}
