//! The list of run configurations, for the run widget and for the keyboard.

use std::sync::Arc;

use editor::RunnableAction;
use fuzzy_nucleo::{StringMatchCandidate, StringMatchOptions};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Render, Subscription,
    Task, WeakEntity, Window, rems,
};
use picker::{Picker, PickerDelegate};
use ui::{ListItem, ListItemSpacing, ListSubHeader, Metrics, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

use crate::{
    EditConfigurations,
    context::{current_file, save_temporary, use_current_file},
    runner::{Mode, run},
    store::{Entry, Place, RunStore, can_debug, type_name},
};

const WIDTH_REMS: f32 = 32.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListMode {
    /// Choosing a configuration only selects it.
    Select,
    /// Choosing a configuration starts it.
    Run,
}

pub struct ConfigurationList {
    pub(crate) picker: Entity<Picker<ListDelegate>>,
    mode: ListMode,
    _store_observation: Subscription,
}

impl ModalView for ConfigurationList {}

impl EventEmitter<DismissEvent> for ConfigurationList {}

impl Focusable for ConfigurationList {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl ConfigurationList {
    /// The list that opens below the run widget.
    pub fn build(
        store: Entity<RunStore>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|cx| Self::new(ListMode::Select, store, workspace, window, cx))
    }

    pub(crate) fn new(
        mode: ListMode,
        store: Entity<RunStore>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        store.update(cx, |store, cx| store.reload_all(cx));
        let mut delegate = ListDelegate {
            list: cx.entity().downgrade(),
            store: store.clone(),
            workspace,
            mode,
            rows: Vec::new(),
            selected_index: 0,
        };
        delegate.update_rows("", cx);
        delegate.selected_index = delegate.index_of_selected(cx);
        let picker = cx.new(|cx| {
            let picker = Picker::list(delegate, window, cx)
                .initial_width(rems(WIDTH_REMS))
                .reopenable(false, cx)
                .show_scrollbar(true);
            match mode {
                ListMode::Select => picker.popover(),
                ListMode::Run => picker.embedded(),
            }
        });
        let observation = cx.observe_in(&store, window, |this, _, window, cx| {
            this.picker
                .update(cx, |picker, cx| picker.refresh(window, cx));
        });
        Self {
            picker,
            mode,
            _store_observation: observation,
        }
    }
}

impl Render for ConfigurationList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("FeatherRunConfigurations")
            .w(rems(WIDTH_REMS))
            .max_w(modal_max_width(window))
            .when(self.mode == ListMode::Run, |this| this.elevation_3(cx))
            .child(self.picker.clone())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Row {
    Header(SharedString),
    Configuration {
        entry: Box<Entry>,
        label: SharedString,
    },
    /// A file that cannot be read.
    Problem(SharedString),
    /// Whatever file is in the active editor tab.
    CurrentFile,
    Edit,
    RunTask,
}

pub(crate) struct ListDelegate {
    list: WeakEntity<ConfigurationList>,
    store: Entity<RunStore>,
    workspace: WeakEntity<Workspace>,
    mode: ListMode,
    pub rows: Vec<Row>,
    pub selected_index: usize,
}

impl ListDelegate {
    fn update_rows(&mut self, query: &str, cx: &App) {
        let store = self.store.read(cx);
        let configuration = |entry: &Entry| Row::Configuration {
            label: store.label(entry).into(),
            entry: Box::new(entry.clone()),
        };
        self.rows.clear();
        if !query.is_empty() {
            let rows = store.entries().map(configuration).collect::<Vec<_>>();
            let candidates = rows
                .iter()
                .enumerate()
                .filter_map(|(index, row)| match row {
                    Row::Configuration { label, .. } => {
                        Some(StringMatchCandidate::new(index, label.clone()))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            self.rows.extend(
                fuzzy_nucleo::match_strings(&candidates, query, StringMatchOptions::default())
                    .into_iter()
                    .filter_map(|found| rows.get(found.candidate_id).cloned()),
            );
            return;
        }

        let mut header: Option<SharedString> = None;
        for entry in store.entries() {
            let group = if entry.is_temporary() {
                Some(SharedString::from("Temporary"))
            } else {
                entry.configuration.folder.clone().map(SharedString::from)
            };
            if group != header {
                // The ones without a folder come after those with one.
                let title = group.clone().unwrap_or_else(|| "Other".into());
                self.rows.push(Row::Header(title));
                header = group;
            }
            self.rows.push(configuration(entry));
        }
        self.rows.extend(
            store
                .problems()
                .map(|problem| Row::Problem(problem.to_string().into())),
        );
        self.rows
            .extend([Row::CurrentFile, Row::Edit, Row::RunTask]);
    }

    fn index_of_selected(&self, cx: &App) -> usize {
        let store = self.store.read(cx);
        let selected = store.selected().map(|entry| &entry.id);
        self.rows
            .iter()
            .position(|row| match row {
                Row::Configuration { entry, .. } => Some(&entry.id) == selected,
                Row::CurrentFile => store.uses_current_file(),
                _ => false,
            })
            .or_else(|| self.rows.iter().position(is_selectable))
            .unwrap_or(0)
    }

    fn dismiss(&self, cx: &mut Context<Picker<Self>>) {
        self.list
            .update(cx, |_, cx| cx.emit(DismissEvent))
            .log_err();
    }

    /// Selects what a row stands for and starts it in `mode`, if there is one.
    fn choose(&self, row: Row, mode: Option<Mode>, window: &mut Window, cx: &mut App) {
        let workspace = self.workspace.clone();
        let store = self.store.clone();
        // Deferred so that the list has given the focus back first.
        window.defer(cx, move |window, cx| match row {
            Row::Configuration { entry, .. } => {
                store.update(cx, |store, cx| store.select(&entry.id, cx));
                if let Some(mode) = mode {
                    workspace
                        .update(cx, |workspace, cx| {
                            run(workspace, &store, &entry.id, mode, window, cx)
                        })
                        .log_err();
                }
            }
            Row::CurrentFile => {
                store.update(cx, |store, cx| store.select_current_file(cx));
                let action = match mode {
                    Some(Mode::Run) => RunnableAction::Run,
                    Some(Mode::Debug) => RunnableAction::Debug,
                    None => return,
                };
                workspace
                    .update(cx, |workspace, cx| {
                        use_current_file(workspace, action, false, window, cx)
                    })
                    .log_err();
            }
            Row::Edit => {
                workspace
                    .update(cx, |workspace, cx| {
                        crate::RunConfigurationsDialog::toggle(workspace, &store, window, cx)
                    })
                    .log_err();
            }
            Row::RunTask => {
                if let Some(workspace) = workspace.upgrade() {
                    let focus_handle = workspace.focus_handle(cx);
                    focus_handle.dispatch_action(&zed_actions::Spawn::modal(), window, cx);
                }
            }
            Row::Header(_) | Row::Problem(_) => {}
        });
    }

    /// Run and Debug for one row, and Save for a temporary configuration.
    fn row_buttons(&self, index: usize, row: &Row, cx: &mut Context<Picker<Self>>) -> AnyElement {
        let can_debug = match row {
            Row::Configuration { entry, .. } => can_debug(self.store.read(cx), entry),
            _ => true,
        };
        let start = |id: &'static str, icon: IconName, color: Color, label: &'static str, mode| {
            let row = row.clone();
            IconButton::new((id, index), icon)
                .icon_size(IconSize::Small)
                .icon_color(color)
                .aria_label(label)
                .tooltip(Tooltip::text(label))
                .on_click(cx.listener(move |picker, _, window, cx| {
                    cx.stop_propagation();
                    picker.delegate.dismiss(cx);
                    picker.delegate.choose(row.clone(), Some(mode), window, cx);
                }))
        };
        let save = match row {
            Row::Configuration { entry, .. } if entry.is_temporary() => {
                let id = entry.id.clone();
                Some(
                    IconButton::new(("save-configuration", index), IconName::Bookmark)
                        .icon_size(IconSize::Small)
                        .aria_label("Save Configuration")
                        .tooltip(Tooltip::text("Save Configuration"))
                        .on_click(cx.listener(move |picker, _, window, cx| {
                            cx.stop_propagation();
                            let store = picker.delegate.store.clone();
                            let workspace = picker.delegate.workspace.clone();
                            save_temporary(&store, &id, workspace, window, cx);
                        })),
                )
            }
            _ => None,
        };
        h_flex()
            .flex_none()
            .children(save)
            .child(start(
                "run-row",
                IconName::PlayOutlined,
                Color::Success,
                "Run",
                Mode::Run,
            ))
            .child(
                start(
                    "debug-row",
                    IconName::Debug,
                    Color::Default,
                    "Debug",
                    Mode::Debug,
                )
                .disabled(!can_debug),
            )
            .into_any_element()
    }
}

fn is_selectable(row: &Row) -> bool {
    match row {
        Row::Configuration { entry, .. } => entry.can_run(),
        Row::CurrentFile | Row::Edit | Row::RunTask => true,
        Row::Header(_) | Row::Problem(_) => false,
    }
}

impl PickerDelegate for ListDelegate {
    type ListItem = AnyElement;

    fn name() -> &'static str {
        "feather run configurations"
    }

    fn match_count(&self) -> usize {
        self.rows.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        index: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = index;
    }

    fn can_select(
        &self,
        index: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> bool {
        self.rows.get(index).is_some_and(is_selectable)
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        "Search run configurations…".into()
    }

    fn no_matches_text(&self, _window: &mut Window, _cx: &mut App) -> Option<SharedString> {
        Some("No run configuration has this name".into())
    }

    fn update_matches(
        &mut self,
        query: String,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let chosen = self.rows.get(self.selected_index).cloned();
        self.update_rows(query.trim(), cx);
        self.selected_index = if query.trim().is_empty() {
            chosen
                .and_then(|chosen| {
                    self.rows
                        .iter()
                        .position(|row| *row == chosen && is_selectable(row))
                })
                .unwrap_or_else(|| self.index_of_selected(cx))
        } else {
            self.rows.iter().position(is_selectable).unwrap_or(0)
        };
        cx.notify();
        Task::ready(())
    }

    fn confirm(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(row) = self
            .rows
            .get(self.selected_index)
            .filter(|row| is_selectable(row))
            .cloned()
        else {
            return;
        };
        self.dismiss(cx);
        let mode = match (self.mode, secondary) {
            (ListMode::Select, false) => None,
            (ListMode::Select, true) | (ListMode::Run, false) => Some(Mode::Run),
            (ListMode::Run, true) => Some(Mode::Debug),
        };
        self.choose(row, mode, window, cx);
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.dismiss(cx);
    }

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let item = ListItem::new(index)
            .inset(true)
            .spacing(ListItemSpacing::Sparse)
            .toggle_state(selected);
        Some(match self.rows.get(index)? {
            Row::Header(title) => ListSubHeader::new(title.clone())
                .inset(true)
                .into_any_element(),
            Row::Problem(problem) => item
                .selectable(false)
                .start_slot(Icon::new(IconName::Warning).color(Color::Warning))
                .child(
                    Label::new(problem.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element(),
            Row::Configuration { entry, label } => {
                let can_run = entry.can_run();
                let is_chosen =
                    self.store.read(cx).selected().map(|entry| &entry.id) == Some(&entry.id);
                let buttons = self
                    .rows
                    .get(index)
                    .filter(|_| can_run)
                    .map(|row| self.row_buttons(index, row, cx));
                item.disabled(!can_run)
                    .aria_label(label.clone())
                    .start_slot(kind_icon(entry))
                    .child(
                        h_flex()
                            .gap_2()
                            .overflow_hidden()
                            .child(
                                Label::new(label.clone())
                                    .color(if can_run {
                                        Color::Default
                                    } else {
                                        Color::Disabled
                                    })
                                    .single_line(),
                            )
                            .child(
                                Label::new(detail(entry))
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate(),
                            ),
                    )
                    .end_slot(
                        h_flex()
                            .children(is_chosen.then(chosen_mark))
                            .children(buttons),
                    )
                    .into_any_element()
            }
            Row::CurrentFile => {
                let file = self
                    .workspace
                    .upgrade()
                    .and_then(|workspace| current_file(workspace.read(cx), cx))
                    .and_then(|path| Some(path.path.file_name()?.to_string()));
                let is_chosen = self.store.read(cx).uses_current_file();
                item.start_slot(Icon::new(IconName::File).color(Color::Muted))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Label::new("Current File"))
                            .children(file.map(|file| {
                                Label::new(file)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate()
                            })),
                    )
                    .end_slot(
                        h_flex()
                            .children(is_chosen.then(chosen_mark))
                            .child(self.row_buttons(index, &Row::CurrentFile, cx)),
                    )
                    .into_any_element()
            }
            Row::Edit => item
                .start_slot(Icon::new(IconName::Settings).color(Color::Muted))
                .child(Label::new("Edit Configurations…"))
                .end_slot(ui::KeyBinding::for_action(&EditConfigurations, cx))
                .into_any_element(),
            Row::RunTask => item
                .start_slot(Icon::new(IconName::Terminal).color(Color::Muted))
                .child(Label::new("Run Task…"))
                .into_any_element(),
        })
    }

    fn render_footer(
        &self,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<AnyElement> {
        let hint = match self.mode {
            ListMode::Select => "Enter selects, Ctrl+Enter runs",
            ListMode::Run => "Enter runs, Ctrl+Enter debugs",
        };
        Some(
            h_flex()
                .w_full()
                .px(Metrics::get(cx).header_inset.rems())
                .py_1p5()
                .border_t_1()
                .border_color(cx.theme().colors().border_variant)
                .child(Label::new(hint).size(LabelSize::Small).color(Color::Muted))
                .into_any_element(),
        )
    }
}

fn chosen_mark() -> Icon {
    Icon::new(IconName::Check)
        .size(IconSize::Small)
        .color(Color::Accent)
}

/// The icon for the type of a configuration.
pub fn kind_icon_name(entry: &Entry) -> IconName {
    use feather_idea::run_configuration::RunConfigurationKind as Kind;
    match entry.configuration.kind {
        Some(Kind::Cargo) => IconName::FileRust,
        Some(Kind::Python | Kind::Node | Kind::GoBuild) => IconName::FileCode,
        Some(Kind::Npm) => IconName::Box,
        Some(Kind::Shell) => IconName::Terminal,
        Some(Kind::GoTest) => IconName::Check,
        Some(Kind::Compound) => IconName::ListTree,
        None => IconName::CircleHelp,
    }
}

pub(crate) fn kind_icon(entry: &Entry) -> Icon {
    Icon::new(kind_icon_name(entry))
        .size(IconSize::Small)
        .color(if entry.can_run() {
            Color::Muted
        } else {
            Color::Disabled
        })
}

fn detail(entry: &Entry) -> SharedString {
    if entry.configuration.kind.is_none() {
        return format!(
            "Feather cannot run this type ({})",
            type_name(&entry.configuration)
        )
        .into();
    }
    if let Some(obstacle) = entry.configuration.obstacle {
        return obstacle.into();
    }
    let type_name = type_name(&entry.configuration);
    match &entry.id.place {
        Place::File(file) => format!("{type_name} · {file}").into(),
        Place::Workspace | Place::Temporary => type_name.to_string().into(),
    }
}
