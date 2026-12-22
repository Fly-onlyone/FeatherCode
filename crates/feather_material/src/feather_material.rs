//! The place where the Material component library is brought into Feather.

use std::borrow::Cow;

use gpui::{
    App, AssetSource, ClickEvent, ElementId, Hsla, IntoElement, Rgba, SharedString, Window, px,
};
use gpui_mui::{Theme, ThemeMode, button::Button, contrast};
use settings::SettingsStore;
use theme::{ActiveTheme as _, Appearance, GlobalTheme};

pub use gpui_kinetic;
pub use gpui_mui;

/// Call after the IDE's theme settings are initialized.
///
/// Nothing is done here about reduced motion: the components read GPUI's own flag, which the
/// IDE already sets from its `reduce_motion` setting. No keys are bound either, so focus
/// traversal stays the IDE's.
pub fn init(cx: &mut App) {
    sync_theme(cx);
    cx.observe_global::<GlobalTheme>(sync_theme).detach();
    // A font change in the settings does not touch `GlobalTheme`.
    cx.observe_global::<SettingsStore>(sync_theme).detach();
}

/// A button that is only its label.
pub fn text_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    Button::new(id).label(label).text().on_click(on_click)
}

/// An asset source that serves the IDE's assets, then the Material components' icons.
pub struct AssetsWithFallback<T>(pub T);

impl<T: AssetSource> AssetSource for AssetsWithFallback<T> {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        // The IDE's source reports a path it does not have as an error, not as `None`.
        let primary = self.0.load(path);
        if matches!(primary, Ok(Some(_))) {
            return primary;
        }
        match gpui_mui::Assets.load(path)? {
            Some(bytes) => Ok(Some(bytes)),
            None => primary,
        }
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        let mut paths = self.0.list(path)?;
        for fallback_path in gpui_mui::Assets.list(path)? {
            if !paths.contains(&fallback_path) {
                paths.push(fallback_path);
            }
        }
        Ok(paths)
    }
}

/// What the Material theme takes from the IDE.
#[derive(Clone)]
struct IdeTheme {
    dark: bool,
    accent: Hsla,
    text: Hsla,
    text_muted: Hsla,
    border: Hsla,
    elevated_surface: Hsla,
    element: Hsla,
    panel: Hsla,
    editor_background: Hsla,
    background: Hsla,
    error: Hsla,
    success: Hsla,
    info: Hsla,
    warning: Hsla,
    yellow: Hsla,
    ui_font_family: SharedString,
    mono_font_family: SharedString,
}

impl IdeTheme {
    fn read(cx: &App) -> Self {
        let ide_theme = cx.theme();
        let colors = ide_theme.colors();
        let status = ide_theme.status();
        let fonts = theme::theme_settings(cx);
        Self {
            dark: matches!(ide_theme.appearance(), Appearance::Dark),
            accent: colors.text_accent,
            text: colors.text,
            text_muted: colors.text_muted,
            border: colors.border,
            elevated_surface: colors.elevated_surface_background,
            element: colors.element_background,
            panel: colors.panel_background,
            editor_background: colors.editor_background,
            background: colors.background,
            error: status.error,
            success: status.success,
            info: status.info,
            warning: status.warning,
            yellow: colors.terminal_ansi_yellow,
            ui_font_family: fonts.ui_font(cx).family.clone(),
            mono_font_family: fonts.buffer_font(cx).family.clone(),
        }
    }

    /// The label color on a button filled with `fill`.
    fn on_fill(&self, fill: Hsla) -> Hsla {
        // A translucent theme's backgrounds would let the fill show through the label.
        let opaque = |color: Hsla| Hsla { a: 1.0, ..color };
        let contrast_with_fill = |color: Hsla| contrast::ratio(rgb(color), rgb(fill));
        let editor_background = opaque(self.editor_background);
        let background = opaque(self.background);
        if contrast_with_fill(editor_background) >= contrast_with_fill(background) {
            editor_background
        } else {
            background
        }
    }

