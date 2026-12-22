//! Turns a JetBrains editor colour scheme (`.icls`) into a Feather theme: the bundled Material
//! theme of the same appearance, with every colour that the scheme holds itself laid over it.
//! What a scheme does not store, because its parent or a plugin provides it, stays as Material
//! has it.

use std::{collections::HashMap, path::Path};

use anyhow::{Context as _, Result, bail};
use feather_idea::{IdeaDocument, document::element_children, roxmltree::Node};
use fs::Fs;
use futures::StreamExt as _;
use serde_json::{Map, Value, json};
use theme::Appearance;

const MATERIAL: &str = include_str!("../../../assets/themes/material/material.json");

/// The IDE marks its editable copy of a bundled scheme with this.
const EDITABLE_COPY_PREFIX: &str = "_@user_";

#[derive(Clone, Copy, Debug, PartialEq)]
struct Color {
    red: u8,
    green: u8,
    blue: u8,
    alpha: u8,
}

impl Color {
    /// The IDE drops leading zeros, so that `ff` is blue. Eight digits end in the alpha.
    fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        let digits = value
            .strip_prefix('#')
            .or_else(|| value.strip_prefix("0x"))
            .unwrap_or(value);
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let number = u32::from_str_radix(digits, 16).ok()?;
        let [first, second, third, fourth] = number.to_be_bytes();
        match digits.len() {
            ..=6 => Some(Self {
                red: second,
                green: third,
                blue: fourth,
                alpha: 0xff,
            }),
            8 => Some(Self {
                red: first,
                green: second,
                blue: third,
                alpha: fourth,
            }),
            _ => None,
        }
    }

    fn with_alpha(self, alpha: u8) -> Self {
        Self { alpha, ..self }
    }

    fn is_dark(self) -> bool {
        let luminance =
            299 * u32::from(self.red) + 587 * u32::from(self.green) + 114 * u32::from(self.blue);
        luminance < 128_000
    }

    fn hex(self) -> String {
        format!(
            "#{:02x}{:02x}{:02x}{:02x}",
            self.red, self.green, self.blue, self.alpha
        )
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Attribute {
    foreground: Option<Color>,
    background: Option<Color>,
    effect: Option<Color>,
    error_stripe: Option<Color>,
    /// Bit 0 is bold, bit 1 italic.
    font_type: u8,
}

impl Attribute {
    /// An entry without anything in it shows its text like any other.
    fn is_plain(&self) -> bool {
        self.foreground.is_none() && self.background.is_none() && self.font_type == 0
    }
}

#[derive(Clone, Debug)]
enum Entry {
    Value(Attribute),
    Inherit(String),
}

#[derive(Debug)]
pub(crate) struct Scheme {
    name: String,
    parent: Option<String>,
    colors: HashMap<String, Color>,
    attributes: HashMap<String, Entry>,
}

impl Scheme {
    fn color(&self, key: &str) -> Option<Color> {
        self.colors.get(key).copied()
    }

    fn attribute(&self, key: &str) -> Option<Attribute> {
        let mut key = key;
        // Bounded, because a file can make two keys inherit from each other.
        for _ in 0..16 {
            match self.attributes.get(key)? {
                Entry::Value(attribute) => return Some(*attribute),
                Entry::Inherit(base) => key = base,
            }
        }
        None
    }

    fn foreground(&self, key: &str) -> Option<Color> {
        self.attribute(key)?.foreground
    }

    fn background(&self, key: &str) -> Option<Color> {
        self.attribute(key)?.background
    }

    fn display_name(&self) -> &str {
        self.name
            .strip_prefix(EDITABLE_COPY_PREFIX)
            .unwrap_or(&self.name)
    }

    fn appearance(&self) -> Appearance {
        let background = self
            .background("TEXT")
            .or_else(|| self.color("CONSOLE_BACKGROUND_KEY"))
            .or_else(|| self.color("GUTTER_BACKGROUND"));
        if let Some(background) = background {
            return if background.is_dark() {
                Appearance::Dark
            } else {
                Appearance::Light
            };
        }
        match self.parent.as_deref() {
            Some("Default" | "Light" | "IntelliJ Light" | "Classic Light") => Appearance::Light,
            Some("Darcula" | "Dark" | "Islands Dark") => Appearance::Dark,
            _ if self.name.to_ascii_lowercase().contains("light") => Appearance::Light,
            _ => Appearance::Dark,
        }
    }
}

fn option_value<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    node.attribute("windows")
        .or_else(|| node.attribute("value"))
        .filter(|value| !value.trim().is_empty())
}

