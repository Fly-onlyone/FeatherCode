//! Recent Locations: the places visited or edited lately, each with the code around it.

use std::{collections::HashMap, sync::Arc};

use editor::{Editor, EditorEvent};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Global, Render,
    StyledText, Task, TaskExt as _, WeakEntity, Window, rems,
};
use language::{Buffer, HighlightedText, HighlightedTextBuilder, LanguageAwareStyling, Point};
use picker::{Picker, PickerDelegate};
use project::ProjectPath;
use ui::{Checkbox, ListItem, ListItemSpacing, Metrics, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, Workspace, notifications::NotifyTaskExt as _};

const WIDTH_REMS: f32 = 44.;
const MAX_PLACES: usize = 50;
const LINES_AROUND: u32 = 2;
/// Edits this close together are one place.
const SAME_PLACE_ROWS: u32 = 3;

/// The places that were edited while the program runs, newest first.
#[derive(Default)]
struct EditedPlaces(Vec<(ProjectPath, u32)>);

impl Global for EditedPlaces {}

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|_: &mut Editor, _window, cx| {
        cx.subscribe_self(|editor: &mut Editor, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::Edited { .. }) {
                record_edit(editor, cx);
            }
        })
        .detach();
    })
    .detach();
}

fn record_edit(editor: &mut Editor, cx: &mut Context<Editor>) {
    let Some(buffer) = editor.buffer().read(cx).as_singleton() else {
        return;
    };
    let Some(file) = buffer.read(cx).file() else {
        return;
    };
    let project_path = ProjectPath {
        worktree_id: file.worktree_id(cx),
        path: file.path().clone(),
    };
    let snapshot = editor.display_snapshot(cx);
    let row = editor.selections.newest::<Point>(&snapshot).head().row;
    let places = &mut cx.default_global::<EditedPlaces>().0;
    places.retain(|(path, edited)| path != &project_path || edited.abs_diff(row) > SAME_PLACE_ROWS);
    places.insert(0, (project_path, row));
    places.truncate(MAX_PLACES);
}

fn edited_places(cx: &App) -> Vec<(ProjectPath, u32)> {
    cx.try_global::<EditedPlaces>()
        .map(|places| places.0.clone())
        .unwrap_or_default()
}

/// The files that were edited, for "Show edited only" of Recent Files.
pub(crate) fn edited_files(cx: &App) -> Vec<ProjectPath> {
    let mut files: Vec<ProjectPath> = Vec::new();
    for (path, _) in edited_places(cx) {
        if !files.contains(&path) {
            files.push(path);
        }
    }
    files
}

/// The places in the navigation history of all panes, newest first.
fn visited_places(workspace: &Workspace, cx: &App) -> Vec<(ProjectPath, u32)> {
    let mut visits = Vec::new();
    for pane in workspace.panes() {
        pane.read(cx)
            .nav_history()
            .for_each_entry(cx, &mut |entry, (project_path, _)| {
                if let Some(row) = entry.row {
                    visits.push((entry.timestamp, project_path, row));
                }
            });
    }
    visits.sort_by_key(|visit| std::cmp::Reverse(visit.0));

    let mut places: Vec<(ProjectPath, u32)> = Vec::new();
    for (_, project_path, row) in visits {
        let place = (project_path, row);
        if !places.contains(&place) {
            places.push(place);
        }
    }
    places.truncate(MAX_PLACES);
    places
}

#[derive(Clone)]
struct Place {
    project_path: ProjectPath,
    row: u32,
    title: SharedString,
    code: HighlightedText,
}

