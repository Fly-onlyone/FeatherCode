//! Feather: Editor > Color Scheme, with the themes as schemes, their colors of general text,
//! language defaults and version control, and a preview. A changed color is an override of the
//! theme in the user's settings and a duplicate is a theme file of the user, so a theme that is
//! shipped or installed is never written. The preview of Editor > Font is here too.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result};
use fs::Fs;
use gpui::{AnyElement, AsyncApp, Hsla, PromptLevel, ReadGlobal as _, Rgba, TaskExt as _};
use serde_json::Value;
use settings::{
    HighlightStyleContent, Settings as _, SettingsStore, ThemeColor, ThemeStyleContent,
};
use theme::{SystemAppearance, Theme, ThemeRegistry};
use theme_settings::ThemeSettings;
use ui::{PopoverMenu, Tooltip, prelude::*};
use util::ResultExt as _;

use crate::{
    SettingsPage, SettingsPageItem, SettingsWindow, SubPageLink, USER,
    components::{SettingsInputField, theme_picker},
    settings_dialog::{SettingsWrites, after_user_writes},
};

const PAGE_TITLE: &str = "Color Scheme";

pub(crate) fn page() -> SettingsPage {
    SettingsPage {
        title: PAGE_TITLE,
        items: Box::new([
            SettingsPageItem::SectionHeader(PAGE_TITLE),
            SettingsPageItem::SubPageLink(SubPageLink {
                title: PAGE_TITLE.into(),
                r#type: Default::default(),
                description: None,
                search_aliases: &[
                    "theme",
                    "colors",
                    "syntax highlighting",
                    "foreground",
                    "background",
                    "version control",
                    "duplicate",
                ],
                json_path: None,
                in_json: false,
                files: USER,
                render: |settings_window, _, window, cx| render(settings_window, window, cx),
            }),
        ]),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Key {
    Foreground,
    Background,
    CurrentLine,
    LineNumbers,
    Text,
    Syntax(&'static str),
    Added,
    Modified,
    Deleted,
    Conflict,
}

const GROUPS: &[(&str, &[(&str, Key)])] = &[
    (
        "General",
        &[
            ("Default text", Key::Foreground),
            ("Editor background", Key::Background),
            ("Caret row", Key::CurrentLine),
            ("Line numbers", Key::LineNumbers),
            ("Interface text", Key::Text),
        ],
    ),
    (
        "Language Defaults",
        &[
            ("Keyword", Key::Syntax("keyword")),
            ("String", Key::Syntax("string")),
            ("Number", Key::Syntax("number")),
            ("Comment", Key::Syntax("comment")),
            ("Function", Key::Syntax("function")),
            ("Type", Key::Syntax("type")),
            ("Variable", Key::Syntax("variable")),
            ("Constant", Key::Syntax("constant")),
            ("Property", Key::Syntax("property")),
            ("Operator", Key::Syntax("operator")),
            ("Punctuation", Key::Syntax("punctuation")),
        ],
    ),
    (
        "Version Control",
        &[
            ("Added lines", Key::Added),
            ("Modified lines", Key::Modified),
            ("Deleted lines", Key::Deleted),
            ("Conflicts", Key::Conflict),
        ],
    ),
];

impl Key {
    fn id(self) -> &'static str {
        match self {
            Self::Foreground => "editor.foreground",
            Self::Background => "editor.background",
            Self::CurrentLine => "editor.active_line.background",
            Self::LineNumbers => "editor.line_number",
            Self::Text => "text",
            Self::Syntax(name) => name,
            Self::Added => "version_control.added",
            Self::Modified => "version_control.modified",
            Self::Deleted => "version_control.deleted",
            Self::Conflict => "version_control.conflict",
        }
    }

    fn effective(self, theme: &Theme) -> Option<Hsla> {
        let colors = theme.colors();
        Some(match self {
            Self::Foreground => colors.editor_foreground,
            Self::Background => colors.editor_background,
            Self::CurrentLine => colors.editor_active_line_background,
            Self::LineNumbers => colors.editor_line_number,
            Self::Text => colors.text,
            Self::Syntax(name) => return theme.syntax().style_for_name(name)?.color,
            Self::Added => colors.version_control_added,
            Self::Modified => colors.version_control_modified,
            Self::Deleted => colors.version_control_deleted,
            Self::Conflict => colors.version_control_conflict,
        })
    }

    fn overridden(self, style: &ThemeStyleContent) -> bool {
        let colors = &style.colors;
        match self {
            Self::Foreground => colors.editor_foreground.is_some(),
            Self::Background => colors.editor_background.is_some(),
            Self::CurrentLine => colors.editor_active_line_background.is_some(),
            Self::LineNumbers => colors.editor_line_number.is_some(),
            Self::Text => colors.text.is_some(),
            Self::Syntax(name) => style
                .syntax
                .get(name)
                .is_some_and(|highlight| highlight.color.is_some()),
            Self::Added => colors.version_control_added.is_some(),
            Self::Modified => colors.version_control_modified.is_some(),
            Self::Deleted => colors.version_control_deleted.is_some(),
            Self::Conflict => colors.version_control_conflict.is_some(),
        }
    }

    fn set(self, style: &mut ThemeStyleContent, color: Option<ThemeColor>) {
        let colors = &mut style.colors;
        match self {
            Self::Foreground => colors.editor_foreground = color,
            Self::Background => colors.editor_background = color,
            Self::CurrentLine => colors.editor_active_line_background = color,
            Self::LineNumbers => colors.editor_line_number = color,
            Self::Text => colors.text = color,
            Self::Syntax(name) => {
                let highlight = style.syntax.entry(name.to_string()).or_default();
                highlight.color = color;
                if *highlight == HighlightStyleContent::default() {
                    style.syntax.shift_remove(name);
                }
            }
            Self::Added => colors.version_control_added = color,
            Self::Modified => colors.version_control_modified = color,
            Self::Deleted => colors.version_control_deleted = color,
            Self::Conflict => colors.version_control_conflict = color,
        }
    }
}

/// `#rrggbb`, with the alpha only where the color is not opaque.
fn hex(color: Hsla) -> String {
    let color = Rgba::from(color);
    let byte = |channel: f32| (channel.clamp(0., 1.) * 255.).round() as u8;
    let text = format!(
        "#{:02x}{:02x}{:02x}",
        byte(color.r),
        byte(color.g),
        byte(color.b)
    );
    match byte(color.a) {
        255 => text,
        alpha => format!("{text}{alpha:02x}"),
    }
}

fn is_color(text: &str) -> bool {
    text.strip_prefix('#').is_some_and(|digits| {
        matches!(digits.len(), 3 | 4 | 6 | 8)
            && digits.chars().all(|digit| digit.is_ascii_hexdigit())
    })
}

fn set_color(
    theme_name: &str,
    key: Key,
    color: Option<String>,
    content: &mut settings::SettingsContent,
) {
    let overrides = &mut content.theme.theme_overrides;
    let style = overrides.entry(theme_name.to_string()).or_default();
    key.set(style, color.map(ThemeColor::from));
    if *style == ThemeStyleContent::default() {
        overrides.remove(theme_name);
    }
}

fn write_color(theme_name: SharedString, key: Key, color: Option<String>, cx: &App) {
    SettingsStore::global(cx).update_settings_file(<dyn Fs>::global(cx), move |content, _| {
        set_color(&theme_name, key, color, content);
    });
}

pub(crate) fn select_scheme(name: SharedString, cx: &mut App) {
    let registry = ThemeRegistry::global(cx);
    let Some(theme) = registry.get(&name).log_err() else {
        return;
    };
    let appearance = theme.appearance;
    let system_appearance = SystemAppearance::global(cx).0;
    SettingsStore::global(cx).update_settings_file(<dyn Fs>::global(cx), move |content, _| {
        theme_settings::set_theme(content, name.to_string(), appearance, system_appearance);
    });
}

pub(crate) fn render(
    settings_window: &SettingsWindow,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let theme = cx.theme().clone();
    let name = theme.name.clone();
    let own_file = own_file_row(&name, settings_window, window, cx);
    let overrides = ThemeSettings::get_global(cx)
        .theme_overrides
        .get(name.as_ref())
        .cloned()
        .unwrap_or_default();
    let writes = settings_window.dialog.writes.clone();
    let has_overrides = overrides != ThemeStyleContent::default();

    let scheme_picker = {
        let current = name.clone();
        PopoverMenu::new("color-scheme-picker")
            .trigger(
                Button::new("color-scheme-trigger", name.clone())
                    .style(ButtonStyle::Outlined)
                    .tab_index(0_isize)
                    .end_icon(Icon::new(IconName::ChevronUpDown).color(Color::Muted)),
            )
            .menu(move |window, cx| {
                let current = current.clone();
                Some(cx.new(|cx| {
                    theme_picker(current, |name, _, cx| select_scheme(name, cx), window, cx)
                }))
            })
    };

    let header = h_flex()
        .gap_2()
        .child(Label::new("Scheme:"))
        .child(scheme_picker)
        .child(
            Button::new("color-scheme-duplicate", "Duplicate")
                .style(ButtonStyle::OutlinedGhost)
                .tab_index(0_isize)
                .tooltip(Tooltip::text(
                    "Copy this scheme into a theme file of your own",
                ))
                .on_click({
                    let name = name.clone();
                    cx.listener(move |_, _, window, cx| {
                        duplicate_scheme(name.clone(), writes.clone(), window, cx)
                    })
                }),
        )
        .when(has_overrides, |this| {
            this.child(
                Button::new("color-scheme-restore", "Restore Defaults")
                    .style(ButtonStyle::OutlinedGhost)
                    .tab_index(0_isize)
                    .tooltip(Tooltip::text(
                        "Remove your changes to the colors of this scheme",
                    ))
                    .on_click({
                        let name = name.clone();
                        move |_, _, cx| {
                            let name = name.clone();
                            SettingsStore::global(cx).update_settings_file(
                                <dyn Fs>::global(cx),
                                move |content, _| {
                                    content.theme.theme_overrides.remove(name.as_ref());
                                },
                            );
                        }
                    }),
            )
        });

    let groups = GROUPS.iter().map(|(group, rows)| {
        v_flex()
            .gap_1()
            .child(Label::new(*group).color(Color::Muted))
            .children(
                rows.iter()
                    .map(|(label, key)| color_row(&name, &theme, &overrides, label, *key, cx)),
            )
    });

    v_flex()
        .gap_4()
        .child(header)
        .children(own_file)
        .child(preview(&theme, cx))
        .children(groups)
        .into_any_element()
}

fn color_row(
    theme_name: &SharedString,
    theme: &Theme,
    overrides: &ThemeStyleContent,
    label: &'static str,
    key: Key,
    cx: &App,
) -> AnyElement {
    let color = key.effective(theme);
    let text = color.map(hex).unwrap_or_default();
    let overridden = key.overridden(overrides);

    h_flex()
        .gap_2()
        .child(div().w(rems(12.)).child(Label::new(label)))
        .child(
            div()
                .size_4()
                .rounded_sm()
                // A color like that of the background is told apart by its outline.
                .border_1()
                .border_color(cx.theme().colors().border)
                .when_some(color, |this, color| this.bg(color)),
        )
        .child(
            SettingsInputField::new(SharedString::from(format!(
                "color-{theme_name}-{}",
                key.id()
            )))
            .tab_index(0)
            .with_buffer_font()
            .aria_label(format!("{label} color"))
            .with_placeholder("#rrggbb")
            .with_initial_text(text)
            .confirm_on_focus_out()
            .on_confirm({
                let theme_name = theme_name.clone();
                move |value, _, cx| {
                    let value = value.map(|value| value.trim().to_string());
                    if let Some(value) = &value {
                        // Leaving the field unchanged must not turn the color into an override.
                        let unchanged =
                            key.effective(cx.theme()).map(hex).as_deref() == Some(value.as_str());
                        if unchanged || !is_color(value) {
                            return;
                        }
                    }
                    write_color(theme_name.clone(), key, value, cx);
                }
            }),
        )
        .when(overridden, |this| {
            this.child(
                IconButton::new(
                    SharedString::from(format!("restore-color-{}", key.id())),
                    IconName::Undo,
                )
                .icon_size(IconSize::Small)
                .icon_color(Color::Muted)
                .tab_index(0_isize)
                .aria_label("Restore Default")
                .tooltip(Tooltip::text("Restore Default"))
                .on_click({
                    let theme_name = theme_name.clone();
                    move |_, _, cx| write_color(theme_name.clone(), key, None, cx)
                }),
            )
        })
        .into_any_element()
}

/// A few lines with the colors of the scheme, so that a change shows without a file being open.
fn preview(theme: &Theme, cx: &App) -> AnyElement {
    let settings = ThemeSettings::get_global(cx);
    let font = settings.buffer_font.family.clone();
    let foreground = theme.colors().editor_foreground;
    let color = |key: Key| key.effective(theme).unwrap_or(foreground);
    let syntax = |name: &'static str| color(Key::Syntax(name));
    let plain = foreground;

    let lines: [(Option<Key>, Vec<(&str, Hsla)>); 6] = [
        (None, vec![("// The total of an order", syntax("comment"))]),
        (
            None,
            vec![
                ("fn ", syntax("keyword")),
                ("total", syntax("function")),
                ("(", syntax("punctuation")),
                ("items", syntax("variable")),
                (": &[", syntax("punctuation")),
                ("Item", syntax("type")),
                ("]) {", syntax("punctuation")),
            ],
        ),
        (
            Some(Key::Added),
            vec![
                ("    let ", syntax("keyword")),
                ("label", syntax("variable")),
                (" = ", syntax("operator")),
                ("\"Total\"", syntax("string")),
                (";", syntax("punctuation")),
            ],
        ),
        (
            Some(Key::Modified),
            vec![
                ("    const ", syntax("keyword")),
                ("LIMIT", syntax("constant")),
                (" = ", syntax("operator")),
                ("100", syntax("number")),
                (";", syntax("punctuation")),
            ],
        ),
        (
            Some(Key::Deleted),
            vec![
                ("    order", plain),
                (".", syntax("punctuation")),
                ("count", syntax("property")),
            ],
        ),
        (Some(Key::Conflict), vec![("}", syntax("punctuation"))]),
    ];

    v_flex()
        .w_full()
        .py_2()
        .rounded_sm()
        .border_1()
        .border_color(theme.colors().border)
        .bg(theme.colors().editor_background)
        .font_family(font)
        .text_size(settings.buffer_font_size(cx))
        .children(
            lines
                .into_iter()
                .enumerate()
                .map(|(number, (change, spans))| {
                    h_flex()
                        .w_full()
                        .gap_2()
                        .when(number == 2, |this| {
                            this.bg(theme.colors().editor_active_line_background)
                        })
                        .child(
                            div()
                                .w_1()
                                .h_4()
                                .when_some(change, |this, change| this.bg(color(change))),
                        )
                        .child(
                            div()
                                .w_6()
                                .text_color(theme.colors().editor_line_number)
                                .child((number + 1).to_string()),
                        )
                        .child(h_flex().children(spans.into_iter().map(|(text, color)| {
                            div()
                                .whitespace_nowrap()
                                .text_color(color)
                                .child(text.to_string())
                        })))
                }),
        )
        .into_any_element()
}

/// The preview of Editor > Font: the letters and the signs that ligatures join.
pub(crate) fn render_font_preview(
    _settings_window: &SettingsWindow,
    _window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    const LINES: &[&str] = &[
        "abcdefghijklmnopqrstuvwxyz",
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        "0123456789 (){}[] +-*/ %$#@",
        "-> => != == >= <= && || :: ...",
        "Il1| O0o ,.;: `'\"",
    ];
    let settings = ThemeSettings::get_global(cx);
    let size = settings.buffer_font_size(cx);
    let line_height = size * settings.line_height();

    v_flex()
        .w_full()
        .p_2()
        .rounded_sm()
        .border_1()
        .border_color(cx.theme().colors().border)
        .bg(cx.theme().colors().editor_background)
        .text_color(cx.theme().colors().editor_foreground)
        .font(settings.buffer_font.clone())
        .text_size(size)
        .line_height(line_height)
        .children(LINES.iter().map(|line| div().child(*line)))
        .into_any_element()
}

/// The theme of that name, as its file holds it.
async fn find_theme(name: &str, fs: &Arc<dyn Fs>, cx: &mut AsyncApp) -> Result<Value> {
    use futures::StreamExt as _;

    fn named(text: &str, name: &str) -> Option<Value> {
        let family: Value = settings::parse_json_with_comments(text).ok()?;
        family
            .get("themes")?
            .as_array()?
            .iter()
            .find(|theme| theme.get("name").and_then(Value::as_str) == Some(name))
            .cloned()
    }

    // A theme of the user stands before a shipped one of the same name, as it does when loaded.
    if let Ok(mut entries) = fs.read_dir(paths::themes_dir()).await {
        while let Some(entry) = entries.next().await {
            let Some(path) = entry.log_err() else {
                continue;
            };
            if let Some(theme) = fs
                .load(&path)
                .await
                .log_err()
                .and_then(|text| named(&text, name))
            {
                return Ok(theme);
            }
        }
    }
    let assets = cx.update(|cx| cx.asset_source().clone());
    for path in assets.list("themes/")? {
        if !path.ends_with(".json") {
            continue;
        }
        let Some(bytes) = assets.load(&path)? else {
            continue;
        };
        if let Some(theme) = named(&String::from_utf8_lossy(&bytes), name) {
            return Ok(theme);
        }
    }
    // The themes that extensions bring lie in the folder of each extension.
    let installed = paths::extensions_dir().join("installed");
    if let Ok(mut extensions) = fs.read_dir(&installed).await {
        while let Some(extension) = extensions.next().await {
            let Some(extension) = extension.log_err() else {
                continue;
            };
            let Ok(mut entries) = fs.read_dir(&extension.join("themes")).await else {
                continue;
            };
            while let Some(entry) = entries.next().await {
                let Some(path) = entry.log_err() else {
                    continue;
                };
                if let Some(theme) = fs
                    .load(&path)
                    .await
                    .log_err()
                    .and_then(|text| named(&text, name))
                {
                    return Ok(theme);
                }
            }
        }
    }
    anyhow::bail!("The file of the colors of “{name}” was not found")
}

/// The file of a scheme of the user: one in the themes folder that holds this theme and no
/// other, as Duplicate writes it.
async fn own_scheme_file(name: &str, fs: &Arc<dyn Fs>) -> Option<PathBuf> {
    use futures::StreamExt as _;

    let mut entries = fs.read_dir(paths::themes_dir()).await.ok()?;
    while let Some(entry) = entries.next().await {
        let Some(path) = entry.log_err() else {
            continue;
        };
        let Some(text) = fs.load(&path).await.log_err() else {
            continue;
        };
        if holds_only(&text, name) {
            return Some(path);
        }
    }
    None
}

/// Whether the file holds this theme and no other. A file with several themes was written by
/// hand, so it is never renamed or deleted as a whole.
fn holds_only(text: &str, name: &str) -> bool {
    let Ok(family) = settings::parse_json_with_comments::<Value>(text) else {
        return false;
    };
    matches!(
        family.get("themes").and_then(Value::as_array).map(Vec::as_slice),
        Some([theme]) if theme.get("name").and_then(Value::as_str) == Some(name)
    )
}

/// The text of the file of a scheme, read again before it is renamed or deleted: it may have
/// changed since the page found it.
async fn read_own_scheme(path: &Path, name: &str, fs: &Arc<dyn Fs>) -> Result<String> {
    let text = fs.load(path).await?;
    anyhow::ensure!(
        holds_only(&text, name),
        "{} no longer holds only this scheme, so it was left as it is",
        path.display()
    );
    Ok(text)
}

/// Removes the file of a scheme and returns what it held.
async fn remove_own_scheme(path: &Path, name: &str, fs: &Arc<dyn Fs>) -> Result<String> {
    let text = read_own_scheme(path, name, fs).await?;
    fs.remove_file(path, Default::default()).await?;
    Ok(text)
}

/// The name and Delete of a scheme that is the user's own.
fn own_file_row(
    name: &SharedString,
    settings_window: &SettingsWindow,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> Option<AnyElement> {
    let generation = settings_window.dialog.generation;
    let key = SharedString::from(format!("scheme-file-{generation}-{name}"));
    let file = window.use_keyed_state(key, cx, {
        let name = name.clone();
        move |_, cx| {
            let fs = <dyn Fs>::global(cx);
            cx.spawn(async move |this, cx| {
                let file = own_scheme_file(&name, &fs).await;
                this.update(cx, |this: &mut Option<PathBuf>, cx| {
                    *this = file;
                    cx.notify();
                })
                .log_err();
            })
            .detach();
            None::<PathBuf>
        }
    });
    let path = file.read(cx).clone()?;
    let writes = settings_window.dialog.writes.clone();
    let settings_window = cx.weak_entity();

    let name_field = SettingsInputField::new(SharedString::from(format!("scheme-name-{name}")))
        .tab_index(0)
        .aria_label("Scheme name")
        .with_initial_text(name.to_string())
        .confirm_on_focus_out()
        .on_confirm({
            let (name, path, writes) = (name.clone(), path.clone(), writes.clone());
            let settings_window = settings_window.clone();
            move |value, window, cx| {
                let Some(to) = value.map(|value| value.trim().to_string()) else {
                    return;
                };
                let (name, path, writes) = (name.clone(), path.clone(), writes.clone());
                settings_window
                    .update(cx, |_, cx| {
                        rename_scheme(path, name, to, writes, window, cx)
                    })
                    .log_err();
            }
        });
    let delete = Button::new("color-scheme-delete", "Delete")
        .style(ButtonStyle::OutlinedGhost)
        .tab_index(0_isize)
        .on_click({
            let name = name.clone();
            move |_, window, cx| {
                let (name, path, writes) = (name.clone(), path.clone(), writes.clone());
                settings_window
                    .update(cx, |_, cx| delete_scheme(path, name, writes, window, cx))
                    .log_err();
            }
        });

    Some(
        h_flex()
            .gap_2()
            .child(Label::new("Name:"))
            .child(name_field)
            .child(delete)
            .into_any_element(),
    )
}

/// The scheme that Feather's default settings name for an appearance.
fn default_scheme(defaults: &settings::SettingsContent, appearance: theme::Appearance) -> &str {
    match (&defaults.theme.theme, appearance) {
        (Some(settings::ThemeSelection::Static(theme)), _) => &theme.0,
        (Some(settings::ThemeSelection::Dynamic { light, .. }), theme::Appearance::Light) => {
            &light.0
        }
        (Some(settings::ThemeSelection::Dynamic { dark, .. }), theme::Appearance::Dark) => &dark.0,
        (None, _) => theme_settings::default_theme(appearance),
    }
}

/// Takes a scheme's name out of the settings: for `to`, or for the default scheme when it was
/// deleted.
fn replace_scheme(
    content: &mut settings::SettingsContent,
    from: &str,
    to: Option<&str>,
    defaults: &settings::SettingsContent,
) {
    let replace = |theme: &mut settings::ThemeName, appearance: theme::Appearance| {
        if theme.0.as_ref() == from {
            let name = to.unwrap_or_else(|| default_scheme(defaults, appearance));
            *theme = settings::ThemeName(name.into());
        }
    };
    match content.theme.theme.as_mut() {
        Some(settings::ThemeSelection::Static(theme)) => replace(theme, theme::Appearance::Dark),
        Some(settings::ThemeSelection::Dynamic { light, dark, .. }) => {
            replace(light, theme::Appearance::Light);
            replace(dark, theme::Appearance::Dark);
        }
        None => {}
    }
    if let Some(style) = content.theme.theme_overrides.remove(from)
        && let Some(to) = to
    {
        content.theme.theme_overrides.insert(to.to_string(), style);
    }
}

fn rename_scheme(
    path: PathBuf,
    from: SharedString,
    to: String,
    writes: SettingsWrites,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) {
    if to == from.as_ref() {
        return;
    }
    let is_taken = ThemeRegistry::global(cx)
        .list_names()
        .iter()
        .any(|name| name.as_ref() == to);
    if to.is_empty() || is_taken || file_stem(&to).is_empty() {
        cx.defer_in(window, |this, _, cx| {
            this.dialog.set_notice(Some(
                "A color scheme needs a name that no other one has.".into(),
            ));
            cx.notify();
        });
        return;
    }
    let written = after_user_writes(cx, {
        let (from, to) = (from.clone(), to.clone());
        move |cx| {
            Box::pin(async move {
                let fs = cx.update(|cx| <dyn Fs>::global(cx));
                let text = read_own_scheme(&path, &from, &fs).await?;
                let mut family: Value = settings::parse_json_with_comments(&text)?;
                family
                    .as_object_mut()
                    .context("the theme file is not an object")?
                    .insert("name".into(), Value::String(to.clone()));
                family
                    .get_mut("themes")
                    .and_then(Value::as_array_mut)
                    .and_then(|themes| themes.first_mut())
                    .and_then(Value::as_object_mut)
                    .context("the theme file holds no theme")?
                    .insert("name".into(), Value::String(to.clone()));
                let new_path = paths::themes_dir().join(format!("{}.json", file_stem(&to)));
                anyhow::ensure!(
                    new_path == path || !fs.is_file(&new_path).await,
                    "{} exists already",
                    new_path.display()
                );
                let new_text = serde_json::to_string_pretty(&family)?;
                fs.atomic_write(new_path.clone(), new_text.clone()).await?;
                if new_path == path {
                    writes.record_file(&path, Some(&text), Some(&new_text));
                } else {
                    writes.record_file(&new_path, None, Some(&new_text));
                    fs.remove_file(&path, Default::default()).await?;
                    writes.record_file(&path, Some(&text), None);
                }
                anyhow::Ok(new_text)
            })
        }
    });

    cx.spawn_in(window, async move |this, cx| {
        let result = written
            .await
            .context("the dialog was closed")
            .and_then(|result| result);
        this.update(cx, |this, cx| {
            let loaded = result.and_then(|text| {
                theme_settings::load_user_theme(&ThemeRegistry::global(cx), text.as_bytes())
            });
            match loaded {
                Ok(()) => {
                    ThemeRegistry::global(cx).remove_user_themes(std::slice::from_ref(&from));
                    SettingsStore::global(cx).update_settings_file(
                        <dyn Fs>::global(cx),
                        move |content, cx| {
                            let defaults = SettingsStore::global(cx).raw_default_settings();
                            replace_scheme(content, &from, Some(&to), defaults)
                        },
                    );
                    this.dialog.set_notice(None);
                }
                Err(error) => this.dialog.set_notice(Some(
                    format!("Could not rename the scheme: {error:#}").into(),
                )),
            }
            cx.notify();
        })
        .log_err();
    })
    .detach();
}

/// Asks first and names what is lost.
fn delete_scheme(
    path: PathBuf,
    name: SharedString,
    writes: SettingsWrites,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) {
    let answer = window.prompt(
        PromptLevel::Warning,
        &format!("Delete the color scheme “{name}”?"),
        Some("Its file and the colors that you set for it are lost."),
        &["Delete", "Cancel"],
        cx,
    );
    cx.spawn_in(window, async move |this, cx| {
        if answer.await? != 0 {
            return anyhow::Ok(());
        }
        let name_in_file = name.clone();
        let written = this.update(cx, |_, cx| {
            after_user_writes(cx, move |cx| {
                Box::pin(async move {
                    let fs = cx.update(|cx| <dyn Fs>::global(cx));
                    let text = remove_own_scheme(&path, &name_in_file, &fs).await?;
                    writes.record_file(&path, Some(&text), None);
                    anyhow::Ok(())
                })
            })
        })?;
        let result = written
            .await
            .context("the dialog was closed")
            .and_then(|result| result);
        this.update(cx, |this, cx| {
            match result {
                Ok(()) => {
                    SettingsStore::global(cx).update_settings_file(<dyn Fs>::global(cx), {
                        let name = name.clone();
                        move |content, cx| {
                            let defaults = SettingsStore::global(cx).raw_default_settings();
                            replace_scheme(content, &name, None, defaults)
                        }
                    });
                    ThemeRegistry::global(cx).remove_user_themes(std::slice::from_ref(&name));
                }
                Err(error) => this.dialog.set_notice(Some(
                    format!("Could not delete the scheme: {error:#}").into(),
                )),
            }
            cx.notify();
        })
    })
    .detach_and_log_err(cx);
}

/// Puts the colors that are set here into the style of a theme.
fn merge_style(style: &mut serde_json::Map<String, Value>, overrides: Value) {
    let Value::Object(overrides) = overrides else {
        return;
    };
    for (key, value) in overrides {
        match value {
            Value::Null => {}
            Value::Array(values) if values.is_empty() => {}
            Value::Object(values) => {
                let target = style
                    .entry(key)
                    .or_insert_with(|| Value::Object(Default::default()));
                if let Value::Object(target) = target {
                    merge_style(target, Value::Object(values));
                }
            }
            value => {
                style.insert(key, value);
            }
        }
    }
}

fn file_stem(name: &str) -> String {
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
    stem.trim_matches('-').to_string()
}

fn copy_name(name: &str, taken: &[SharedString]) -> String {
    let mut copy = format!("{name} copy");
    let mut number = 1;
    while taken.iter().any(|taken| taken.as_ref() == copy) {
        number += 1;
        copy = format!("{name} copy {number}");
    }
    copy
}

fn duplicate_scheme(
    name: SharedString,
    writes: SettingsWrites,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) {
    let registry = ThemeRegistry::global(cx);
    let copy = copy_name(&name, &registry.list_names());
    let overrides = ThemeSettings::get_global(cx)
        .theme_overrides
        .get(name.as_ref())
        .cloned()
        .unwrap_or_default();
    let written = after_user_writes(cx, {
        let copy = copy.clone();
        move |mut cx| {
            Box::pin(async move {
                let fs = cx.update(|cx| <dyn Fs>::global(cx));
                let mut theme = find_theme(&name, &fs, &mut cx).await?;
                let object = theme
                    .as_object_mut()
                    .context("the theme is not an object")?;
                object.insert("name".into(), Value::String(copy.clone()));
                let style = object
                    .entry("style")
                    .or_insert_with(|| Value::Object(Default::default()));
                if let Value::Object(style) = style {
                    merge_style(style, serde_json::to_value(&overrides)?);
                }
                let family = serde_json::json!({
                    "name": copy,
                    "author": "",
                    "themes": [theme],
                });
                let path: PathBuf = paths::themes_dir().join(format!("{}.json", file_stem(&copy)));
                anyhow::ensure!(
                    !fs.is_file(&path).await,
                    "{} exists already",
                    path.display()
                );
                let text = serde_json::to_string_pretty(&family)?;
                fs.create_dir(paths::themes_dir()).await?;
                fs.atomic_write(path.clone(), text.clone()).await?;
                writes.record_file(&path, None, Some(&text));
                anyhow::Ok(text)
            })
        }
    });

    cx.spawn_in(window, async move |this, cx| {
        let result = written
            .await
            .context("the dialog was closed")
            .and_then(|result| result);
        this.update(cx, |this, cx| {
            let loaded = result.and_then(|text| {
                theme_settings::load_user_theme(&ThemeRegistry::global(cx), text.as_bytes())
            });
            match loaded {
                Ok(()) => select_scheme(copy.into(), cx),
                Err(error) => this.dialog.set_notice(Some(
                    format!("Could not duplicate the scheme: {error:#}").into(),
                )),
            }
            cx.notify();
        })
        .log_err();
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    async fn a_file_that_holds_several_schemes_is_not_removed(cx: &mut gpui::TestAppContext) {
        let fs = fs::FakeFs::new(cx.executor());
        fs.insert_tree(
            util::path!("/themes"),
            serde_json::json!({
                "one.json": r#"{ "themes": [{ "name": "Mine" }] }"#,
                "two.json": r#"{ "themes": [{ "name": "Mine" }, { "name": "Other" }] }"#,
            }),
        )
        .await;
        let fs: Arc<dyn Fs> = fs;
        let one = Path::new(util::path!("/themes/one.json"));
        let two = Path::new(util::path!("/themes/two.json"));

        assert!(remove_own_scheme(two, "Mine", &fs).await.is_err());
        assert!(remove_own_scheme(one, "Other", &fs).await.is_err());
        assert!(fs.is_file(two).await);
        assert!(fs.is_file(one).await);

        assert!(remove_own_scheme(one, "Mine", &fs).await.is_ok());
        assert!(!fs.is_file(one).await);
    }

    #[test]
    fn a_color_is_set_and_taken_back_without_leftovers() {
        let mut content = settings::SettingsContent::default();

        set_color(
            "One Dark",
            Key::Syntax("keyword"),
            Some("#ff0000".into()),
            &mut content,
        );
        set_color("One Dark", Key::Added, Some("#00ff00".into()), &mut content);
        let style = content
            .theme
            .theme_overrides
            .get("One Dark")
            .expect("override");
        assert!(Key::Syntax("keyword").overridden(style));
        assert!(Key::Added.overridden(style));
        assert!(!Key::Modified.overridden(style));

        set_color("One Dark", Key::Syntax("keyword"), None, &mut content);
        set_color("One Dark", Key::Added, None, &mut content);
        assert!(content.theme.theme_overrides.is_empty());
    }

    #[test]
    fn a_copy_keeps_the_theme_and_takes_the_changes() {
        let mut style = serde_json::json!({
            "editor.background": "#000000",
            "syntax": { "keyword": { "color": "#111111", "font_weight": 700 } },
        });
        let Value::Object(object) = &mut style else {
            panic!("an object");
        };
        merge_style(
            object,
            serde_json::json!({
                "editor.foreground": null,
                "players": [],
                "syntax": { "keyword": { "color": "#222222" } },
            }),
        );

        assert_eq!(
            style,
            serde_json::json!({
                "editor.background": "#000000",
                "syntax": { "keyword": { "color": "#222222", "font_weight": 700 } },
            })
        );
    }

    #[test]
    fn a_copy_gets_a_free_name() {
        let taken = vec![SharedString::from("Night copy")];
        assert_eq!(copy_name("Night", &taken), "Night copy 2");
        assert_eq!(file_stem("Night copy 2"), "night-copy-2");
    }

    #[test]
    fn a_renamed_or_deleted_scheme_leaves_the_settings() {
        let mut content = settings::SettingsContent::default();
        content.theme.theme = Some(settings::ThemeSelection::Dynamic {
            mode: Default::default(),
            light: settings::ThemeName("Day".into()),
            dark: settings::ThemeName("Night copy".into()),
        });
        set_color(
            "Night copy",
            Key::Added,
            Some("#00ff00".into()),
            &mut content,
        );

        let mut defaults = settings::SettingsContent::default();
        defaults.theme.theme = Some(settings::ThemeSelection::Dynamic {
            mode: Default::default(),
            light: settings::ThemeName("Material Lighter Contrast".into()),
            dark: settings::ThemeName("Material Oceanic Contrast".into()),
        });

        replace_scheme(&mut content, "Night copy", Some("Mine"), &defaults);
        assert!(content.theme.theme_overrides.contains_key("Mine"));
        assert!(!content.theme.theme_overrides.contains_key("Night copy"));

        replace_scheme(&mut content, "Mine", None, &defaults);
        assert!(content.theme.theme_overrides.is_empty());
        let Some(settings::ThemeSelection::Dynamic { light, dark, .. }) = content.theme.theme
        else {
            panic!("a selection by appearance");
        };
        assert_eq!(light.0.as_ref(), "Day");
        assert_eq!(dark.0.as_ref(), "Material Oceanic Contrast");
    }

    #[test]
    fn colors_are_read_and_written_as_hex() {
        assert!(is_color("#abc"));
        assert!(is_color("#aabbccdd"));
        assert!(!is_color("#ab"));
        assert!(!is_color("red"));
        assert_eq!(hex(gpui::rgb(0x336699).into()), "#336699");
    }
}
