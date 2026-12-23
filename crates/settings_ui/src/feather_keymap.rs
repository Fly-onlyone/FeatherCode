//! Feather: puts the Keymap page of `keymap_editor` into the dialog, so that its writes are taken
//! back by Cancel like those of every other page.

use std::{path::PathBuf, rc::Rc};

use gpui::AnyElement;
use keymap_editor::{ChangeFile, FileChange, KeymapPage};
use ui::prelude::*;
use util::ResultExt as _;
use workspace::AppState;

use crate::{SettingsWindow, feather_pages::change_file};

pub(crate) fn render(
    settings_window: &SettingsWindow,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let writes = settings_window.dialog.writes.clone();
    let parent = cx.entity().downgrade();
    // A new one after Reset, which puts files back.
    let key = ("feather-keymap", settings_window.dialog.generation);
    window
        .use_keyed_state(key, cx, move |window, cx| {
            let change: ChangeFile =
                Rc::new(move |path: PathBuf, change: FileChange, cx: &mut App| {
                    change_file(writes.clone(), path, change, cx)
                });
            let on_change = Rc::new(move |cx: &mut App| {
                parent.update(cx, |_, cx| cx.notify()).log_err();
            });
            let fs = AppState::global(cx).fs.clone();
            KeymapPage::new(fs, change, on_change, window, cx)
        })
        .into_any_element()
}
