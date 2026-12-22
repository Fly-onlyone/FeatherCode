//! Feather: the `accent_color` setting.

use gpui::{Hsla, Rgba};
use theme::{Appearance, Theme, ThemeColors};

/// What WCAG asks of text, and of the outline or shape of a control.
const TEXT_CONTRAST: f32 = 4.5;
const SHAPE_CONTRAST: f32 = 3.0;

/// Replaces the accent of `theme` with `accent`, keeping the alpha of every replaced color.
///
/// A theme does not say which of its colors is the accent. Its link color and its focus outline
/// carry it, so every key in one of those two colors belongs to it. The colors that mean
/// something on their own (terminal, version control, diagnostics, syntax) stay.
pub(crate) fn apply_accent_color(theme: &mut Theme, accent: Hsla) {
    let is_dark = theme.appearance == Appearance::Dark;
    let colors = &theme.styles.colors;
    let neutrals = [
        colors.text,
        colors.editor_foreground,
        colors.editor_background,
        colors.background,
    ];
    let own_accents: Vec<Hsla> = [colors.text_accent, colors.border_focused]
        .into_iter()
        // A theme that writes its links like its text would otherwise have all of it recolored.
        .filter(|own| !neutrals.iter().any(|neutral| is_same_hue(*own, *neutral)))
        .collect();
    let replacement = Replacement {
        accent: Hsla { a: 1.0, ..accent },
        is_dark,
        surfaces: [
            colors.editor_background,
            colors.background,
            colors.surface_background,
            colors.panel_background,
            colors.elevated_surface_background,
        ]
        .map(|surface| Hsla { a: 1.0, ..surface }),
        editor_text: colors.editor_foreground,
        own_accents,
    };

    // Named one by one, so that a color added upstream does not compile until it is placed here.
    let ThemeColors {
        text_accent,
        icon_accent,
        link_text_hover,
        editor_code_lens_foreground,
        terminal_background: _,
        terminal_foreground: _,
        terminal_bright_foreground: _,
        terminal_dim_foreground: _,
        terminal_ansi_background: _,
        terminal_ansi_black: _,
        terminal_ansi_bright_black: _,
        terminal_ansi_dim_black: _,
        terminal_ansi_red: _,
        terminal_ansi_bright_red: _,
        terminal_ansi_dim_red: _,
        terminal_ansi_green: _,
        terminal_ansi_bright_green: _,
        terminal_ansi_dim_green: _,
        terminal_ansi_yellow: _,
        terminal_ansi_bright_yellow: _,
        terminal_ansi_dim_yellow: _,
        terminal_ansi_blue: _,
        terminal_ansi_bright_blue: _,
        terminal_ansi_dim_blue: _,
        terminal_ansi_magenta: _,
        terminal_ansi_bright_magenta: _,
        terminal_ansi_dim_magenta: _,
        terminal_ansi_cyan: _,
        terminal_ansi_bright_cyan: _,
        terminal_ansi_dim_cyan: _,
        terminal_ansi_white: _,
        terminal_ansi_bright_white: _,
        terminal_ansi_dim_white: _,
        version_control_added: _,
        version_control_deleted: _,
        version_control_modified: _,
        version_control_renamed: _,
        version_control_conflict: _,
        version_control_ignored: _,
        version_control_word_added: _,
        version_control_word_deleted: _,
        version_control_conflict_marker_ours: _,
        version_control_conflict_marker_theirs: _,
        border,
        border_variant,
        border_focused,
        border_selected,
        border_transparent,
        border_disabled,
        elevated_surface_background,
        surface_background,
        background,
        element_background,
        element_hover,
        element_active,
        element_selected,
        element_selection_background,
        element_disabled,
        drop_target_background,
        drop_target_border,
        ghost_element_background,
        ghost_element_hover,
        ghost_element_active,
        ghost_element_selected,
        ghost_element_disabled,
        text,
        text_muted,
        text_placeholder,
        text_disabled,
        icon,
        icon_muted,
        icon_disabled,
        icon_placeholder,
        debugger_accent,
        status_bar_background,
        title_bar_background,
        title_bar_inactive_background,
        toolbar_background,
        tab_bar_background,
        tab_inactive_background,
        tab_active_background,
        search_match_background,
        search_active_match_background,
        panel_background,
        panel_focused_border,
        panel_indent_guide,
        panel_indent_guide_hover,
        panel_indent_guide_active,
        panel_overlay_background,
        panel_overlay_hover,
        pane_focused_border,
        pane_group_border,
        scrollbar_thumb_background,
        scrollbar_thumb_hover_background,
        scrollbar_thumb_active_background,
        scrollbar_thumb_border,
        scrollbar_track_background,
        scrollbar_track_border,
        minimap_thumb_background,
        minimap_thumb_hover_background,
        minimap_thumb_active_background,
        minimap_thumb_border,
        vim_normal_background,
        vim_insert_background,
        vim_replace_background,
        vim_visual_background,
        vim_visual_line_background,
        vim_visual_block_background,
        vim_yank_background,
        vim_helix_jump_label_foreground,
        vim_helix_normal_background,
        vim_helix_select_background,
        vim_normal_foreground,
        vim_insert_foreground,
        vim_replace_foreground,
        vim_visual_foreground,
        vim_visual_line_foreground,
        vim_visual_block_foreground,
        vim_helix_normal_foreground,
        vim_helix_select_foreground,
        editor_foreground,
        editor_background,
        editor_gutter_background,
        editor_subheader_background,
        editor_active_line_background,
        editor_highlighted_line_background,
        editor_debugger_active_line_background,
        editor_line_number,
        editor_active_line_number,
        editor_hover_line_number,
        editor_invisible,
        editor_wrap_guide,
        editor_active_wrap_guide,
        editor_indent_guide,
        editor_indent_guide_active,
        editor_document_highlight_read_background,
        editor_document_highlight_write_background,
        editor_document_highlight_bracket_background,
        editor_diff_hunk_added_background,
        editor_diff_hunk_added_hollow_background,
        editor_diff_hunk_added_hollow_border,
        editor_diff_hunk_deleted_background,
        editor_diff_hunk_deleted_hollow_background,
        editor_diff_hunk_deleted_hollow_border,
    } = &mut theme.styles.colors;

    for color in [text_accent, icon_accent, link_text_hover] {
        replacement.apply(color, TEXT_CONTRAST);
    }
    if let Some(color) = editor_code_lens_foreground {
        replacement.apply(color, TEXT_CONTRAST);
    }
    for color in [
        border,
        border_variant,
        border_focused,
        border_selected,
        border_transparent,
        border_disabled,
        elevated_surface_background,
        surface_background,
        background,
        element_background,
        element_hover,
        element_active,
        element_selected,
        element_selection_background,
        element_disabled,
        drop_target_background,
        drop_target_border,
        ghost_element_background,
        ghost_element_hover,
        ghost_element_active,
        ghost_element_selected,
        ghost_element_disabled,
        text,
        text_muted,
        text_placeholder,
        text_disabled,
        icon,
        icon_muted,
        icon_disabled,
        icon_placeholder,
        debugger_accent,
        status_bar_background,
        title_bar_background,
        title_bar_inactive_background,
        toolbar_background,
        tab_bar_background,
        tab_inactive_background,
        tab_active_background,
        search_match_background,
        search_active_match_background,
        panel_background,
        panel_focused_border,
        panel_indent_guide,
        panel_indent_guide_hover,
        panel_indent_guide_active,
        panel_overlay_background,
        panel_overlay_hover,
        pane_focused_border,
        pane_group_border,
        scrollbar_thumb_background,
        scrollbar_thumb_hover_background,
        scrollbar_thumb_active_background,
        scrollbar_thumb_border,
        scrollbar_track_background,
        scrollbar_track_border,
        minimap_thumb_background,
        minimap_thumb_hover_background,
        minimap_thumb_active_background,
        minimap_thumb_border,
        vim_normal_background,
        vim_insert_background,
        vim_replace_background,
        vim_visual_background,
        vim_visual_line_background,
        vim_visual_block_background,
        vim_yank_background,
        vim_helix_jump_label_foreground,
        vim_helix_normal_background,
        vim_helix_select_background,
        vim_normal_foreground,
        vim_insert_foreground,
        vim_replace_foreground,
        vim_visual_foreground,
        vim_visual_line_foreground,
        vim_visual_block_foreground,
        vim_helix_normal_foreground,
        vim_helix_select_foreground,
        editor_foreground,
        editor_background,
        editor_gutter_background,
        editor_subheader_background,
        editor_active_line_background,
        editor_highlighted_line_background,
        editor_debugger_active_line_background,
        editor_line_number,
        editor_active_line_number,
        editor_hover_line_number,
        editor_invisible,
        editor_wrap_guide,
        editor_active_wrap_guide,
        editor_indent_guide,
        editor_indent_guide_active,
        editor_document_highlight_read_background,
        editor_document_highlight_write_background,
        editor_document_highlight_bracket_background,
        editor_diff_hunk_added_background,
        editor_diff_hunk_added_hollow_background,
        editor_diff_hunk_added_hollow_border,
        editor_diff_hunk_deleted_background,
        editor_diff_hunk_deleted_hollow_background,
        editor_diff_hunk_deleted_hollow_border,
    ] {
        replacement.apply(color, SHAPE_CONTRAST);
    }

    // The first player is the user: its caret and selection are often the accent.
    if let Some(player) = theme.styles.player.0.first_mut() {
        for color in [
            &mut player.cursor,
            &mut player.background,
            &mut player.selection,
        ] {
            replacement.apply(color, SHAPE_CONTRAST);
        }
    }
}

