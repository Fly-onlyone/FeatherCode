//! Feather: Editor > Live Templates, over the snippet files of the user and the templates that
//! come with the program. An edit of a bundled template is kept as a template of the user, which
//! stands in its place; removing it brings the bundled one back.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use anyhow::{Context as _, Result};
use editor::{Editor, EditorEvent, actions::Cancel as EditorCancel};
use fs::Fs;
use futures::StreamExt as _;
use gpui::{AnyElement, Entity, Focusable as _, ReadGlobal as _, Subscription, Task, WeakEntity};
use serde_json::{Value, json};
use settings::{Settings as _, SettingsStore};
use snippet_provider::feather_bundled::{
    BUNDLED_GROUPS, LiveTemplateSettings, bundled_templates, template_id,
};
use ui::{ContextMenu, DropdownMenu, prelude::*};
use ui_input::{ErasedEditorEvent, InputField};
use util::ResultExt as _;
use workspace::AppState;

use crate::{
    SettingField, SettingItem, SettingsPage, SettingsPageItem, SettingsWindow, USER,
    feather_pages::{FileChange, change_file},
    settings_dialog::SettingsWrites,
};

const PAGE_TITLE: &str = "Live Templates";

/// The snippet file that holds the templates of all languages.
const ALL_LANGUAGES_FILE: &str = "snippets";

pub(crate) fn page() -> SettingsPage {
    SettingsPage {
        title: PAGE_TITLE,
        items: Box::new([
            SettingsPageItem::SectionHeader(PAGE_TITLE),
            SettingsPageItem::SettingItem(SettingItem {
                title: "Bundled Templates",
                description: "Offer the templates that come with Feather: loops, main, test, print and the like.",
                field: Box::new(SettingField {
                    organization_override: None,
                    json_path: Some("live_templates.bundled"),
                    pick: |content| content.live_templates.as_ref()?.bundled.as_ref(),
                    write: |content, value, _| {
                        content.live_templates.get_or_insert_default().bundled = value;
                    },
                }),
                metadata: None,
                files: USER,
            }),
            SettingsPageItem::SettingItem(SettingItem {
                title: "Postfix Completion",
                description: "Offer .if, .for, .let, .not and the like after an expression, and expand them with Tab.",
                field: Box::new(SettingField {
                    organization_override: None,
                    json_path: Some("live_templates.postfix_completion"),
                    pick: |content| content.live_templates.as_ref()?.postfix_completion.as_ref(),
                    write: |content, value, _| {
                        content
                            .live_templates
                            .get_or_insert_default()
                            .postfix_completion = value;
                    },
                }),
                metadata: None,
                files: USER,
            }),
        ]),
    }
}

pub(crate) fn render(
    settings_window: &SettingsWindow,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let writes = settings_window.dialog.writes.clone();
    let parent = cx.entity().downgrade();
    // A new one after Reset, which puts files back.
    let key = ("feather-live-templates", settings_window.dialog.generation);
    window
        .use_keyed_state(key, cx, move |window, cx| {
            LiveTemplatesView::new(writes, parent, window, cx)
        })
        .into_any_element()
}

#[derive(Clone, Debug, PartialEq, Default)]
struct Fields {
    abbreviation: String,
    description: String,
    body: String,
}

#[derive(Clone, Debug, PartialEq)]
struct OwnTemplate {
    /// The key of the entry in its file.
    name: String,
    fields: Fields,
}

#[derive(Clone, Debug, PartialEq)]
enum Selected {
    Own {
        file: String,
        name: String,
    },
    Bundled {
        group: &'static str,
        abbreviation: String,
    },
}

fn template_file(stem: &str) -> PathBuf {
    paths::snippets_dir().join(format!("{stem}.json"))
}

/// The templates of one snippet file.
fn parse_templates(text: &str) -> Result<Vec<OwnTemplate>> {
    fn lines(value: Option<&Value>) -> String {
        match value {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Array(lines)) => lines
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        }
    }
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let value: Value = settings::parse_json_with_comments(text)?;
    let entries = value.as_object().context("not an object of templates")?;
    let mut templates: Vec<OwnTemplate> = entries
        .iter()
        .map(|(name, entry)| {
            let abbreviation = match entry.get("prefix") {
                Some(Value::String(prefix)) => prefix.clone(),
                Some(Value::Array(prefixes)) => prefixes
                    .first()
                    .and_then(Value::as_str)
                    .unwrap_or(name)
                    .to_string(),
                _ => name.clone(),
            };
            OwnTemplate {
                name: name.clone(),
                fields: Fields {
                    abbreviation,
                    description: lines(entry.get("description")),
                    body: lines(entry.get("body")),
                },
            }
        })
        .collect();
    templates.sort_by(|first, second| first.fields.abbreviation.cmp(&second.fields.abbreviation));
    Ok(templates)
}