fn options<'a, 'input>(
    node: Node<'a, 'input>,
    group: &'static str,
) -> impl Iterator<Item = (&'a str, Node<'a, 'input>)> {
    element_children(node)
        .filter(move |child| child.has_tag_name(group))
        .flat_map(element_children)
        .filter_map(|option| Some((option.attribute("name")?, option)))
}

fn parse_scheme(text: String) -> Result<Scheme> {
    let document = IdeaDocument::parse(text)?;
    let tree = document.tree()?;
    let root = tree.root_element();
    let scheme = if root.has_tag_name("scheme") {
        root
    } else {
        element_children(root)
            .find(|child| child.has_tag_name("scheme"))
            .context("this is not a colour scheme file")?
    };

    let colors = options(scheme, "colors")
        .filter_map(|(name, option)| Some((name.to_string(), Color::parse(option_value(option)?)?)))
        .collect();

    let attributes = options(scheme, "attributes")
        .filter_map(|(name, option)| {
            let value = element_children(option).find(|child| child.has_tag_name("value"));
            let entry = match value {
                Some(value) => {
                    let mut attribute = Attribute::default();
                    for field in element_children(value) {
                        let text = option_value(field);
                        let color = text.and_then(Color::parse);
                        match field.attribute("name") {
                            Some("FOREGROUND") => attribute.foreground = color,
                            Some("BACKGROUND") => attribute.background = color,
                            Some("EFFECT_COLOR") => attribute.effect = color,
                            Some("ERROR_STRIPE_COLOR") => attribute.error_stripe = color,
                            Some("FONT_TYPE") => {
                                attribute.font_type =
                                    text.and_then(|text| text.parse().ok()).unwrap_or(0)
                            }
                            _ => {}
                        }
                    }
                    Entry::Value(attribute)
                }
                None => Entry::Inherit(option.attribute("baseAttributes")?.to_string()),
            };
            Some((name.to_string(), entry))
        })
        .collect();

    Ok(Scheme {
        name: scheme
            .attribute("name")
            .context("the colour scheme has no name")?
            .to_string(),
        parent: scheme.attribute("parent_scheme").map(str::to_string),
        colors,
        attributes,
    })
}

/// The scheme called `active` with what its user-made parents hold. `None` when no file holds it,
/// which means it is built into the IDE or a plugin.
pub(crate) async fn load_scheme(
    fs: &dyn Fs,
    ide_directory: &Path,
    active: &str,
) -> Result<Option<Scheme>> {
    let (mut schemes, mut broken) = (Vec::new(), None);
    let directory = ide_directory.join("colors");
    if fs.is_dir(&directory).await {
        let mut entries = fs.read_dir(&directory).await?;
        while let Some(entry) = entries.next().await {
            let path = entry?;
            if path.extension().is_none_or(|extension| extension != "icls") {
                continue;
            }
            match fs.load(&path).await.and_then(parse_scheme) {
                Ok(scheme) => schemes.push(scheme),
                Err(error) => {
                    broken = Some(format!("Cannot read {}: {error:#}", path.display()));
                }
            }
        }
    }

    let name = active.strip_prefix(EDITABLE_COPY_PREFIX).unwrap_or(active);
    let edited = format!("{EDITABLE_COPY_PREFIX}{name}");
    let Some(index) = schemes
        .iter()
        .position(|scheme| scheme.name == edited)
        .or_else(|| schemes.iter().position(|scheme| scheme.name == name))
    else {
        return match broken {
            Some(broken) => bail!(broken),
            None => Ok(None),
        };
    };
    let mut scheme = schemes.swap_remove(index);

    let mut parent = scheme.parent.clone();
    while let Some(index) = parent
        .as_ref()
        .and_then(|parent| schemes.iter().position(|scheme| scheme.name == *parent))
    {
        let inherited = schemes.swap_remove(index);
        for (key, color) in inherited.colors {
            scheme.colors.entry(key).or_insert(color);
        }
        for (key, entry) in inherited.attributes {
            scheme.attributes.entry(key).or_insert(entry);
        }
        parent = inherited.parent;
    }
    Ok(Some(scheme))
}