struct Replacement {
    accent: Hsla,
    is_dark: bool,
    surfaces: [Hsla; 5],
    editor_text: Hsla,
    own_accents: Vec<Hsla>,
}

impl Replacement {
    /// Replaces `color` if it is one of the theme's accent colors. An opaque one has to reach
    /// `minimum` against every surface, so that it reads as text and, as a fill, leaves one of
    /// the backgrounds readable on it. A translucent one lies under text.
    fn apply(&self, color: &mut Hsla, minimum: f32) {
        if !self.own_accents.iter().any(|own| is_same_hue(*own, *color)) {
            return;
        }
        if color.a >= 1.0 {
            *color = toward(
                self.accent,
                if self.is_dark {
                    gpui::white()
                } else {
                    gpui::black()
                },
                |candidate| {
                    self.surfaces
                        .iter()
                        .all(|surface| contrast(candidate, *surface) >= minimum)
                },
            );
        } else {
            let [editor_background, ..] = self.surfaces;
            let under_text = |fill: Hsla| contrast(self.editor_text, over(fill, editor_background));
            let required = under_text(*color).min(TEXT_CONTRAST);
            let alpha = color.a;
            *color = toward(
                Hsla {
                    a: alpha,
                    ..self.accent
                },
                editor_background,
                |candidate| under_text(candidate) >= required,
            );
        }
    }
}

