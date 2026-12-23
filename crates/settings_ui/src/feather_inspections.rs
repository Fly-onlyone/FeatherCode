//! Feather: under Editor > Inspections, the language servers and the sources of their reports,
//! each with a switch. What a server checks is the server's own business.

use std::collections::BTreeSet;

use fs::Fs;
use gpui::{AnyElement, ReadGlobal as _};
use language::Point;
use project::project_settings::ProjectSettings;
use settings::{Settings as _, SettingsStore};
use ui::{Switch, ToggleState, prelude::*};

use crate::SettingsWindow;

pub(crate) fn render(
    settings_window: &SettingsWindow,
    _window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let hidden: BTreeSet<String> = ProjectSettings::get_global(cx)
        .diagnostics
        .hidden_sources
        .iter()
        .cloned()
        .collect();
    let mut servers = BTreeSet::new();
    let mut sources = BTreeSet::new();
    let mut summary = None;
    if let Some(project) = settings_window.active_project(cx) {
        let project = project.read(cx);
        servers.extend(
            project
                .language_server_statuses(cx)
                .map(|(_, status)| status.name.0.to_string()),
        );
        for buffer in project.opened_buffers(cx) {
            let snapshot = buffer.read(cx).snapshot();
            sources.extend(
                snapshot
                    .diagnostics_in_range::<_, Point>(0..snapshot.len(), false)
                    .filter_map(|entry| entry.diagnostic.source.clone()),
            );
        }
        summary = Some(project.diagnostic_summary(false, cx));
    }
    // What is switched off reports nothing any more, and has to stay listed to be switched on.
    sources.extend(
        hidden
            .iter()
            .filter(|name| !servers.contains(*name))
            .cloned(),
    );
    sources.retain(|source| !servers.contains(source));

    let switch = |name: &String| {
        let state = if hidden.contains(name) {
            ToggleState::Unselected
        } else {
            ToggleState::Selected
        };
        Switch::new(SharedString::from(format!("inspection-{name}")), state)
            .label(name.clone())
            .tab_index(0_isize)
            .on_click({
                let name = name.clone();
                move |state, _, cx| set_shown(name.clone(), *state == ToggleState::Selected, cx)
            })
    };
    let group = |title: &'static str, names: &BTreeSet<String>| {
        v_flex()
            .gap_1()
            .child(Label::new(title).color(Color::Muted))
            .when(names.is_empty(), |this| {
                this.child(
                    Label::new("None so far. Open a file that a language server checks.")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            })
            .children(names.iter().map(&switch))
    };

    v_flex()
        .gap_4()
        .when_some(summary, |this, summary| {
            this.child(Label::new(format!(
                "Reported now: {} errors, {} warnings",
                summary.error_count, summary.warning_count
            )))
        })
        .child(group("Language servers", &servers))
        .child(group("Sources", &sources))
        .child(
            Label::new(
                "Switching one off applies to its next report, after an edit or a save. \
                 The server keeps running, and completion and navigation stay.",
            )
            .size(LabelSize::Small)
            .color(Color::Muted),
        )
        .into_any_element()
}

fn set_shown(name: String, shown: bool, cx: &App) {
    SettingsStore::global(cx).update_settings_file(<dyn Fs>::global(cx), move |content, _| {
        let hidden = content
            .diagnostics
            .get_or_insert_default()
            .hidden_sources
            .get_or_insert_default();
        hidden.retain(|hidden| *hidden != name);
        if !shown {
            hidden.push(name);
        }
    });
}
