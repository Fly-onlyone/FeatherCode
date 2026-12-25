use std::num::NonZeroU32;

use editor::Editor;
use gpui::{Entity, Subscription, WeakEntity};
use language::language_settings::LanguageSettings;
use settings::SettingsStore;
use ui::{Tooltip, prelude::*};
use workspace::{HideStatusItem, StatusItemView, item::ItemHandle};

/// The status bar item that says what one level of indentation is in the active buffer.
pub struct IndentIndicator {
    active_editor: Option<WeakEntity<Editor>>,
    _observe_active_editor: Option<Subscription>,
    _observe_settings: Subscription,
}

fn indent_text(hard_tabs: bool, tab_size: NonZeroU32) -> SharedString {
    if hard_tabs {
        "Tab".into()
    } else if tab_size.get() == 1 {
        "1 space".into()
    } else {
        format!("{tab_size} spaces").into()
    }
}

impl IndentIndicator {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            active_editor: None,
            _observe_active_editor: None,
            _observe_settings: cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
        }
    }

    fn update(&mut self, _: Entity<Editor>, _: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
    }
}

impl Render for IndentIndicator {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let text = self
            .active_editor
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .and_then(|editor| editor.read(cx).active_buffer(cx))
            .map(|buffer| {
                let settings = LanguageSettings::for_buffer(buffer.read(cx), cx);
                indent_text(settings.hard_tabs, settings.tab_size)
            });

        div().when_some(text, |this, text| {
            this.child(
                div()
                    .id("indent-indicator")
                    .px_1()
                    .child(Label::new(text).size(ui::Metrics::get(cx).bar_label_size()))
                    .tooltip(Tooltip::text("Indentation")),
            )
        })
    }
}

impl StatusItemView for IndentIndicator {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Also the source of a preview.
        if let Some(editor) = active_pane_item.and_then(|item| item.act_as_one_file::<Editor>(cx)) {
            self._observe_active_editor = Some(cx.observe_in(&editor, window, Self::update));
            self.active_editor = Some(editor.downgrade());
        } else {
            self._observe_active_editor = None;
            self.active_editor = None;
        }
        cx.notify();
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use language::Buffer;
    use project::Project;
    use workspace::{AppState, MultiWorkspace, item::test::TestItem};

    #[gpui::test]
    fn test_indent_text(_cx: &mut TestAppContext) {
        let two = NonZeroU32::new(2).unwrap();
        let four = NonZeroU32::new(4).unwrap();

        assert_eq!(indent_text(false, four), "4 spaces");
        assert_eq!(indent_text(false, two), "2 spaces");
        assert_eq!(indent_text(false, NonZeroU32::MIN), "1 space");
        assert_eq!(indent_text(true, four), "Tab");
    }

    #[gpui::test]
    async fn test_preview_shows_the_indentation_of_its_file(cx: &mut TestAppContext) {
        let app_state = cx.update(|cx| {
            let app_state = AppState::test(cx);
            editor::init(cx);
            app_state
        });
        let project = Project::test(app_state.fs.clone(), [], cx).await;
        let (_multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let buffer = cx.new(|cx| Buffer::local("text", cx));
        let editor =
            cx.update(|window, cx| cx.new(|cx| Editor::for_buffer(buffer, None, window, cx)));
        let preview = cx.new(|cx| {
            let mut item = TestItem::new(cx);
            item.acts_as = Some(editor.clone().into_any());
            item
        });
        let indicator = cx.new(IndentIndicator::new);

        indicator.update_in(cx, |indicator, window, cx| {
            indicator.set_active_pane_item(Some(&preview), window, cx);
            let shown = indicator
                .active_editor
                .as_ref()
                .and_then(WeakEntity::upgrade);
            assert_eq!(shown, Some(editor.clone()));
        });
    }
}
