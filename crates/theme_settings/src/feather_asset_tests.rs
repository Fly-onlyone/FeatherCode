//! Feather: checks of the themes and icons it ships, as they are read.

use std::{collections::HashSet, path::PathBuf};

use anyhow::{Context as _, Result};
use gpui::{Hsla, Rgba};
use theme::{Appearance, IconThemeFamilyContent, Theme, default_icon_theme, try_parse_color};

use crate::feather_accent::{contrast, over};
use crate::{deserialize_user_theme, refine_theme_family};

/// (theme, check, why it may fail it)
const EXCEPTIONS: &[(&str, &str, &str)] = &[(
    "Material Oceanic",
    "line numbers",
    "the colors of the source, which Feather has shown since its first build",
)];

/// The default of `indent_guides.background_opacity`, and how many accents it is used with.
const INDENT_OPACITY: f32 = 0.1;
const INDENT_LEVELS: usize = 6;

fn assets() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets")
}

fn material_theme_json() -> Result<Vec<u8>> {
    let path = assets().join("themes/material/material.json");
    std::fs::read(&path).with_context(|| format!("reading {path:?}"))
}

pub(crate) fn bundled_material_themes() -> Result<Vec<Theme>> {
    let family = deserialize_user_theme(&material_theme_json()?)?;
    Ok(refine_theme_family(family).themes)
}

/// How far apart two colors are, out of 441.
fn distance(first: Hsla, second: Hsla) -> f32 {
    let first = Rgba::from(first);
    let second = Rgba::from(second);
    255.0
        * ((first.r - second.r).powi(2)
            + (first.g - second.g).powi(2)
            + (first.b - second.b).powi(2))
        .sqrt()
}

fn are_distinct(colors: [Hsla; 3]) -> bool {
    let [first, second, third] = colors;
    distance(first, second) >= 60.0
        && distance(second, third) >= 60.0
        && distance(first, third) >= 60.0
}

/// Every theme that Feather ships, also the ones it did not write.
fn shipped_themes() -> Result<Vec<Theme>> {
    let mut themes = bundled_material_themes()?;
    for family in ["one/one", "ayu/ayu", "gruvbox/gruvbox"] {
        let path = assets().join(format!("themes/{family}.json"));
        let json = std::fs::read(&path).with_context(|| format!("reading {path:?}"))?;
        themes.extend(refine_theme_family(deserialize_user_theme(&json)?).themes);
    }
    Ok(themes)
}