#[derive(Clone, Debug)]
pub(crate) struct ThemeImport {
    pub name: String,
    pub appearance: Appearance,
    pub file_name: String,
    pub json: String,
    /// How many colours and text styles the scheme's files hold.
    pub own_entries: usize,
    /// The bundled theme that provides everything else.
    pub base_name: String,
}

/// Style keys of the theme and the editor colour that fills each.
const FROM_COLORS: &[(&str, &str)] = &[
    ("editor.gutter.background", "GUTTER_BACKGROUND"),
    ("editor.gutter.background", "EDITOR_GUTTER_BACKGROUND"),
    ("editor.active_line.background", "CARET_ROW_COLOR"),
    ("editor.line_number", "LINE_NUMBERS_COLOR"),
    (
        "editor.active_line_number",
        "LINE_NUMBER_ON_CARET_ROW_COLOR",
    ),
    ("editor.hover_line_number", "LINE_NUMBER_ON_CARET_ROW_COLOR"),
    ("editor.invisible", "WHITESPACES"),
    ("editor.indent_guide", "INDENT_GUIDE"),
    ("editor.indent_guide_active", "SELECTED_INDENT_GUIDE"),
    ("editor.wrap_guide", "RIGHT_MARGIN_COLOR"),
    ("editor.active_wrap_guide", "RIGHT_MARGIN_COLOR"),
    ("version_control.added", "ADDED_LINES_COLOR"),
    ("version_control.modified", "MODIFIED_LINES_COLOR"),
    ("version_control.deleted", "DELETED_LINES_COLOR"),
    ("created", "FILESTATUS_ADDED"),
    ("modified", "FILESTATUS_MODIFIED"),
    ("deleted", "FILESTATUS_DELETED"),
    ("renamed", "FILESTATUS_RENAMED"),
    (
        "conflict",
        "FILESTATUS_IDEA_FILESTATUS_MERGED_WITH_CONFLICTS",
    ),
    ("ignored", "FILESTATUS_IDEA_FILESTATUS_IGNORED"),
    ("terminal.background", "CONSOLE_BACKGROUND_KEY"),
];

/// Style keys of the theme and the text style whose background fills each.
const FROM_BACKGROUNDS: &[(&str, &str)] = &[
    (
        "editor.document_highlight.read_background",
        "IDENTIFIER_UNDER_CARET_ATTRIBUTES",
    ),
    (
        "editor.document_highlight.write_background",
        "WRITE_IDENTIFIER_UNDER_CARET_ATTRIBUTES",
    ),
    (
        "editor.document_highlight.bracket_background",
        "MATCHED_BRACE_ATTRIBUTES",
    ),
    ("search.match_background", "SEARCH_RESULT_ATTRIBUTES"),
    (
        "search.active_match_background",
        "TEXT_SEARCH_RESULT_ATTRIBUTES",
    ),
    ("created.background", "DIFF_INSERTED"),
    ("deleted.background", "DIFF_DELETED"),
    ("modified.background", "DIFF_MODIFIED"),
    ("conflict.background", "DIFF_CONFLICT"),
    ("version_control.word_added", "DIFF_INSERTED"),
    ("version_control.word_deleted", "DIFF_DELETED"),
    ("version_control.conflict_marker.ours", "DIFF_INSERTED"),
    ("version_control.conflict_marker.theirs", "DIFF_MODIFIED"),
];

