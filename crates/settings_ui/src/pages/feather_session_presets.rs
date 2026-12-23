//! Feather: the presets for new agent sessions, `agent.session_presets`, with a form for each.

use editor::Editor;
use feather_terminal_agents::TerminalAgent;
use gpui::{AnyElement, Entity, Focusable as _, ReadGlobal as _, ScrollHandle, SharedString};
use settings::{AgentSessionPresetContent, SettingsFile, SettingsStore};
use ui::{ContextMenu, Divider, DropdownMenu, IconPosition, Tooltip, field_shape, prelude::*};
use ui_input::InputField;
use util::ResultExt as _;

use crate::{SettingsUiFile, SettingsWindow, update_settings_file};

/// The name of the built-in agent in presets, as `feather_sessions` reads it.
const BUILT_IN_AGENT: &str = "Feather Agent";
const JSON_PATH: &str = "agent.session_presets";

/// An agent that a preset can start.
#[derive(Clone, Debug, PartialEq, Eq)]
struct AgentChoice {
    id: String,
    in_terminal: bool,
    name: SharedString,
}

pub(crate) fn render_session_presets_page(
    settings_window: &SettingsWindow,
    scroll_handle: &ScrollHandle,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let agents = agent_choices(settings_window, cx);
    let page = window.use_keyed_state("feather-session-presets", cx, |_, cx| {
        SessionPresetsPage::new(cx)
    });
    page.update(cx, |page, _| page.agents = agents);
    v_flex()
        .id("session-presets-page")
        .size_full()
        .pt_2p5()
        .px_8()
        .pb_16()
        .track_scroll(scroll_handle)
        .overflow_y_scroll()
        .child(page)
        .into_any_element()
}