#[test]
fn comments_and_hints_can_be_read_on_every_line() -> Result<()> {
    let mut failures = Vec::new();
    for theme in shipped_themes()? {
        let colors = theme.colors();
        let editor = colors.editor_background;
        let added = over(colors.editor_diff_hunk_added_background, editor);
        let deleted = over(colors.editor_diff_hunk_deleted_background, editor);
        let lines = [
            ("plain", editor),
            ("added", added),
            ("added word", over(colors.version_control_word_added, added)),
            ("deleted", deleted),
            (
                "deleted word",
                over(colors.version_control_word_deleted, deleted),
            ),
            (
                "current",
                over(colors.editor_active_line_background, editor),
            ),
            (
                "debugger",
                over(colors.editor_debugger_active_line_background, editor),
            ),
        ];
        for name in ["comment", "comment.doc", "hint"] {
            let color = theme
                .syntax()
                .style_for_name(name)
                .and_then(|style| style.color)
                .with_context(|| format!("{}: no color for {name}", theme.name))?;
            for (line, background) in lines {
                let ratio = contrast(over(color, background), background);
                if ratio < 4.5 {
                    failures.push(format!(
                        "{}: {name} on the {line} line: {ratio}",
                        theme.name
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
    Ok(())
}

#[test]
fn hover_selection_and_the_line_of_the_debugger_can_be_told_apart() -> Result<()> {
    /// The layer over a hovered row, as `ui` draws it.
    const HOVER_OPACITY: f32 = 0.13;

    let mut failures = Vec::new();
    for theme in shipped_themes()? {
        let colors = theme.colors();
        let editor = colors.editor_background;
        let selected = colors.ghost_element_selected;
        let debugger = over(colors.editor_debugger_active_line_background, editor);
        let mut pairs = vec![
            ("editor and debugger line", editor, debugger, 30.0),
            (
                "selection and debugger line",
                over(selected, editor),
                debugger,
                20.0,
            ),
            (
                "hover and debugger line",
                over(colors.text.opacity(HOVER_OPACITY), editor),
                debugger,
                20.0,
            ),
        ];
        for background in [
            colors.panel_background,
            editor,
            colors.elevated_surface_background,
        ] {
            let hover = over(colors.text.opacity(HOVER_OPACITY), background);
            let selection = over(selected, background);
            pairs.extend([
                ("background and hover", background, hover, 20.0),
                ("background and selection", background, selection, 28.0),
                ("hover and selection", hover, selection, 10.0),
            ]);
        }
        for (pair, first, second, needed) in pairs {
            let apart = distance(first, second);
            if apart < needed {
                failures.push(format!("{}: {pair}: {apart}", theme.name));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
    Ok(())
}

#[test]
fn every_bundled_theme_can_be_read() -> Result<()> {
    let themes = bundled_material_themes()?;
    assert!(themes.len() >= 30, "only {} themes", themes.len());

    let mut failures = Vec::new();
    let mut names = HashSet::new();
    for theme in &themes {
        let name = theme.name.to_string();
        assert!(names.insert(name.clone()), "two themes are named {name}");

        let colors = theme.colors();
        let status = theme.status();
        let editor = colors.editor_background;
        let selection = theme.players().local().selection;
        let black = try_parse_color("#000000")?;
        let white = try_parse_color("#ffffff")?;
        let looks_light = contrast(black, editor) > contrast(white, editor);
        let checks = [
            (
                "text",
                contrast(colors.text, editor) >= 4.5
                    && contrast(colors.editor_foreground, editor) >= 4.5,
            ),
            (
                "muted text",
                contrast(colors.text_muted, editor) >= 3.0
                    && contrast(colors.text_muted, colors.background) >= 3.0,
            ),
            (
                "line numbers",
                contrast(colors.editor_line_number, colors.editor_gutter_background) >= 2.0,
            ),
            (
                "selection",
                contrast(selection, editor) >= 1.2
                    && contrast(colors.editor_foreground, over(selection, editor)) >= 3.0,
            ),
            (
                "version control",
                are_distinct([
                    colors.version_control_added,
                    colors.version_control_modified,
                    colors.version_control_deleted,
                ]),
            ),
            (
                "diagnostics",
                are_distinct([status.error, status.warning, status.info]),
            ),
            (
                "appearance",
                looks_light == (theme.appearance == Appearance::Light),
            ),
        ];
        for (check, passed) in checks {
            let is_excepted = EXCEPTIONS
                .iter()
                .any(|(theme, excepted, _)| *theme == name && *excepted == check);
            // An exception that is not needed any more has to go.
            if passed == is_excepted {
                failures.push(format!("{name}: {check}, passed: {passed}"));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
    Ok(())
}

#[test]
fn a_contrast_theme_shows_line_numbers_and_indentation() -> Result<()> {
    let themes = bundled_material_themes()?
        .into_iter()
        .filter(|theme| theme.name.ends_with(" Contrast"))
        .collect::<Vec<_>>();
    assert!(themes.len() >= 10, "only {} themes", themes.len());
    for theme in themes {
        let colors = theme.colors();
        let editor = colors.editor_background;
        for background in [editor, colors.editor_gutter_background] {
            assert!(
                contrast(over(colors.editor_line_number, background), background) >= 3.0,
                "{}: line numbers",
                theme.name
            );
        }

        let levels = theme
            .accents()
            .0
            .iter()
            .take(INDENT_LEVELS)
            .map(|accent| over(accent.opacity(INDENT_OPACITY), editor))
            .collect::<Vec<_>>();
        assert_eq!(levels.len(), INDENT_LEVELS, "{}", theme.name);
        // The first level comes after the last one.
        for (level, next) in levels.iter().zip(levels.iter().cycle().skip(1)) {
            assert!(
                distance(*level, *next) >= 9.0,
                "{}: two levels of indentation look alike",
                theme.name
            );
        }
    }
    Ok(())
}

#[test]
fn every_color_of_the_bundled_themes_parses() -> Result<()> {
    fn check(value: &serde_json::Value, path: &str) -> Result<()> {
        match value {
            serde_json::Value::Object(entries) => {
                for (key, value) in entries {
                    if key != "font_style" {
                        check(value, &format!("{path}/{key}"))?;
                    }
                }
            }
            serde_json::Value::Array(entries) => {
                for (index, value) in entries.iter().enumerate() {
                    check(value, &format!("{path}/{index}"))?;
                }
            }
            serde_json::Value::String(color) => {
                try_parse_color(color).with_context(|| path.to_string())?;
            }
            _ => {}
        }
        Ok(())
    }

    let family: serde_json::Value = serde_json::from_slice(&material_theme_json()?)?;
    let themes = family["themes"].as_array().context("no themes")?;
    for theme in themes {
        // An invalid color would be dropped without a word and the default shown instead.
        check(&theme["style"], &theme["name"].to_string())?;
    }
    Ok(())
}

#[test]
fn every_file_type_has_an_icon_that_parses() -> Result<()> {
    let path = assets().join("icons/material_file_icons/material_file_icons.json");
    let family: IconThemeFamilyContent = serde_json::from_slice(&std::fs::read(path)?)?;
    let icon_theme = family.themes.first().context("no icon theme")?;

    let default = default_icon_theme();
    let file_types: HashSet<&String> = default
        .file_icons
        .keys()
        .chain(default.file_stems.values())
        .chain(default.file_suffixes.values())
        .collect();
    let missing: Vec<_> = file_types
        .into_iter()
        .filter(|file_type| !icon_theme.file_icons.contains_key(*file_type))
        .collect();
    assert!(missing.is_empty(), "no icon for {missing:?}");

    let mut paths: Vec<_> = icon_theme
        .file_icons
        .values()
        .map(|icon| icon.path.clone())
        .collect();
    let folders = std::iter::once(&icon_theme.directory_icons)
        .chain(icon_theme.named_directory_icons.values());
    for folder in folders {
        let collapsed = folder.collapsed.clone().context("no closed folder")?;
        let expanded = folder.expanded.clone().context("no open folder")?;
        assert_ne!(collapsed, expanded);
        paths.push(collapsed);
        paths.push(expanded);
    }
    paths.extend(icon_theme.chevron_icons.collapsed.clone());
    paths.extend(icon_theme.chevron_icons.expanded.clone());

    let options = usvg::Options::default();
    for path in paths {
        let contents = std::fs::read(assets().join(path.as_ref()))
            .with_context(|| format!("reading {path}"))?;
        usvg::Tree::from_data(&contents, &options).with_context(|| format!("parsing {path}"))?;
    }
    Ok(())
}