    /// A filled button's colors under the pointer and while pressed.
    fn hover_and_active(&self, fill: Hsla) -> (Hsla, Hsla) {
        // The library's own themes lighten on hover in light mode and darken in dark mode,
        // and darken on press in both, further in dark mode.
        let (hover, active) = if self.dark {
            (-0.04, -0.1)
        } else {
            (0.05, -0.05)
        };
        let shifted = |amount: f32| Hsla {
            l: (fill.l + amount).clamp(0.0, 1.0),
            ..fill
        };
        (shifted(hover), shifted(active))
    }

    fn material_theme(&self) -> Theme {
        let (button_primary_hover, button_primary_active) = self.hover_and_active(self.accent);
        let (danger_hover, danger_active) = self.hover_and_active(self.error);
        Theme {
            mode: if self.dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            primary: self.accent,
            button_primary: self.accent,
            button_primary_hover,
            button_primary_active,
            button_primary_foreground: self.on_fill(self.accent),
            danger: self.error,
            danger_hover,
            danger_active,
            danger_foreground: self.on_fill(self.error),
            foreground: self.text,
            muted_foreground: self.text_muted,
            border: self.border,
            popover: self.elevated_surface,
            popover_foreground: self.text,
            secondary: self.element,
            sidebar: self.panel,
            sidebar_primary: self.accent,
            link: self.accent,
            success: self.success,
            info: self.info,
            warning: self.warning,
            yellow: self.yellow,
            radius: px(4.),
            radius_lg: px(6.),
            font_family: self.ui_font_family.clone(),
            mono_font_family: self.mono_font_family.clone(),
        }
    }
}

fn rgb(color: Hsla) -> contrast::Rgb {
    let color = Rgba::from(color);
    [color.r, color.g, color.b]
}