/// Terminal colours of the theme and the console style whose text colour fills each.
const FROM_CONSOLE: &[(&str, &str)] = &[
    ("black", "CONSOLE_BLACK_OUTPUT"),
    ("red", "CONSOLE_RED_OUTPUT"),
    ("green", "CONSOLE_GREEN_OUTPUT"),
    ("yellow", "CONSOLE_YELLOW_OUTPUT"),
    ("blue", "CONSOLE_BLUE_OUTPUT"),
    ("magenta", "CONSOLE_MAGENTA_OUTPUT"),
    ("cyan", "CONSOLE_CYAN_OUTPUT"),
    ("white", "CONSOLE_GRAY_OUTPUT"),
    ("bright_black", "CONSOLE_DARKGRAY_OUTPUT"),
    ("bright_red", "CONSOLE_RED_BRIGHT_OUTPUT"),
    ("bright_green", "CONSOLE_GREEN_BRIGHT_OUTPUT"),
    ("bright_yellow", "CONSOLE_YELLOW_BRIGHT_OUTPUT"),
    ("bright_blue", "CONSOLE_BLUE_BRIGHT_OUTPUT"),
    ("bright_magenta", "CONSOLE_MAGENTA_BRIGHT_OUTPUT"),
    ("bright_cyan", "CONSOLE_CYAN_BRIGHT_OUTPUT"),
    ("bright_white", "CONSOLE_WHITE_OUTPUT"),
];

/// Syntax styles of the theme and the keys that fill each, the first present one winning. The
/// language-independent keys come first, then those of Java and Python.
const SYNTAX: &[(&str, &[&str])] = &[
    (
        "comment",
        &[
            "DEFAULT_LINE_COMMENT",
            "DEFAULT_BLOCK_COMMENT",
            "JAVA_LINE_COMMENT",
            "PY.LINE_COMMENT",
        ],
    ),
    (
        "comment.doc",
        &["DEFAULT_DOC_COMMENT", "JAVA_DOC_COMMENT", "PY.DOC_COMMENT"],
    ),
    (
        "keyword",
        &["DEFAULT_KEYWORD", "JAVA_KEYWORD", "PY.KEYWORD"],
    ),
    (
        "boolean",
        &["DEFAULT_KEYWORD", "JAVA_KEYWORD", "PY.KEYWORD"],
    ),
    ("string", &["DEFAULT_STRING", "JAVA_STRING"]),
    (
        "string.escape",
        &[
            "DEFAULT_VALID_STRING_ESCAPE",
            "JAVA_VALID_STRING_ESCAPE",
            "PY.VALID_STRING_ESCAPE",
        ],
    ),
    ("number", &["DEFAULT_NUMBER", "JAVA_NUMBER", "PY.NUMBER"]),
    (
        "constant",
        &["DEFAULT_CONSTANT", "STATIC_FINAL_FIELD_ATTRIBUTES"],
    ),
    (
        "function",
        &[
            "DEFAULT_FUNCTION_DECLARATION",
            "DEFAULT_FUNCTION_CALL",
            "METHOD_DECLARATION_ATTRIBUTES",
            "PY.FUNC_DEFINITION",
        ],
    ),
    (
        "variable",
        &["DEFAULT_LOCAL_VARIABLE", "DEFAULT_IDENTIFIER"],
    ),
    (
        "variable.parameter",
        &["DEFAULT_PARAMETER", "PARAMETER_ATTRIBUTES", "PY.PARAMETER"],
    ),
    (
        "variable.special",
        &["DEFAULT_PREDEFINED_SYMBOL", "PY.SELF_PARAMETER"],
    ),
    (
        "property",
        &["DEFAULT_INSTANCE_FIELD", "INSTANCE_FIELD_ATTRIBUTES"],
    ),
    (
        "type",
        &[
            "DEFAULT_CLASS_NAME",
            "DEFAULT_CLASS_REFERENCE",
            "CLASS_NAME_ATTRIBUTES",
            "PY.CLASS_DEFINITION",
        ],
    ),
    ("enum", &["ENUM_NAME_ATTRIBUTES", "DEFAULT_CLASS_NAME"]),
    (
        "constructor",
        &["CONSTRUCTOR_CALL_ATTRIBUTES", "DEFAULT_CLASS_NAME"],
    ),
    (
        "operator",
        &[
            "DEFAULT_OPERATION_SIGN",
            "JAVA_OPERATION_SIGN",
            "PY.OPERATION_SIGN",
        ],
    ),
    ("punctuation", &["DEFAULT_DOT", "DEFAULT_COMMA"]),
    (
        "punctuation.bracket",
        &["DEFAULT_BRACKETS", "DEFAULT_BRACES", "DEFAULT_PARENTHS"],
    ),
    (
        "punctuation.delimiter",
        &["DEFAULT_COMMA", "DEFAULT_SEMICOLON", "DEFAULT_DOT"],
    ),
    ("label", &["DEFAULT_LABEL"]),
    (
        "attribute",
        &[
            "DEFAULT_ATTRIBUTE",
            "HTML_ATTRIBUTE_NAME",
            "XML_ATTRIBUTE_NAME",
            "DEFAULT_METADATA",
        ],
    ),
    ("tag", &["DEFAULT_TAG", "HTML_TAG_NAME", "XML_TAG_NAME"]),
];