/// `color`, mixed with `target` only as far as it takes to satisfy `is_readable`.
fn toward(color: Hsla, target: Hsla, is_readable: impl Fn(Hsla) -> bool) -> Hsla {
    const STEPS: u8 = 50;
    let from = Rgba::from(color);
    let to = Rgba::from(target);
    let mixed = |step: u8| {
        let amount = f32::from(step) / f32::from(STEPS);
        let channel = |from: f32, to: f32| from + (to - from) * amount;
        Hsla::from(Rgba {
            r: channel(from.r, to.r),
            g: channel(from.g, to.g),
            b: channel(from.b, to.b),
            a: from.a,
        })
    };
    if is_readable(color) {
        return color;
    }
    (1..STEPS)
        .map(mixed)
        .find(|candidate| is_readable(*candidate))
        .unwrap_or_else(|| mixed(STEPS))
}

/// Whether two colors differ only by their alpha.
fn is_same_hue(first: Hsla, second: Hsla) -> bool {
    let first = Rgba::from(first);
    let second = Rgba::from(second);
    let is_close = |first: f32, second: f32| (first - second).abs() < 1.0 / 512.0;
    is_close(first.r, second.r) && is_close(first.g, second.g) && is_close(first.b, second.b)
}

/// `top` as it shows on the opaque `bottom`.
pub(crate) fn over(top: Hsla, bottom: Hsla) -> Hsla {
    Rgba::from(bottom).blend(Rgba::from(top)).into()
}