fn sync_theme(cx: &mut App) {
    let theme = IdeTheme::read(cx).material_theme();
    // Settings change often, and setting the theme redraws every window.
    if cx.try_global::<Theme>() != Some(&theme) {
        Theme::set(cx, theme);
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Context, Render, TestAppContext, hsla};

    use super::*;

    fn ide_theme(dark: bool) -> IdeTheme {
        let color = |hue: f32| hsla(hue, 0.5, 0.5, 1.0);
        let lightness = |lightness: f32| hsla(0.0, 0.0, lightness, 1.0);
        IdeTheme {
            dark,
            accent: hsla(0.6, 0.8, if dark { 0.7 } else { 0.35 }, 1.0),
            text: color(0.02),
            text_muted: color(0.03),
            border: color(0.04),
            elevated_surface: color(0.05),
            element: color(0.06),
            panel: color(0.07),
            editor_background: lightness(if dark { 0.1 } else { 0.99 }),
            background: lightness(if dark { 0.2 } else { 0.9 }),
            error: hsla(0.0, 0.8, if dark { 0.65 } else { 0.4 }, 1.0),
            success: color(0.11),
            info: color(0.12),
            warning: color(0.13),
            yellow: color(0.14),
            ui_font_family: "Interface".into(),
            mono_font_family: "Code".into(),
        }
    }

    #[test]
    fn colors_reach_the_fields_the_components_read() {
        for dark in [true, false] {
            let ide_theme = ide_theme(dark);
            let theme = ide_theme.material_theme();

            assert_eq!(theme.is_dark(), dark);
            assert_eq!(theme.primary, ide_theme.accent);
            assert_eq!(theme.button_primary, ide_theme.accent);
            assert_eq!(theme.sidebar_primary, ide_theme.accent);
            assert_eq!(theme.link, ide_theme.accent);
            assert_eq!(theme.foreground, ide_theme.text);
            assert_eq!(theme.popover_foreground, ide_theme.text);
            assert_eq!(theme.muted_foreground, ide_theme.text_muted);
            assert_eq!(theme.border, ide_theme.border);
            assert_eq!(theme.popover, ide_theme.elevated_surface);
            assert_eq!(theme.secondary, ide_theme.element);
            assert_eq!(theme.sidebar, ide_theme.panel);
            assert_eq!(theme.danger, ide_theme.error);
            assert_eq!(theme.success, ide_theme.success);
            assert_eq!(theme.info, ide_theme.info);
            assert_eq!(theme.warning, ide_theme.warning);
            assert_eq!(theme.yellow, ide_theme.yellow);
            assert_eq!((theme.radius, theme.radius_lg), (px(4.), px(6.)));
            assert_eq!(theme.font_family, ide_theme.ui_font_family);
            assert_eq!(theme.mono_font_family, ide_theme.mono_font_family);
        }
    }

    #[test]
    fn filled_buttons_change_as_the_library_s_own_themes_do() {
        let dark = ide_theme(true).material_theme();
        assert!(dark.button_primary_hover.l < dark.button_primary.l);
        assert!(dark.button_primary_active.l < dark.button_primary_hover.l);
        assert!(dark.danger_active.l < dark.danger_hover.l);

        let light = ide_theme(false).material_theme();
        assert!(light.button_primary_hover.l > light.button_primary.l);
        assert!(light.button_primary_active.l < light.button_primary.l);
        assert!(light.danger_hover.l > light.danger.l);
        assert!(light.danger_active.l < light.danger.l);
    }

    #[test]
    fn a_filled_button_s_label_takes_the_background_that_contrasts_more() {
        let mut ide_theme = ide_theme(true);
        ide_theme.editor_background = hsla(0.0, 0.0, 0.1, 0.4);
        ide_theme.background = hsla(0.0, 0.0, 0.9, 0.4);

        ide_theme.accent = hsla(0.0, 0.0, 0.8, 1.0);
        assert_eq!(
            ide_theme.material_theme().button_primary_foreground,
            hsla(0.0, 0.0, 0.1, 1.0)
        );

        ide_theme.accent = hsla(0.0, 0.0, 0.2, 1.0);
        assert_eq!(
            ide_theme.material_theme().button_primary_foreground,
            hsla(0.0, 0.0, 0.9, 1.0)
        );
    }

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            init(cx);
        });
    }

    #[gpui::test]
    fn the_material_theme_follows_the_ide_theme(cx: &mut TestAppContext) {
        init_test(cx);
        let accent = hsla(0.3, 0.6, 0.5, 1.0);
        cx.update(|cx| {
            assert_eq!(Theme::of(cx).primary, cx.theme().colors().text_accent);

            let mut ide_theme = (**cx.theme()).clone();
            ide_theme.styles.colors.text_accent = accent;
            GlobalTheme::update_theme(cx, ide_theme.into());
        });
        cx.update(|cx| assert_eq!(Theme::of(cx).primary, accent));
    }

    struct ExampleView;

    impl Render for ExampleView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            text_button("example", "Example", |_, _, _| {})
        }
    }

    #[gpui::test]
    fn a_text_button_can_be_drawn(cx: &mut TestAppContext) {
        init_test(cx);
        let (_view, cx) = cx.add_window_view(|_, _| ExampleView);
        cx.run_until_parked();
    }

    struct IdeAssets;

    impl AssetSource for IdeAssets {
        fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
            if path == "icons/chevron-down.svg" {
                Ok(Some(Cow::Borrowed(b"ide")))
            } else {
                Err(anyhow::anyhow!("loading asset at path {path:?}"))
            }
        }

        fn list(&self, _path: &str) -> gpui::Result<Vec<SharedString>> {
            Ok(vec!["icons/chevron-down.svg".into()])
        }
    }

    #[test]
    fn the_ide_assets_win_and_missing_ones_fall_back_to_the_libraries() -> gpui::Result<()> {
        let assets = AssetsWithFallback(IdeAssets);
        let library_icon = gpui_mui::icons::CLOSE.as_str();

        assert_eq!(
            assets.load("icons/chevron-down.svg")?.as_deref(),
            Some(b"ide".as_slice())
        );
        assert!(
            assets
                .load(library_icon)?
                .is_some_and(|bytes| bytes.starts_with(b"<svg"))
        );
        assert!(assets.load("icons/no-such-icon.svg").is_err());

        let paths = assets.list("")?;
        assert!(paths.iter().any(|path| path == "icons/chevron-down.svg"));
        assert!(paths.iter().any(|path| path == library_icon));
        Ok(())
    }
}
