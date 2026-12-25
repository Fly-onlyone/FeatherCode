use editor::Editor;
use gpui::{
    App, Context, Entity, IntoElement, ParentElement, Render, Styled, Subscription, WeakEntity,
    Window, div,
};
use language::LanguageName;
use settings::Settings as _;
use ui::{Button, ButtonCommon, Clickable, FluentBuilder, Tooltip};
use workspace::{HideStatusItem, StatusBarSettings, StatusItemView, Workspace, item::ItemHandle};

use crate::{LanguageSelector, Toggle};

pub struct ActiveBufferLanguage {
    active_language: Option<Option<LanguageName>>,
    workspace: WeakEntity<Workspace>,
    _observe_active_editor: Option<Subscription>,
}

impl ActiveBufferLanguage {
    pub fn new(workspace: &Workspace) -> Self {
        Self {
            active_language: None,
            workspace: workspace.weak_handle(),
            _observe_active_editor: None,
        }
    }

    fn update_language(&mut self, editor: Entity<Editor>, _: &mut Window, cx: &mut Context<Self>) {
        self.active_language = Some(None);

        let editor = editor.read(cx);
        if let Some(buffer) = editor.active_buffer(cx)
            && let Some(language) = buffer.read(cx).language()
        {
            self.active_language = Some(Some(language.name()));
        }

        cx.notify();
    }
}

impl Render for ActiveBufferLanguage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !StatusBarSettings::get_global(cx).active_language_button {
            return div().hidden();
        }

        div().when_some(self.active_language.as_ref(), |el, active_language| {
            let active_language_text = if let Some(active_language_text) = active_language {
                // Feather: the C# extension names its language "CSharp".
                match active_language_text.to_string() {
                    name if name == "CSharp" => "C#".to_string(),
                    name => name,
                }
            } else {
                // Feather: as JetBrains IDEs say it.
                "Plain Text".to_string()
            };

            el.child(
                Button::new("change-language", active_language_text.clone())
                    .label_size(ui::Metrics::get(cx).bar_label_size())
                    .tab_index(0isize)
                    .aria_label(format!("Language: {active_language_text}"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(workspace) = this.workspace.upgrade() {
                            workspace.update(cx, |workspace, cx| {
                                LanguageSelector::toggle(workspace, window, cx)
                            });
                        }
                    }))
                    .tooltip(|_window, cx| Tooltip::for_action("Select Language", &Toggle, cx)),
            )
        })
    }
}

impl StatusItemView for ActiveBufferLanguage {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Feather: also the source of a preview.
        if let Some(editor) = active_pane_item.and_then(|item| item.act_as_one_file::<Editor>(cx)) {
            self._observe_active_editor =
                Some(cx.observe_in(&editor, window, Self::update_language));
            self.update_language(editor, window, cx);
        } else {
            self.active_language = None;
            self._observe_active_editor = None;
        }

        cx.notify();
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        Some(HideStatusItem::new(|settings| {
            settings
                .status_bar
                .get_or_insert_default()
                .active_language_button = Some(false);
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, TestAppContext};
    use language::Buffer;
    use project::Project;
    use workspace::{AppState, MultiWorkspace, item::test::TestItem};

    #[gpui::test]
    async fn test_preview_shows_the_language_of_its_file(cx: &mut TestAppContext) {
        let app_state = cx.update(|cx| {
            let app_state = AppState::test(cx);
            editor::init(cx);
            app_state
        });
        let project = Project::test(app_state.fs.clone(), [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        let buffer = cx.new(|cx| Buffer::local("text", cx));
        let editor =
            cx.update(|window, cx| cx.new(|cx| Editor::for_buffer(buffer, None, window, cx)));
        let preview = cx.new(|cx| {
            let mut item = TestItem::new(cx);
            item.acts_as = Some(editor.clone().into_any());
            item
        });
        // Made in the window, so that `update_in` finds it.
        let indicator = workspace.update_in(cx, |workspace, _, cx| {
            cx.new(|_| ActiveBufferLanguage::new(workspace))
        });

        indicator.update_in(cx, |indicator, window, cx| {
            indicator.set_active_pane_item(Some(&preview), window, cx);
            assert_eq!(indicator.active_language, Some(None));
        });
    }
}