/// The WCAG contrast ratio of two colors, the first as it shows on the second.
pub(crate) fn contrast(foreground: Hsla, background: Hsla) -> f32 {
    let luminance = |color: Hsla| {
        let color = Rgba::from(color);
        let linear = |channel: f32| {
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
    };
    let foreground = luminance(over(foreground, background));
    let background = luminance(background);
    (foreground.max(background) + 0.05) / (foreground.min(background) + 0.05)
}

#[cfg(test)]
mod tests {
    use ::settings::{
        ParseStatus, RootUserSettings as _, SettingsContent, SettingsStore, ThemeColorsContent,
        ThemeStyleContent,
    };
    use gpui::{TestAppContext, UpdateGlobal as _};
    use theme::{ActiveTheme as _, try_parse_color};

    use super::*;
    use crate::feather_asset_tests::bundled_material_themes;

    fn color(hex: &str) -> anyhow::Result<Hsla> {
        try_parse_color(hex)
    }

    #[test]
    fn the_keys_of_the_accent_change_and_keep_their_alpha() -> anyhow::Result<()> {
        let themes = bundled_material_themes()?;
        let original = themes
            .iter()
            .find(|theme| theme.name == "Material Oceanic")
            .ok_or_else(|| anyhow::anyhow!("Material Oceanic is not bundled"))?;
        let mut theme = original.clone();
        apply_accent_color(&mut theme, color("#ffcc0040")?);

        let before = original.colors();
        let after = theme.colors();
        // Both of the theme's accents, the link color and the focus outline.
        for (before, after) in [
            (before.text_accent, after.text_accent),
            (before.icon_accent, after.icon_accent),
            (before.border_focused, after.border_focused),
            (
                before.scrollbar_thumb_hover_background,
                after.scrollbar_thumb_hover_background,
            ),
            (before.border_selected, after.border_selected),
            (
                before.scrollbar_thumb_background,
                after.scrollbar_thumb_background,
            ),
            (
                before.search_match_background,
                after.search_match_background,
            ),
            (before.drop_target_background, after.drop_target_background),
        ] {
            assert!(!is_same_hue(before, after), "{before:?} was not replaced");
            assert_eq!(before.a, after.a);
        }
        assert!(is_same_hue(after.border_focused, color("#ffcc00")?));

        assert_eq!(before.text, after.text);
        assert_eq!(before.border, after.border);
        assert_eq!(before.editor_background, after.editor_background);
        assert_eq!(before.element_selected, after.element_selected);
        assert_eq!(before.terminal_ansi_blue, after.terminal_ansi_blue);
        assert_eq!(before.version_control_added, after.version_control_added);
        assert_eq!(original.status(), theme.status());
        assert_eq!(original.accents(), theme.accents());
        Ok(())
    }

    #[test]
    fn any_chosen_color_stays_readable() -> anyhow::Result<()> {
        for original in bundled_material_themes()? {
            for chosen in [
                "#000000", "#ffffff", "#808080", "#0000ff", "#ff0000", "#ffff00",
            ] {
                let mut theme = original.clone();
                apply_accent_color(&mut theme, color(chosen)?);
                let colors = theme.colors();
                let case = format!("{chosen} in {}", theme.name);

                // As text on the backgrounds, and so as a fill with a background on it.
                for surface in [
                    colors.editor_background,
                    colors.background,
                    colors.elevated_surface_background,
                ] {
                    assert!(
                        contrast(colors.text_accent, surface) >= TEXT_CONTRAST,
                        "{case}"
                    );
                }

                // As a tint under the editor's text.
                let background = colors.editor_background;
                let under_text =
                    |fill: Hsla| contrast(colors.editor_foreground, over(fill, background));
                for (before, after) in [
                    (
                        original.colors().search_match_background,
                        colors.search_match_background,
                    ),
                    (
                        original.colors().editor_document_highlight_write_background,
                        colors.editor_document_highlight_write_background,
                    ),
                ] {
                    let required = under_text(before).min(TEXT_CONTRAST);
                    assert!(under_text(after) >= required - 0.01, "{case}");
                }
            }
        }
        Ok(())
    }

    #[gpui::test]
    fn the_setting_recolors_the_theme_until_it_is_removed(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            crate::init(theme::LoadThemes::JustBase, cx);
        });
        let original = cx.update(|cx| cx.theme().colors().text_accent);
        let set = |cx: &mut TestAppContext, accent: Option<&str>| {
            cx.update(|cx| {
                SettingsStore::update_global(cx, |store, cx| {
                    store.update_user_settings(cx, |settings| {
                        settings.theme.accent_color = accent.map(|color| color.to_string().into());
                    });
                });
            });
        };

        set(cx, Some("#ff0000"));
        let replaced = cx.update(|cx| cx.theme().colors().text_accent);
        assert_ne!(replaced, original);
        assert!(
            replaced.h < 0.02 || replaced.h > 0.98,
            "{replaced:?} is not red"
        );

        // A color the user names for one key wins over the accent.
        cx.update(|cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.theme.experimental_theme_overrides = Some(ThemeStyleContent {
                        colors: ThemeColorsContent {
                            text_accent: Some("#00ff00".into()),
                            ..Default::default()
                        },
                        ..Default::default()
                    });
                });
            });
        });
        let named = color("#00ff00")
            .map(|green| cx.update(|cx| is_same_hue(cx.theme().colors().text_accent, green)));
        assert!(matches!(named, Ok(true)), "{named:?}");

        cx.update(|cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.theme.experimental_theme_overrides = None;
                });
            });
        });
        set(cx, None);
        assert_eq!(cx.update(|cx| cx.theme().colors().text_accent), original);
    }

    #[test]
    fn a_value_that_is_no_color_is_reported() {
        let (settings, status) = SettingsContent::parse_json(r##"{ "accent_color": "teal" }"##);
        assert!(settings.is_some_and(|settings| settings.theme.accent_color.is_none()));
        assert!(
            matches!(&status, ParseStatus::Failed { error } if error.contains("accent_color")),
            "{status:?}"
        );

        let (settings, status) = SettingsContent::parse_json(r##"{ "accent_color": "#009688" }"##);
        assert!(settings.is_some_and(|settings| settings.theme.accent_color.is_some()));
        assert!(matches!(status, ParseStatus::Success), "{status:?}");
    }
}