fn place_in(buffer: &Buffer, project_path: ProjectPath, row: u32, cx: &App) -> Place {
    let snapshot = buffer.snapshot();
    let last_row = snapshot.max_point().row;
    let row = row.min(last_row);
    let mut first = row.saturating_sub(LINES_AROUND);
    let mut last = row.saturating_add(LINES_AROUND).min(last_row);
    while first < row && snapshot.is_line_blank(first) {
        first += 1;
    }
    while last > row && snapshot.is_line_blank(last) {
        last -= 1;
    }
    let indent = (first..=last)
        .filter(|line| !snapshot.is_line_blank(*line))
        .map(|line| snapshot.indent_size_for_line(line).len)
        .min()
        .unwrap_or(0);

    let theme = cx.theme().syntax();
    let mut code = HighlightedTextBuilder::default();
    for line in first..=last {
        if line > first {
            code.push_plain("\n");
        }
        let length = snapshot.line_len(line);
        let range = Point::new(line, indent.min(length))..Point::new(line, length);
        for chunk in snapshot.chunks(
            range,
            LanguageAwareStyling {
                tree_sitter: true,
                diagnostics: false,
            },
        ) {
            match chunk.syntax_highlight_id.and_then(|id| theme.get(id)) {
                Some(style) => code.push_styled(chunk.text, *style),
                None => code.push_plain(chunk.text),
            }
        }
    }

    let file_name = buffer
        .file()
        .map(|file| file.file_name(cx).to_string())
        .unwrap_or_default();
    Place {
        project_path,
        row,
        title: format!("{file_name}:{}", row + 1).into(),
        code: code.build(),
    }
}

/// Opens Recent Locations. A second time it shows the edited places only, and back.
pub fn toggle_recent_locations(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(popup) = workspace.active_modal::<RecentLocations>(cx) {
        popup.update(cx, |popup, cx| popup.toggle_edited_only(window, cx));
        return;
    }
    let visited = visited_places(workspace, cx);
    let edited = edited_places(cx);
    let project = workspace.project().clone();

    cx.spawn_in(window, async move |workspace, cx| {
        let mut buffers: HashMap<ProjectPath, Option<Entity<Buffer>>> = HashMap::new();
        for (project_path, _) in visited.iter().chain(&edited) {
            if buffers.contains_key(project_path) {
                continue;
            }
            let open = project.update(cx, |project, cx| {
                project.open_buffer(project_path.clone(), cx)
            });
            buffers.insert(project_path.clone(), open.await.log_err());
        }

        workspace.update_in(cx, |workspace, window, cx| {
            let load = |places: &[(ProjectPath, u32)], cx: &App| {
                places
                    .iter()
                    .filter_map(|(project_path, row)| {
                        let buffer = buffers.get(project_path)?.as_ref()?;
                        Some(place_in(buffer.read(cx), project_path.clone(), *row, cx))
                    })
                    .collect::<Vec<_>>()
            };
            let app: &App = cx;
            let visited = load(&visited, app);
            let edited = load(&edited, app);
            if workspace.has_active_modal(window, cx) && !workspace.hide_modal(window, cx) {
                return;
            }
            let weak_workspace = workspace.weak_handle();
            workspace.toggle_modal(window, cx, move |window, cx| {
                let delegate = RecentLocationsDelegate {
                    popup: cx.entity().downgrade(),
                    workspace: weak_workspace,
                    matches: (0..visited.len()).collect(),
                    visited,
                    edited,
                    edited_only: false,
                    selected_index: 0,
                };
                let picker = cx.new(|cx| {
                    Picker::list(delegate, window, cx)
                        .embedded()
                        .initial_width(rems(WIDTH_REMS))
                        .reopenable(false, cx)
                        .show_scrollbar(true)
                });
                RecentLocations { picker }
            });
        })
    })
    .detach_and_log_err(cx);
}

pub(crate) struct RecentLocations {
    pub picker: Entity<Picker<RecentLocationsDelegate>>,
}

impl ModalView for RecentLocations {}

impl EventEmitter<DismissEvent> for RecentLocations {}

