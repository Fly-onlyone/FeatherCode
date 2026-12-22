//! Feather: what an empty editor area says about the ways to open a file.

use gpui::{Action, AnyElement, App, Context, FocusHandle, Window};
use ui::{KeyBinding, prelude::*};

use crate::Pane;

/// The names of the actions, because their crates are above this one.
const HINTS: [(&str, &str); 4] = [
    (
        "Search Everywhere",
        "feather_search::ToggleSearchEverywhere",
    ),
    ("Go to File", "file_finder::Toggle"),
    ("Recent Files", "feather_search::ToggleRecentFiles"),
    ("New File", "workspace::NewFile"),
];

/// The hints with the shortcuts that work in the pane at the moment. An action without a shortcut
/// is left out.
fn hints(
    focus_handle: &FocusHandle,
    window: &Window,
    cx: &App,
) -> Vec<(&'static str, SharedString)> {
    HINTS
        .into_iter()
        .filter_map(|(label, action_name)| {
            // An action of a crate that is not part of this program has no hint either.
            let action: Box<dyn Action> = cx.build_action(action_name, None).ok()?;
            let shortcut = KeyBinding::for_action_in(action.as_ref(), focus_handle, cx)
                .keyboard_shortcut_text(window, cx)?;
            Some((label, shortcut))
        })
        .collect()
}

pub(crate) fn render_hints(
    focus_handle: &FocusHandle,
    window: &mut Window,
    cx: &mut Context<Pane>,
) -> Option<AnyElement> {
    let hints = hints(focus_handle, window, cx);
    if hints.is_empty() {
        // Shortcuts are looked up in the frame before this one, and the first frame has none.
        let looked_again = window.use_state(cx, |_, _| false);
        if !*looked_again.read(cx) {
            looked_again.update(cx, |looked_again, _| *looked_again = true);
            // A pane that closes before the next frame must not be kept until then.
            let pane = cx.weak_entity();
            window.on_next_frame(move |_, cx| {
                pane.update(cx, |_, cx| cx.notify()).ok();
            });
        }
        return None;
    }
    Some(
        v_flex()
            .debug_selector(|| "empty-pane-hints".into())
            .gap_2()
            .children(hints.into_iter().map(|(label, shortcut)| {
                h_flex()
                    .gap_2()
                    .child(Label::new(label).color(Color::Muted))
                    .child(Label::new(shortcut).color(Color::Muted))
            }))
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Workspace;
    use fs::FakeFs;
    use gpui::{Focusable as _, TestAppContext};
    use project::Project;
    use serde_json::json;
    use settings::SettingsStore;
    use util::path;

    #[gpui::test]
    async fn test_hints_need_a_shortcut_a_project_and_an_empty_pane(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/project"), json!({ "a.txt": "" }))
            .await;
        let project = Project::test(fs, [path!("/project").as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
        cx.run_until_parked();
        assert!(cx.debug_bounds("empty-pane-hints").is_none());

        cx.update(|window, cx| {
            cx.bind_keys([gpui::KeyBinding::new("f6", crate::NewFile, Some("Pane"))]);
            window.refresh();
        });
        cx.run_until_parked();
        let shown = cx.update(|window, cx| hints(&pane.focus_handle(cx), window, cx));
        assert_eq!(shown, [("New File", SharedString::from("F6"))]);
        assert!(cx.debug_bounds("empty-pane-hints").is_some());

        pane.update_in(cx, |pane, window, cx| {
            let item = cx.new(crate::item::test::TestItem::new);
            pane.add_item(Box::new(item), true, true, None, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("empty-pane-hints").is_none());
    }
}