/// The text of a snippet file with the template `name` as `fields` say. Comments and the other
/// templates stay. A file that cannot be read is not written over.
fn with_template(previous: Option<String>, name: &str, fields: &Fields) -> Result<String> {
    let mut text = previous
        .filter(|text| !text.trim().is_empty())
        .unwrap_or_else(|| "{\n}\n".to_string());
    let parsed: Value = settings::parse_json_with_comments(&text)
        .context("the snippet file has a mistake and is left as it is")?;
    let tab_size = settings::infer_json_indent_size(&text).max(2);
    let body = json!(fields.body.split('\n').collect::<Vec<_>>());
    let description = (!fields.description.is_empty()).then(|| json!(fields.description));

    let mut set = |key: &[&str], value: Option<&Value>| {
        let (range, replacement) =
            settings::replace_value_in_json_text(&text, key, tab_size, value, None);
        text.replace_range(range, &replacement);
    };
    match parsed.get(name) {
        Some(entry) => {
            set(&[name, "prefix"], Some(&json!(fields.abbreviation)));
            set(&[name, "body"], Some(&body));
            // Removing a key that is not there would write `null`.
            if description.is_some() || entry.get("description").is_some() {
                set(&[name, "description"], description.as_ref());
            }
        }
        None => {
            let mut entry = serde_json::Map::new();
            entry.insert("prefix".into(), json!(fields.abbreviation));
            entry.insert("body".into(), body);
            if let Some(description) = description {
                entry.insert("description".into(), description);
            }
            set(&[name], Some(&Value::Object(entry)));
        }
    }
    Ok(text)
}

fn without_template(previous: Option<String>, name: &str) -> Result<Option<String>> {
    let Some(mut text) = previous else {
        return Ok(None);
    };
    let parsed: Value = settings::parse_json_with_comments(&text)
        .context("the snippet file has a mistake and is left as it is")?;
    if parsed.get(name).is_some() {
        let tab_size = settings::infer_json_indent_size(&text);
        let (range, replacement) =
            settings::replace_value_in_json_text(&text, &[name], tab_size, None, None);
        text.replace_range(range, &replacement);
    }
    Ok(Some(text))
}

fn free_name(templates: &[OwnTemplate], wanted: &str) -> String {
    let mut name = wanted.to_string();
    let mut number = 1;
    while templates.iter().any(|template| template.name == name) {
        number += 1;
        name = format!("{wanted} {number}");
    }
    name
}

struct LiveTemplatesView {
    fs: Arc<dyn Fs>,
    writes: SettingsWrites,
    parent: WeakEntity<SettingsWindow>,
    /// The templates of the user by the stem of their file.
    own: BTreeMap<String, Vec<OwnTemplate>>,
    /// The stem of each language, with the name to show for it.
    languages: Vec<(String, SharedString)>,
    selected: Option<Selected>,
    /// What the fields held when they were filled or last written.
    loaded: Fields,
    abbreviation_field: Entity<InputField>,
    description_field: Entity<InputField>,
    body_editor: Entity<Editor>,
    error: Option<SharedString>,
    load: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl LiveTemplatesView {
    fn new(
        writes: SettingsWrites,
        parent: WeakEntity<SettingsWindow>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let app_state = AppState::global(cx);
        let fs = app_state.fs.clone();
        let mut languages: Vec<(String, SharedString)> = app_state
            .languages
            .language_names()
            .into_iter()
            .filter(|name| name.as_ref() != "Zed Keybind Context")
            .map(|name| (name.snippet_scope_id(), SharedString::from(name)))
            .collect();
        languages.sort_by(|first, second| first.1.cmp(&second.1));
        languages.insert(0, (ALL_LANGUAGES_FILE.into(), "All Languages".into()));

        let abbreviation_field = cx.new(|cx| {
            InputField::new(window, cx, "Abbreviation")
                .label("Abbreviation")
                .tab_index(0)
        });
        let description_field = cx.new(|cx| {
            InputField::new(window, cx, "Description")
                .label("Description")
                .tab_index(0)
        });
        let body_editor = cx.new(|cx| {
            let mut editor = Editor::auto_height(6, 16, window, cx);
            editor.set_placeholder_text("Template text", window, cx);
            editor
        });

        let mut subscriptions = vec![
            cx.subscribe(&body_editor, |this, _, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    this.edited(cx);
                }
            }),
            cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
        ];
        for field in [&abbreviation_field, &description_field] {
            let view = cx.weak_entity();
            let input = field.read(cx).editor().clone();
            subscriptions.push(input.subscribe(
                Box::new(move |event, _, cx| {
                    if event == ErasedEditorEvent::BufferEdited {
                        view.update(cx, |this, cx| this.edited(cx)).log_err();
                    }
                }),
                window,
                cx,
            ));
        }