/// The agents of the project whose window opened the settings, and those for the terminal.
fn agent_choices(settings_window: &SettingsWindow, cx: &App) -> Vec<AgentChoice> {
    let mut agents = settings_window
        .active_project(cx)
        .map(|project| {
            let store = project.read(cx).agent_server_store().read(cx);
            store
                .external_agents()
                .map(|id| AgentChoice {
                    id: id.0.to_string(),
                    in_terminal: false,
                    name: store.agent_display_name(id).unwrap_or_else(|| id.0.clone()),
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    agents.extend(TerminalAgent::all().iter().map(|agent| AgentChoice {
        id: agent.id.to_string(),
        in_terminal: true,
        name: agent.name_in_terminal().into(),
    }));
    agents.sort_by_key(|agent| agent.name.to_lowercase());
    agents.insert(
        0,
        AgentChoice {
            id: BUILT_IN_AGENT.to_string(),
            in_terminal: false,
            name: BUILT_IN_AGENT.into(),
        },
    );
    agents
}

fn user_presets(cx: &App) -> Vec<AgentSessionPresetContent> {
    SettingsStore::global(cx)
        .get_content_for_file(SettingsFile::User)
        .and_then(|content| content.agent.as_ref()?.session_presets.clone())
        .unwrap_or_default()
}

/// The text of the form, without its fields.
#[derive(Clone, Debug, Default)]
struct FormValues {
    name: String,
    agent: String,
    in_terminal: bool,
    model: String,
    effort: String,
    mode: String,
    text: String,
}

/// The preset, or what is wrong with it. `original_name` is that of the preset being edited.
fn preset_from_values(
    values: FormValues,
    original_name: Option<&str>,
    presets: &[AgentSessionPresetContent],
) -> Result<AgentSessionPresetContent, &'static str> {
    let name = values.name.trim().to_string();
    if name.is_empty() {
        return Err("Give the preset a name.");
    }
    if original_name != Some(name.as_str()) && presets.iter().any(|preset| preset.name == name) {
        return Err("There is a preset with this name already.");
    }
    let chosen = |value: String| {
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_string())
    };
    Ok(AgentSessionPresetContent {
        name,
        agent: values.agent,
        in_terminal: values.in_terminal.then_some(true),
        model: chosen(values.model),
        effort: chosen(values.effort),
        mode: chosen(values.mode),
        text: (!values.text.trim().is_empty()).then_some(values.text),
    })
}

/// Puts the preset at the place of the one it replaces, or at the end.
fn store_preset(
    presets: &mut Vec<AgentSessionPresetContent>,
    original_name: Option<&str>,
    preset: AgentSessionPresetContent,
) {
    let place = original_name
        .and_then(|original| presets.iter_mut().find(|preset| preset.name == original));
    match place {
        Some(place) => *place = preset,
        None => presets.push(preset),
    }
}

fn change_presets(
    change: impl FnOnce(&mut Vec<AgentSessionPresetContent>) + Send + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    update_settings_file(
        SettingsUiFile::User,
        Some(JSON_PATH),
        window,
        cx,
        move |settings, _| {
            let agent = settings.agent.get_or_insert_default();
            change(agent.session_presets.get_or_insert_default());
        },
    )
    .log_err();
}

struct PresetForm {
    /// `None` for a new preset.
    original_name: Option<String>,
    agent: String,
    in_terminal: bool,
    name: Entity<InputField>,
    model: Entity<InputField>,
    effort: Entity<InputField>,
    mode: Entity<InputField>,
    text: Entity<Editor>,
    error: Option<SharedString>,
}

struct SessionPresetsPage {
    agents: Vec<AgentChoice>,
    form: Option<PresetForm>,
}

impl SessionPresetsPage {
    fn new(cx: &mut Context<Self>) -> Self {
        cx.observe_global::<SettingsStore>(|_, cx| cx.notify())
            .detach();
        Self {
            agents: Vec::new(),
            form: None,
        }
    }

    fn open_form(
        &mut self,
        preset: Option<AgentSessionPresetContent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let original_name = preset.as_ref().map(|preset| preset.name.clone());
        let preset = preset.unwrap_or_else(|| AgentSessionPresetContent {
            agent: BUILT_IN_AGENT.to_string(),
            ..AgentSessionPresetContent::default()
        });
        let mut field = |label: &'static str, placeholder: &str, value: Option<String>| {
            cx.new(|cx| {
                let field = InputField::new(window, cx, placeholder)
                    .label(label)
                    .tab_index(0);
                field.set_text(&value.unwrap_or_default(), window, cx);
                field
            })
        };
        let name = field("Name", "Plan first", Some(preset.name));
        let model = field("Model", "The one that the agent chooses", preset.model);
        let effort = field("Effort", "The one that the agent chooses", preset.effort);
        let mode = field("Mode", "The one that the agent chooses", preset.mode);
        let text = cx.new(|cx| {
            let mut editor = Editor::auto_height(3, 10, window, cx);
            editor.set_placeholder_text("A new session begins with this text", window, cx);
            editor.set_text(preset.text.unwrap_or_default(), window, cx);
            editor
        });
        window.focus(&name.focus_handle(cx), cx);
        self.form = Some(PresetForm {
            original_name,
            agent: preset.agent,
            in_terminal: preset.in_terminal.unwrap_or_default(),
            name,
            model,
            effort,
            mode,
            text,
            error: None,
        });
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let presets = user_presets(cx);
        let Some(form) = &mut self.form else {
            return;
        };
        let values = FormValues {
            name: form.name.read(cx).text(cx),
            agent: form.agent.clone(),
            in_terminal: form.in_terminal,
            model: form.model.read(cx).text(cx),
            effort: form.effort.read(cx).text(cx),
            mode: form.mode.read(cx).text(cx),
            text: form.text.read(cx).text(cx),
        };
        match preset_from_values(values, form.original_name.as_deref(), &presets) {
            Ok(preset) => {
                let original_name = form.original_name.take();
                self.form = None;
                change_presets(
                    move |presets| store_preset(presets, original_name.as_deref(), preset),
                    window,
                    cx,
                );
            }
            Err(problem) => form.error = Some(problem.into()),
        }
        cx.notify();
    }

    fn agent_name(&self, agent: &str, in_terminal: bool) -> SharedString {
        self.agents
            .iter()
            .find(|choice| choice.id == agent && choice.in_terminal == in_terminal)
            .map(|choice| choice.name.clone())
            .unwrap_or_else(|| {
                if in_terminal {
                    format!("{agent} in Terminal").into()
                } else {
                    agent.to_string().into()
                }
            })
    }

    fn render_preset(
        &self,
        index: usize,
        preset: AgentSessionPresetContent,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let agent = self.agent_name(&preset.agent, preset.in_terminal.unwrap_or_default());
        let choices = [
            ("model", &preset.model),
            ("effort", &preset.effort),
            ("mode", &preset.mode),
        ]
        .into_iter()
        .filter_map(|(kind, value)| Some(format!("{kind} {}", value.as_ref()?)));
        let description = std::iter::once(agent.to_string())
            .chain(choices)
            .collect::<Vec<_>>()
            .join(" · ");
        let name = preset.name.clone();
        h_flex()
            .w_full()
            .py_1()
            .gap_2()
            .justify_between()
            .child(
                v_flex()
                    .min_w_0()
                    .child(Label::new(name.clone()).truncate())
                    .child(
                        Label::new(description)
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_1()
                    .child(
                        IconButton::new(("edit-session-preset", index), IconName::Pencil)
                            .icon_color(Color::Muted)
                            .icon_size(IconSize::Small)
                            .tab_index(0isize)
                            .aria_label(format!("Edit {name}"))
                            .tooltip(Tooltip::text("Edit"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_form(Some(preset.clone()), window, cx);
                            })),
                    )
                    .child(
                        IconButton::new(("remove-session-preset", index), IconName::Trash)
                            .icon_color(Color::Muted)
                            .icon_size(IconSize::Small)
                            .tab_index(0isize)
                            .aria_label(format!("Remove {name}"))
                            .tooltip(Tooltip::text("Remove"))
                            .on_click(cx.listener(move |_, _, window, cx| {
                                let name = name.clone();
                                change_presets(
                                    move |presets| presets.retain(|preset| preset.name != name),
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
    }

    fn render_agent(
        &self,
        form: &PresetForm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let agents = self.agents.clone();
        let current = (form.agent.clone(), form.in_terminal);
        let this = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for choice in agents {
                let this = this.clone();
                let is_current = choice.id == current.0 && choice.in_terminal == current.1;
                menu = menu.toggleable_entry(
                    choice.name,
                    is_current,
                    IconPosition::Start,
                    None,
                    move |_, cx| {
                        this.update(cx, |this, cx| {
                            if let Some(form) = &mut this.form {
                                form.agent = choice.id.clone();
                                form.in_terminal = choice.in_terminal;
                            }
                            cx.notify();
                        })
                        .log_err();
                    },
                );
            }
            menu
        });
        v_flex()
            .gap_1()
            .child(Label::new("Agent").size(LabelSize::Small))
            .child(
                DropdownMenu::new(
                    "session-preset-agent",
                    self.agent_name(&form.agent, form.in_terminal),
                    menu,
                )
                .tab_index(0),
            )
    }

    fn render_form(
        &self,
        form: &PresetForm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let is_text_focused = form.text.focus_handle(cx).is_focused(window);
        v_flex()
            .w_full()
            .gap_3()
            .child(form.name.clone())
            .child(self.render_agent(form, window, cx))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(div().flex_1().child(form.model.clone()))
                    .child(div().flex_1().child(form.effort.clone()))
                    .child(div().flex_1().child(form.mode.clone())),
            )
            .child(
                Label::new(
                    "Model, effort and mode have the names that the agent uses. A mode can be a \
                     permission to work without questions.",
                )
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(Label::new("Text").size(LabelSize::Small))
                    .child(
                        field_shape(h_flex(), is_text_focused, cx)
                            .w_full()
                            .p_2()
                            .child(div().flex_1().min_w_0().child(form.text.clone())),
                    ),
            )
            .children(
                form.error
                    .clone()
                    .map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("cancel-session-preset", "Cancel")
                            .tab_index(0_isize)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.form = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("save-session-preset", "Save")
                            .style(ButtonStyle::Filled)
                            .tab_index(0_isize)
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    ),
            )
    }
}

impl Render for SessionPresetsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = v_flex()
            .w_full()
            .gap_3()
            .child(Label::new("Session Presets"))
            .child(
                Label::new("Ready-made choices for new agent sessions. New Session lists them.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            );
        if let Some(form) = &self.form {
            return page.child(self.render_form(form, window, cx));
        }
        let mut rows = Vec::new();
        for (index, preset) in user_presets(cx).into_iter().enumerate() {
            if index > 0 {
                rows.push(Divider::horizontal().into_any_element());
            }
            rows.push(self.render_preset(index, preset, cx).into_any_element());
        }
        if rows.is_empty() {
            rows.push(
                Label::new("There are no presets yet.")
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .into_any_element(),
            );
        }
        page.children(rows).child(
            h_flex().child(
                Button::new("add-session-preset", "Add Preset")
                    .style(ButtonStyle::Outlined)
                    .tab_index(0_isize)
                    .start_icon(
                        Icon::new(IconName::Plus)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.open_form(None, window, cx))),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preset(name: &str) -> AgentSessionPresetContent {
        AgentSessionPresetContent {
            name: name.into(),
            agent: "claude".into(),
            ..AgentSessionPresetContent::default()
        }
    }

    #[test]
    fn test_a_form_becomes_a_preset() {
        let values = FormValues {
            name: " Plan ".into(),
            agent: "claude".into(),
            in_terminal: true,
            mode: " plan ".into(),
            text: "Look first.\n".into(),
            ..FormValues::default()
        };
        assert_eq!(
            preset_from_values(values, None, &[]),
            Ok(AgentSessionPresetContent {
                name: "Plan".into(),
                agent: "claude".into(),
                in_terminal: Some(true),
                model: None,
                effort: None,
                mode: Some("plan".into()),
                text: Some("Look first.\n".into()),
            })
        );
    }

    #[test]
    fn test_each_preset_has_a_name_of_its_own() {
        let presets = [preset("Plan"), preset("Fast")];
        let named = |name: &str| FormValues {
            name: name.into(),
            ..FormValues::default()
        };
        assert!(preset_from_values(named("  "), None, &presets).is_err());
        assert!(preset_from_values(named("Fast"), None, &presets).is_err());
        assert!(preset_from_values(named("Fast"), Some("Plan"), &presets).is_err());
        assert!(preset_from_values(named("Plan"), Some("Plan"), &presets).is_ok());
    }

    #[test]
    fn test_a_renamed_preset_keeps_its_place() {
        let mut presets = vec![preset("Plan"), preset("Fast")];
        store_preset(&mut presets, Some("Plan"), preset("Plan first"));
        store_preset(&mut presets, None, preset("New"));
        let names = presets.iter().map(|preset| preset.name.as_str());
        assert_eq!(names.collect::<Vec<_>>(), ["Plan first", "Fast", "New"]);
    }
}