impl Focusable for RecentLocations {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl RecentLocations {
    fn toggle_edited_only(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker.update(cx, |picker, cx| {
            picker.delegate.edited_only = !picker.delegate.edited_only;
            picker.refresh(window, cx);
            picker.focus(window, cx);
        });
        cx.notify();
    }
}

impl Render for RecentLocations {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let edited_only = self.picker.read(cx).delegate.edited_only;
        let metrics = Metrics::get(cx);
        v_flex()
            .key_context("FeatherRecentLocations")
            .w(rems(WIDTH_REMS))
            .max_w(modal_max_width(window))
            .elevation_3(cx)
            .child(
                h_flex()
                    .px(metrics.popup_inset.doubled().rems())
                    .py_1()
                    .justify_between()
                    .child(Label::new("Recent Locations"))
                    .child(
                        Checkbox::new("feather-edited-places", edited_only.into())
                            .label("Show edited only")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_edited_only(window, cx);
                            })),
                    ),
            )
            .child(self.picker.clone())
    }
}

pub(crate) struct RecentLocationsDelegate {
    popup: WeakEntity<RecentLocations>,
    workspace: WeakEntity<Workspace>,
    visited: Vec<Place>,
    edited: Vec<Place>,
    pub edited_only: bool,
    /// Indices into the places shown that pass the filter.
    matches: Vec<usize>,
    selected_index: usize,
}

impl RecentLocationsDelegate {
    fn places(&self) -> &[Place] {
        if self.edited_only {
            &self.edited
        } else {
            &self.visited
        }
    }

    #[cfg(test)]
    pub fn shown(&self) -> Vec<(String, String)> {
        self.matches
            .iter()
            .filter_map(|index| self.places().get(*index))
            .map(|place| (place.title.to_string(), place.code.text.to_string()))
            .collect()
    }
}

impl PickerDelegate for RecentLocationsDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "feather recent locations"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        "Search recent locations".into()
    }

    fn no_matches_text(&self, _window: &mut Window, _cx: &mut App) -> Option<SharedString> {
        Some("No locations".into())
    }

    fn match_count(&self) -> usize {
        self.matches.len()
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

    fn update_matches(
        &mut self,
        query: String,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let query = query.to_lowercase();
        let matches = self
            .places()
            .iter()
            .enumerate()
            .filter(|(_, place)| {
                query.is_empty()
                    || place.title.to_lowercase().contains(&query)
                    || place.code.text.to_lowercase().contains(&query)
            })
            .map(|(index, _)| index)
            .collect();
        self.matches = matches;
        self.selected_index = 0;
        cx.notify();
        Task::ready(())
    }

    fn confirm(&mut self, _secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(place) = self
            .matches
            .get(self.selected_index)
            .and_then(|index| self.places().get(*index))
            .cloned()
        else {
            return;
        };
        self.dismissed(window, cx);
        let workspace = self.workspace.clone();
        let Some(open) = workspace
            .update(cx, |workspace, cx| {
                workspace.open_path(place.project_path, None, true, window, cx)
            })
            .log_err()
        else {
            return;
        };
        window
            .spawn(cx, async move |cx| {
                let item = open.await?;
                cx.update(|window, cx| {
                    if let Some(editor) = item.act_as::<Editor>(cx) {
                        editor.update(cx, |editor, cx| {
                            editor.go_to_singleton_buffer_point(
                                Point::new(place.row, 0),
                                window,
                                cx,
                            )
                        });
                    }
                })
            })
            .detach_and_notify_err(workspace, window, cx);
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.popup
            .update(cx, |_, cx| cx.emit(DismissEvent))
            .log_err();
    }

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let place = self.places().get(*self.matches.get(index)?)?;
        Some(
            ListItem::new(index)
                .inset(true)
                .aria_label(place.title.clone())
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(
                    v_flex()
                        .w_full()
                        .overflow_hidden()
                        .child(
                            Label::new(place.title.clone())
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                        .child(
                            div().font_buffer(cx).text_ui_sm(cx).child(
                                StyledText::new(place.code.text.clone())
                                    .with_highlights(place.code.highlights.iter().cloned()),
                            ),
                        ),
                ),
        )
    }
}