        let mut this = Self {
            fs,
            writes,
            parent,
            own: BTreeMap::new(),
            languages,
            selected: None,
            loaded: Fields::default(),
            abbreviation_field,
            description_field,
            body_editor,
            error: None,
            load: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.reload(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let fs = self.fs.clone();
        self.load = cx.spawn(async move |this, cx| {
            let mut own = BTreeMap::new();
            let mut problems = Vec::new();
            if let Ok(mut entries) = fs.read_dir(paths::snippets_dir()).await {
                while let Some(entry) = entries.next().await {
                    let Some(path) = entry.log_err() else {
                        continue;
                    };
                    if path.extension().is_none_or(|extension| extension != "json") {
                        continue;
                    }
                    let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                        continue;
                    };
                    match fs.load(&path).await.and_then(|text| parse_templates(&text)) {
                        Ok(templates) => {
                            own.insert(stem.to_string(), templates);
                        }
                        Err(error) => problems
                            .push(format!("{} could not be read: {error:#}", path.display())),
                    }
                }
            }
            this.update(cx, |this, cx| {
                this.own = own;
                if !problems.is_empty() {
                    this.error = Some(problems.join("\n").into());
                }
                cx.notify();
            })
            .log_err();
        });
    }

    fn fields(&self, cx: &App) -> Fields {
        Fields {
            abbreviation: self.abbreviation_field.read(cx).text(cx).trim().to_string(),
            description: self.description_field.read(cx).text(cx),
            body: self.body_editor.read(cx).text(cx),
        }
    }

    fn select(&mut self, selected: Selected, window: &mut Window, cx: &mut Context<Self>) {
        let fields = match &selected {
            Selected::Own { file, name } => self
                .own
                .get(file)
                .and_then(|templates| templates.iter().find(|template| template.name == *name))
                .map(|template| template.fields.clone()),
            Selected::Bundled {
                group,
                abbreviation,
            } => bundled_templates(group)
                .into_iter()
                .find(|template| template.prefix.contains(abbreviation))
                .map(|template| Fields {
                    abbreviation: abbreviation.clone(),
                    description: template.description.unwrap_or_default(),
                    body: template.body,
                }),
        };
        let fields = fields.unwrap_or_default();
        self.selected = Some(selected);
        self.loaded = fields.clone();
        self.error = None;
        for (field, value) in [
            (&self.abbreviation_field, &fields.abbreviation),
            (&self.description_field, &fields.description),
        ] {
            field.read(cx).editor().clone().set_text(value, window, cx);
        }
        self.body_editor.update(cx, |editor, cx| {
            editor.set_text(fields.body.clone(), window, cx)
        });
        cx.notify();
    }

    /// Every change is written at once, as everywhere in the dialog.
    fn edited(&mut self, cx: &mut Context<Self>) {
        let fields = self.fields(cx);
        if fields == self.loaded {
            return;
        }
        let Some(selected) = self.selected.clone() else {
            return;
        };
        if fields.abbreviation.is_empty() {
            self.error = Some("A template needs an abbreviation.".into());
            cx.notify();
            return;
        }
        self.error = None;
        self.loaded = fields.clone();
        let (file, name) = match selected {
            Selected::Own { file, name } => (file, name),
            Selected::Bundled {
                group,
                abbreviation,
            } => {
                let templates = self.own.get(group).map_or(&[][..], Vec::as_slice);
                (group.to_string(), free_name(templates, &abbreviation))
            }
        };
        self.selected = Some(Selected::Own {
            file: file.clone(),
            name: name.clone(),
        });
        let templates = self.own.entry(file.clone()).or_default();
        match templates.iter_mut().find(|template| template.name == name) {
            Some(template) => template.fields = fields.clone(),
            None => templates.push(OwnTemplate {
                name: name.clone(),
                fields: fields.clone(),
            }),
        }
        self.write(
            &file,
            Box::new(move |previous| with_template(previous, &name, &fields).map(Some)),
            cx,
        );
    }