fn base_theme(appearance: Appearance, name: &str) -> Result<Value> {
    let appearance_name = match appearance {
        Appearance::Dark => "dark",
        Appearance::Light => "light",
    };
    let default_name = match appearance {
        Appearance::Dark => "Material Oceanic",
        Appearance::Light => "Material Lighter",
    };
    let family: Value = settings::parse_json_with_comments(MATERIAL)?;
    let themes = family["themes"]
        .as_array()
        .context("the bundled themes are not readable")?;
    let find = |wanted: &str| {
        themes
            .iter()
            .find(|theme| theme["appearance"] == appearance_name && theme["name"] == wanted)
    };
    find(name)
        .or_else(|| find(default_name))
        .cloned()
        .with_context(|| format!("the bundled theme {default_name} is missing"))
}

fn set_color(style: &mut Map<String, Value>, key: &str, color: Option<Color>) {
    if let Some(color) = color {
        style.insert(key.to_string(), color.hex().into());
    }
}

fn apply(scheme: &Scheme, style: &mut Map<String, Value>) {
    let text_color = scheme.foreground("TEXT");
    let text_background = scheme.background("TEXT");
    for key in [
        "editor.background",
        "editor.gutter.background",
        "toolbar.background",
        "tab.active_background",
        "terminal.background",
    ] {
        set_color(style, key, text_background);
    }
    set_color(style, "editor.foreground", text_color);
    set_color(style, "terminal.foreground", text_color);

    for (key, source) in FROM_COLORS {
        set_color(style, key, scheme.color(source));
    }
    for (key, source) in FROM_BACKGROUNDS {
        set_color(style, key, scheme.background(source));
    }
    set_color(
        style,
        "terminal.foreground",
        scheme.foreground("CONSOLE_NORMAL_OUTPUT"),
    );
    for (name, source) in FROM_CONSOLE {
        set_color(
            style,
            &format!("terminal.ansi.{name}"),
            scheme.foreground(source),
        );
    }
    set_color(
        style,
        "link_text.hover",
        scheme.foreground("HYPERLINK_ATTRIBUTES"),
    );
    set_color(
        style,
        "unreachable",
        scheme.foreground("NOT_USED_ELEMENT_ATTRIBUTES"),
    );
    for source in ["INLINE_PARAMETER_HINT", "INLAY_DEFAULT"] {
        set_color(style, "hint", scheme.foreground(source));
        set_color(style, "hint.background", scheme.background(source));
    }

    for (key, source) in [
        ("error", "ERRORS_ATTRIBUTES"),
        ("warning", "WARNING_ATTRIBUTES"),
        ("info", "INFO_ATTRIBUTES"),
    ] {
        // The IDE underlines a problem in the effect colour.
        let Some(color) = scheme.attribute(source).and_then(|attribute| {
            attribute
                .effect
                .or(attribute.error_stripe)
                .or(attribute.foreground)
        }) else {
            continue;
        };
        set_color(style, key, Some(color));
        set_color(
            style,
            &format!("{key}.background"),
            Some(color.with_alpha(0x1a)),
        );
        set_color(
            style,
            &format!("{key}.border"),
            Some(color.with_alpha(0x66)),
        );
    }

    apply_players(scheme, style);
    apply_syntax(scheme, style);
}

