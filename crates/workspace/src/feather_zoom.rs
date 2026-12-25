//! "Zoom IDE" of the JetBrains IDEs, and the bubble near the top of the window that says how far
//! the window or the code is zoomed.

use std::{sync::Arc, time::Duration};

use fs::Fs;
use gpui::{Action, AnyElement, App, Global, Task, Window, deferred};
use settings::{Settings as _, update_settings_file};
use theme_settings::{
    DEFAULT_IDE_ZOOM, ThemeSettings, clamp_ide_zoom, larger_ide_zoom, smaller_ide_zoom,
};
use ui::prelude::*;
use zed_actions::{ResetBufferFontSize, ResetIdeZoom, ZoomIdeIn, ZoomIdeOut};

const SHOWN_FOR: Duration = Duration::from_millis(1200);

/// What the bubble gives the size of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zoomed {
    Window,
    CodeFont,
}

struct ZoomBubble {
    zoomed: Zoomed,
    /// `None` while the pointer is over the bubble, so that its link can be reached.
    hide: Option<Task<()>>,
}

impl Global for ZoomBubble {}

#[derive(Default)]
struct ZoomActions(usize);

impl Global for ZoomActions {}

/// How often a key, the menu or the bubble changed the zoom of the window. The settings window
/// tells by it a zoom that is no change of its own.
pub fn zoom_actions(cx: &App) -> usize {
    cx.try_global::<ZoomActions>()
        .map_or(0, |actions| actions.0)
}

/// The actions are not those of a workspace, so that they work in every window of the app.
pub fn init(fs: Arc<dyn Fs>, cx: &mut App) {
    cx.on_action({
        let fs = fs.clone();
        move |_: &ZoomIdeIn, cx| step_ide_zoom(fs.clone(), larger_ide_zoom, cx)
    });
    cx.on_action({
        let fs = fs.clone();
        move |_: &ZoomIdeOut, cx| step_ide_zoom(fs.clone(), smaller_ide_zoom, cx)
    });
    cx.on_action(move |_: &ResetIdeZoom, cx| {
        reset_ide_zoom(fs.clone(), cx);
        show_zoom_bubble(Zoomed::Window, cx);
    });
}

fn step_ide_zoom(fs: Arc<dyn Fs>, step: fn(u32) -> u32, cx: &mut App) {
    cx.default_global::<ZoomActions>().0 += 1;
    update_settings_file(fs, cx, move |settings, _| {
        // From what the file holds, so that a second key finds what the first one wrote.
        let percent = clamp_ide_zoom(settings.theme.ide_zoom.unwrap_or(DEFAULT_IDE_ZOOM));
        settings.theme.ide_zoom = Some(step(percent));
    });
    show_zoom_bubble(Zoomed::Window, cx);
}

pub fn reset_ide_zoom(fs: Arc<dyn Fs>, cx: &mut App) {
    cx.default_global::<ZoomActions>().0 += 1;
    update_settings_file(fs, cx, |settings, _| settings.theme.ide_zoom = None);
}

/// Shows the bubble in the active window for about a second.
pub fn show_zoom_bubble(zoomed: Zoomed, cx: &mut App) {
    let hide = Some(hide_later(cx));
    cx.set_global(ZoomBubble { zoomed, hide });
    cx.refresh_windows();
}

fn hide_later(cx: &mut App) -> Task<()> {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(SHOWN_FOR).await;
        cx.update(|cx| {
            if cx.has_global::<ZoomBubble>() {
                // This task is the one that runs, so it must not be cancelled by its drop.
                if let Some(task) = cx.remove_global::<ZoomBubble>().hide {
                    task.detach();
                }
                cx.refresh_windows();
            }
        });
    })
}