    fn write(&mut self, stem: &str, change: FileChange, cx: &mut Context<Self>) {
        let written = change_file(self.writes.clone(), template_file(stem), change, cx);
        let parent = self.parent.clone();
        cx.spawn(async move |this, cx| {
            let result = written.await;
            this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.error = Some(format!("Could not save the template: {error:#}").into());
                    this.reload(cx);
                }
                cx.notify();
            })
            .log_err();
            parent.update(cx, |_, cx| cx.notify()).log_err();
        })
        .detach();
        cx.notify();
    }

    fn add(&mut self, stem: String, window: &mut Window, cx: &mut Context<Self>) {
        let templates = self.own.entry(stem.clone()).or_default();
        let name = free_name(templates, "template");
        let fields = Fields {
            abbreviation: name.replace(' ', ""),
            description: String::new(),
            body: "$0".into(),
        };
        templates.push(OwnTemplate {
            name: name.clone(),
            fields: fields.clone(),
        });
        self.write(
            &stem,
            Box::new({
                let name = name.clone();
                move |previous| with_template(previous, &name, &fields).map(Some)
            }),
            cx,
        );
        self.select(Selected::Own { file: stem, name }, window, cx);
        window.focus(&self.abbreviation_field.focus_handle(cx), cx);
    }

    fn remove(&mut self, file: String, name: String, cx: &mut Context<Self>) {
        if let Some(templates) = self.own.get_mut(&file) {
            templates.retain(|template| template.name != name);
        }
        self.selected = None;
        self.write(
            &file,
            Box::new(move |previous| without_template(previous, &name)),
            cx,
        );
    }

    fn set_disabled(&self, id: String, disabled: bool, cx: &App) {
        SettingsStore::global(cx).update_settings_file(self.fs.clone(), move |content, _| {
            let list = content
                .live_templates
                .get_or_insert_default()
                .disabled
                .get_or_insert_default();
            list.retain(|entry| *entry != id);
            if disabled {
                list.push(id);
            }
        });
    }

    fn title(&self, stem: &str) -> SharedString {
        self.languages
            .iter()
            .find(|(language, _)| language == stem)
            .map_or_else(
                || SharedString::from(stem.to_string()),
                |(_, title)| title.clone(),
            )
    }

    fn render_row(
        &self,
        id: SharedString,
        abbreviation: &str,
        note: SharedString,
        selected: Selected,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_selected = self.selected.as_ref() == Some(&selected);
        h_flex()
            .gap_2()
            .child(
                Button::new(id, abbreviation.to_string())
                    .style(ButtonStyle::Subtle)
                    .tab_index(0_isize)
                    .toggle_state(is_selected)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select(selected.clone(), window, cx)
                    })),
            )
            .child(
                Label::new(note)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .truncate(),
            )
            .into_any_element()
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let settings = LiveTemplateSettings::get_global(cx).clone();
        let mut stems: Vec<String> = self
            .own
            .iter()
            .filter(|(_, templates)| !templates.is_empty())
            .map(|(stem, _)| stem.clone())
            .collect();
        stems.extend(BUNDLED_GROUPS.iter().map(|(group, _)| group.to_string()));
        stems.sort_by_key(|stem| self.title(stem));
        stems.dedup();

        let mut list = v_flex().w(rems(20.)).flex_none().gap_3();
        for stem in stems {
            let mut group = v_flex()
                .gap_0p5()
                .child(Label::new(self.title(&stem)).color(Color::Muted));
            let own = self.own.get(&stem).map_or(&[][..], Vec::as_slice);
            for template in own {
                group = group.child(self.render_row(
                    SharedString::from(format!("own-{stem}-{}", template.name)),
                    &template.fields.abbreviation,
                    template.fields.description.clone().into(),
                    Selected::Own {
                        file: stem.clone(),
                        name: template.name.clone(),
                    },
                    cx,
                ));
            }
            if let Some((group_name, _)) = BUNDLED_GROUPS.iter().find(|(name, _)| *name == stem) {
                for template in bundled_templates(group_name) {
                    let Some(abbreviation) = template.prefix.first() else {
                        continue;
                    };
                    // The one of the user stands in its place.
                    if own
                        .iter()
                        .any(|own| own.fields.abbreviation == *abbreviation)
                    {
                        continue;
                    }
                    let off = !settings.bundled
                        || settings
                            .disabled
                            .contains(&template_id(group_name, abbreviation));
                    let description = template.description.unwrap_or_default();
                    let note = if off {
                        format!("{description} (off)")
                    } else {
                        description
                    };
                    group = group.child(self.render_row(
                        SharedString::from(format!("bundled-{stem}-{abbreviation}")),
                        abbreviation,
                        note.into(),
                        Selected::Bundled {
                            group: group_name,
                            abbreviation: abbreviation.clone(),
                        },
                        cx,
                    ));
                }
            }
            list = list.child(group);
        }
        list.into_any_element()
    }

    fn render_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(selected) = self.selected.clone() else {
            return Label::new("Select a template, or add one.")
                .color(Color::Muted)
                .into_any_element();
        };
        let action = match selected {
            Selected::Own { file, name } => Button::new("live-template-remove", "Remove")
                .style(ButtonStyle::Outlined)
                .tab_index(0_isize)
                .on_click(
                    cx.listener(move |this, _, _, cx| this.remove(file.clone(), name.clone(), cx)),
                )
                .into_any_element(),
            Selected::Bundled {
                group,
                abbreviation,
            } => {
                let id = template_id(group, &abbreviation);
                let off = LiveTemplateSettings::get_global(cx).disabled.contains(&id);
                Button::new(
                    "live-template-switch",
                    if off { "Switch On" } else { "Switch Off" },
                )
                .style(ButtonStyle::Outlined)
                .tab_index(0_isize)
                .on_click(
                    cx.listener(move |this, _, _, cx| this.set_disabled(id.clone(), !off, cx)),
                )
                .into_any_element()
            }
        };
        let view = cx.weak_entity();
        v_flex()
            .gap_2()
            .child(self.abbreviation_field.clone())
            .child(self.description_field.clone())
            .child(
                div()
                    .p_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    // Escape leaves the editor; it would otherwise cancel the settings.
                    .capture_action(move |_: &EditorCancel, window, cx| {
                        cx.stop_propagation();
                        view.update(cx, |this, cx| {
                            window.focus(&this.abbreviation_field.focus_handle(cx), cx);
                        })
                        .log_err();
                    })
                    .child(self.body_editor.clone()),
            )
            .child(
                Label::new(
                    "$1, ${2:name} are the places Tab goes through, $0 is where it ends. \
                     A leading tab is one level of indentation.",
                )
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
            .child(h_flex().child(action))
            .into_any_element()
    }
}