fn apply_players(scheme: &Scheme, style: &mut Map<String, Value>) {
    let Some(player) = style
        .get_mut("players")
        .and_then(Value::as_array_mut)
        .and_then(|players| players.first_mut())
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    let cursor = scheme.color("CARET_COLOR");
    set_color(player, "cursor", cursor);
    set_color(player, "background", cursor);
    set_color(player, "selection", scheme.color("SELECTION_BACKGROUND"));
}

fn apply_syntax(scheme: &Scheme, style: &mut Map<String, Value>) {
    let text_color = scheme.foreground("TEXT");
    let syntax = style
        .entry("syntax")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(syntax) = syntax.as_object_mut() else {
        return;
    };
    for (token, keys) in SYNTAX {
        let Some(attribute) = keys.iter().find_map(|key| scheme.attribute(key)) else {
            continue;
        };
        let entry = syntax
            .entry(token.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        let Some(entry) = entry.as_object_mut() else {
            continue;
        };
        let color = if attribute.is_plain() {
            text_color
        } else {
            attribute.foreground
        };
        set_color(entry, "color", color);
        set_color(entry, "background_color", attribute.background);
        if attribute.foreground.is_some() || attribute.font_type != 0 || attribute.is_plain() {
            let italic = attribute.font_type & 2 != 0;
            let bold = attribute.font_type & 1 != 0;
            entry.insert(
                "font_style".into(),
                if italic { "italic".into() } else { Value::Null },
            );
            entry.insert(
                "font_weight".into(),
                if bold { 700.into() } else { Value::Null },
            );
        }
    }
}

fn file_name(name: &str) -> String {
    let slug: String = name
        .chars()
        .map(|character| {
            if character.is_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let words = slug
        .split('-')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>();
    format!("jetbrains-{}.json", words.join("-"))
}

pub(crate) fn theme_from_scheme(scheme: &Scheme) -> Result<ThemeImport> {
    let display_name = scheme.display_name();
    let appearance = scheme.appearance();
    let mut theme = base_theme(appearance, display_name)?;
    let base_name = theme["name"].as_str().unwrap_or_default().to_string();
    // A name of its own, so that the theme does not replace the bundled one of the same name.
    let name = format!("{display_name} (JetBrains)");

    let style = theme
        .get_mut("style")
        .and_then(Value::as_object_mut)
        .context("a bundled theme has no style")?;
    apply(scheme, style);
    theme["name"] = name.clone().into();

    let family = json!({
        "name": name,
        "author": "Imported from a JetBrains colour scheme",
        "themes": [theme],
    });
    let mut json = serde_json::to_string_pretty(&family)?;
    json.push('\n');

    Ok(ThemeImport {
        file_name: file_name(display_name),
        name,
        appearance,
        json,
        own_entries: scheme.colors.len() + scheme.attributes.len(),
        base_name,
    })
}