/// The bubble, for the root of a window to draw over everything else.
pub fn render_zoom_bubble(window: &Window, cx: &App) -> Option<AnyElement> {
    let zoomed = cx.try_global::<ZoomBubble>()?.zoomed;
    if !window.is_window_active() {
        return None;
    }

    let settings = ThemeSettings::get_global(cx);
    let (text, reset): (String, Option<Box<dyn Action>>) = match zoomed {
        Zoomed::Window => {
            let percent = settings.ide_zoom_percent();
            (
                format!("Zoom: {percent}%"),
                (percent != DEFAULT_IDE_ZOOM).then(|| ResetIdeZoom.boxed_clone()),
            )
        }
        Zoomed::CodeFont => {
            let size = settings.unzoomed_buffer_font_size(cx);
            (
                format!("Font size: {}", f32::from(size)),
                (size != settings.buffer_font_size_settings())
                    .then(|| ResetBufferFontSize { persist: false }.boxed_clone()),
            )
        }
    };

    let bubble = h_flex()
        .id("zoom-bubble")
        .debug_selector(|| "zoom-bubble".into())
        // The wheel that zooms goes on when the pointer is where the bubble appears.
        .block_mouse_except_scroll()
        .gap_3()
        .px_3()
        .py_2()
        .elevation_2(cx)
        .on_hover(|is_hovered, _, cx| {
            let hide = (!*is_hovered).then(|| hide_later(cx));
            if cx.has_global::<ZoomBubble>() {
                cx.global_mut::<ZoomBubble>().hide = hide;
            }
        })
        .child(Label::new(text))
        .when_some(reset, |this, reset| {
            this.child(
                div().debug_selector(|| "zoom-reset".into()).child(
                    Button::new("reset-zoom", "Reset")
                        .color(Color::Accent)
                        .on_click(move |_, window, cx| {
                            window.dispatch_action(reset.boxed_clone(), cx)
                        }),
                ),
            )
        });

    Some(
        deferred(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_start()
                .justify_center()
                .pt_20()
                .child(bubble),
        )
        .with_priority(4)
        .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use fs::FakeFs;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use project::Project;
    use serde_json::json;
    use settings::{KeymapFile, SettingsStore};
    use util::path;

    use super::*;
    use crate::MultiWorkspace;

    const SETTINGS: &str = r#"{ "ui_font_size": 15, "buffer_font_size": 13 }"#;

    fn init_test_settings(contents: &str, cx: &mut App) {
        let mut store = SettingsStore::test(cx);
        store
            .set_user_settings(contents, cx)
            .result()
            .expect("settings that can be read");
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
    }

    async fn window_with_keys(cx: &mut TestAppContext) -> (Arc<dyn Fs>, &mut VisualTestContext) {
        let fake_fs = FakeFs::new(cx.executor());
        fake_fs.insert_tree(path!("/project"), json!({})).await;
        fake_fs
            .create_dir(paths::config_dir())
            .await
            .expect("a folder for the settings");
        fake_fs
            .insert_file(paths::settings_file(), SETTINGS.as_bytes().to_vec())
            .await;
        let fs: Arc<dyn Fs> = fake_fs.clone();
        cx.update(|cx| {
            cx.set_global(db::AppDatabase::test_new());
            init_test_settings(SETTINGS, cx);
            init(fs.clone(), cx);
            cx.bind_keys(
                KeymapFile::load_asset_allow_partial_failure("keymaps/feather/jetbrains.json", cx)
                    .expect("the keymap"),
            );
        });
        let project = Project::test(fs.clone(), [path!("/project").as_ref()], cx).await;
        let (_, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        (fs, cx)
    }

    fn press(keys: &str, cx: &mut VisualTestContext) {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
    }

    fn percent(cx: &mut VisualTestContext) -> u32 {
        cx.update(|_, cx| ThemeSettings::get_global(cx).ide_zoom_percent())
    }

    #[gpui::test]
    async fn test_zoom_keys_keep_the_font_sizes_and_survive_a_restart(cx: &mut TestAppContext) {
        let (fs, cx) = window_with_keys(cx).await;

        press("alt-shift-=", cx);
        assert_eq!(percent(cx), 110);
        press("alt-shift-=", cx);
        assert_eq!(percent(cx), 125);
        press("alt-shift--", cx);
        assert_eq!(percent(cx), 110);
        press("alt-shift-=", cx);
        assert_eq!(percent(cx), 125);
        cx.update(|window, cx| {
            let settings = ThemeSettings::get_global(cx);
            assert_eq!(settings.ui_font_size(cx), px(18.75));
            assert_eq!(window.rem_size(), px(18.75));
        });

        let written = SettingsStore::load_settings(&fs)
            .await
            .expect("the settings file");
        let content: serde_json::Value =
            settings::parse_json_with_comments(&written).expect("settings");
        assert_eq!(content["ide_zoom"], json!(125));
        assert_eq!(content["ui_font_size"], json!(15));
        assert_eq!(content["buffer_font_size"], json!(13));

        // The next start reads the file again.
        cx.update(|_, cx| {
            let mut store = SettingsStore::test(cx);
            store
                .set_user_settings(&written, cx)
                .result()
                .expect("settings that can be read");
            assert_eq!(store.get::<ThemeSettings>(None).ide_zoom_percent(), 125);
        });

        press("alt-shift-0", cx);
        assert_eq!(percent(cx), 100);
    }

    #[gpui::test]
    async fn test_zoom_bubble_and_its_reset_link(cx: &mut TestAppContext) {
        let (_, cx) = window_with_keys(cx).await;
        assert!(cx.debug_bounds("zoom-bubble").is_none());

        press("alt-shift-=", cx);
        assert!(cx.debug_bounds("zoom-bubble").is_some());
        let reset = cx
            .debug_bounds("zoom-reset")
            .expect("a link at 110 percent");
        cx.simulate_click(reset.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(percent(cx), 100);
        assert!(cx.debug_bounds("zoom-bubble").is_some());
        assert!(cx.debug_bounds("zoom-reset").is_none());

        // The pointer is moved away, and the bubble goes by itself.
        cx.simulate_mouse_move(gpui::point(px(1.), px(1.)), None, Modifiers::none());
        cx.executor().advance_clock(SHOWN_FOR * 2);
        cx.run_until_parked();
        assert!(cx.debug_bounds("zoom-bubble").is_none());
    }
}