impl Render for LiveTemplatesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let languages = self.languages.clone();
        let add_menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for (stem, title) in languages.clone() {
                let view = view.clone();
                menu = menu.entry(title, None, move |window, cx| {
                    view.update(cx, |this, cx| this.add(stem.clone(), window, cx));
                });
            }
            menu
        });

        v_flex()
            .w_full()
            .gap_2()
            .child(h_flex().child(
                DropdownMenu::new("live-template-add", "Add Template", add_menu).tab_index(0),
            ))
            .children(
                self.error
                    .clone()
                    .map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap_4()
                    .child(self.render_list(cx))
                    .child(div().flex_1().min_w_0().child(self.render_form(cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(abbreviation: &str, description: &str, body: &str) -> Fields {
        Fields {
            abbreviation: abbreviation.into(),
            description: description.into(),
            body: body.into(),
        }
    }

    #[test]
    fn a_template_is_added_changed_and_removed_beside_the_others() {
        let previous = "{\n  // mine\n  \"Keep\": {\n    \"prefix\": \"keep\",\n    \"body\": \"kept\"\n  }\n}\n";

        let added = with_template(
            Some(previous.into()),
            "new",
            &fields("nw", "New one", "a\n\t$0"),
        )
        .expect("added");
        let changed = with_template(Some(added), "new", &fields("nn", "", "b")).expect("changed");

        assert!(changed.contains("// mine"));
        let templates = parse_templates(&changed).expect("readable");
        assert_eq!(templates.len(), 2);
        assert_eq!(templates[0].fields, fields("keep", "", "kept"));
        assert_eq!(templates[1].fields, fields("nn", "", "b"));

        let removed = without_template(Some(changed), "new")
            .expect("removed")
            .expect("the file stays");
        assert!(removed.contains("// mine"));
        assert_eq!(parse_templates(&removed).expect("readable").len(), 1);
    }

    #[test]
    fn a_broken_file_is_not_written_over() {
        let broken = "{ \"a\": ".to_string();
        assert!(with_template(Some(broken.clone()), "new", &fields("n", "", "x")).is_err());
        assert!(without_template(Some(broken), "a").is_err());
    }

    #[test]
    fn a_new_file_holds_the_template() {
        let text = with_template(None, "new", &fields("n", "", "x\ny")).expect("written");
        assert_eq!(
            parse_templates(&text).expect("readable"),
            vec![OwnTemplate {
                name: "new".into(),
                fields: fields("n", "", "x\ny"),
            }]
        );
    }
}
