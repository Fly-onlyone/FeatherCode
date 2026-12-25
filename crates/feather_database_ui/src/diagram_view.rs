//! A diagram of tables and their foreign keys as a tab of the editor area: it can be moved,
//! enlarged, rearranged and written into an SVG file. It only reads.

use crate::{
    DiagramDown, DiagramLeft, DiagramNextTable, DiagramPreviousTable, DiagramRight, DiagramUp,
    DiagramZoomIn, DiagramZoomOut, ExportDiagram, ReloadDiagram, describe_error,
    store::{DatabaseStore, SourceId},
    update_in,
};
use feather_database::{
    DIAGRAM_HEADER_HEIGHT, DIAGRAM_ROW_HEIGHT, DatabaseError, Diagram, DiagramTable, ErrorKind,
    read_diagram,
};
use gpui::{
    AnyElement, App, Bounds, Context, Entity, EventEmitter, FocusHandle, Focusable, MouseButton,
    MouseDownEvent, MouseMoveEvent, PathBuilder, Pixels, Point, Render, ScrollEvent, SharedString,
    Window, canvas, point, px, size,
};
use menu::Cancel;
use std::{cell::Cell, path::PathBuf, rc::Rc};
use ui::{Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    Workspace,
    item::{Item, ItemEvent},
};

const SMALLEST_ZOOM: f32 = 0.4;
const LARGEST_ZOOM: f32 = 2.;
const ZOOM_STEP: f32 = 1.2;
/// How far an arrow key moves the selected table.
const TABLE_STEP: f32 = 16.;
/// How far an arrow key moves the picture.
const PICTURE_STEP: f32 = 64.;
const TEXT_SIZE: f32 = 12.;
/// How much of the picture moving it leaves on the screen.
const KEPT_IN_VIEW: f32 = 64.;

/// The offset along one axis that leaves a part of a picture, which reaches from `start` to `end`,
/// in a window of this length.
pub(crate) fn offset_in_view(offset: f32, start: f32, end: f32, length: f32) -> f32 {
    let lowest = KEPT_IN_VIEW - end;
    let highest = (length - KEPT_IN_VIEW - start).max(lowest);
    offset.clamp(lowest, highest)
}

/// What the pointer drags.
#[derive(Clone, Copy)]
enum Drag {
    Table {
        index: usize,
        start: Point<Pixels>,
        from: (f32, f32),
    },
    Picture {
        start: Point<Pixels>,
        from: Point<Pixels>,
    },
}

pub struct DiagramView {
    focus_handle: FocusHandle,
    store: Entity<DatabaseStore>,
    source: SourceId,
    /// `None` until the default schema is known.
    schema: Option<String>,
    /// The table whose neighbours are shown, instead of the whole schema.
    table: Option<String>,
    diagram: Diagram,
    is_loading: bool,
    /// What went wrong, or where the picture was saved.
    message: Option<(Color, SharedString)>,
    /// Where the corner of the picture is, from the corner of the window.
    offset: Point<Pixels>,
    zoom: f32,
    /// The zoom of the window, on top of that of the picture.
    ide_zoom: f32,
    /// Set for a picture that was just read, until the size of the view is known.
    needs_fit: bool,
    selected: Option<usize>,
    drag: Option<Drag>,
    /// Where the picture is on the screen, as of the last frame.
    viewport: Rc<Cell<Bounds<Pixels>>>,
    /// Grows with each reading, so that late answers are dropped.
    generation: usize,
}

pub struct DiagramChanged;

/// Shows the diagram in the tab that it has, or in a new one.
pub fn open(
    workspace: &mut Workspace,
    store: &Entity<DatabaseStore>,
    source: SourceId,
    schema: Option<String>,
    table: Option<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let open = workspace.items_of_type::<DiagramView>(cx).find(|view| {
        let view = view.read(cx);
        view.source == source && view.schema == schema && view.table == table
    });
    if let Some(view) = open {
        workspace.activate_item(&view, true, true, window, cx);
        return;
    }
    let store = store.clone();
    let view = cx.new(|cx| DiagramView {
        focus_handle: cx.focus_handle(),
        store,
        source,
        schema,
        table,
        diagram: Diagram::default(),
        is_loading: false,
        message: None,
        offset: Point::default(),
        zoom: 1.,
        ide_zoom: 1.,
        needs_fit: false,
        selected: None,
        drag: None,
        viewport: Rc::default(),
        generation: 0,
    });
    view.update(cx, |view, cx| view.load(window, cx));
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}

impl DiagramView {
    /// Reads the tables again and arranges them anew.
    pub fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.is_loading = true;
        self.message = None;
        let schema = self.schema.clone();
        let table = self.table.clone();
        let read = self.store.update(cx, |store, cx| {
            store.with_schema_connection(
                &self.source,
                window,
                cx,
                async move |connection, cache| {
                    let schema = match schema {
                        Some(schema) => schema,
                        None => {
                            cache.load_schemas(&connection).await?;
                            cache.snapshot().default_schema.clone().ok_or_else(|| {
                                DatabaseError::new(ErrorKind::Settings, "Select a schema to draw.")
                            })?
                        }
                    };
                    let diagram =
                        read_diagram(&connection, &cache, &schema, table.as_deref()).await?;
                    Ok((schema, diagram))
                },
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let read = read.await;
            update_in(&this, cx, |this, _, cx| {
                if this.generation != generation {
                    return;
                }
                this.is_loading = false;
                match read {
                    Ok((schema, diagram)) => {
                        this.schema = Some(schema);
                        this.diagram = diagram;
                        this.needs_fit = true;
                        this.selected = None;
                        this.drag = None;
                    }
                    Err(error) => {
                        this.message = Some((Color::Error, describe_error(&error).into()));
                    }
                }
                cx.emit(DiagramChanged);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Shows the whole picture from its corner, shrunk as far as that takes and never enlarged.
    fn fit(&mut self, cx: &mut Context<Self>) {
        let bounds = self.viewport.get();
        if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
            return;
        }
        self.needs_fit = false;
        self.offset = Point::default();
        self.zoom = 1.;
        let tables = &self.diagram.tables;
        if !tables.is_empty() {
            // As much stays free behind the boxes as before them.
            let left = tables.iter().map(|table| table.x).fold(f32::MAX, f32::min);
            let top = tables.iter().map(|table| table.y).fold(f32::MAX, f32::min);
            let right = tables
                .iter()
                .map(|table| table.x + table.width())
                .fold(0., f32::max);
            let bottom = tables
                .iter()
                .map(|table| table.y + table.height())
                .fold(0., f32::max);
            // A box can be moved above or left of the corner.
            let (first_x, first_y) = (left.min(0.), top.min(0.));
            let across = f32::from(bounds.size.width) / (right - first_x + left.max(0.));
            let down = f32::from(bounds.size.height) / (bottom - first_y + top.max(0.));
            self.zoom = (across.min(down) / self.ide_zoom).clamp(SMALLEST_ZOOM / self.ide_zoom, 1.);
            self.offset = point(px(-first_x * self.scale()), px(-first_y * self.scale()));
        }
        cx.notify();
    }

    #[cfg(test)]
    pub fn is_all_in_view(&self) -> bool {
        let bounds = self.viewport.get();
        self.zoom <= 1.
            && self.diagram.tables.iter().all(|table| {
                let place = self.place(table);
                place.origin.x >= px(0.)
                    && place.origin.y >= px(0.)
                    && place.right() <= bounds.size.width
                    && place.bottom() <= bounds.size.height
            })
    }

    #[cfg(test)]
    pub fn fit_for_test(&mut self, cx: &mut Context<Self>) {
        self.fit(cx);
    }

    fn title(&self) -> SharedString {
        match self.table.as_ref().or(self.schema.as_ref()) {
            Some(name) => format!("{name} diagram").into(),
            None => "Diagram".into(),
        }
    }

    #[cfg(test)]
    pub fn diagram(&self) -> &Diagram {
        &self.diagram
    }

    pub fn move_table(&mut self, index: usize, x: f32, y: f32, cx: &mut Context<Self>) {
        if let Some(table) = self.diagram.tables.get_mut(index) {
            table.x = x;
            table.y = y;
            cx.notify();
        }
    }

    /// Writes the picture, as it is arranged now, into `path`.
    pub fn write_svg(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let svg = self.diagram.to_svg();
        let write = cx.background_spawn({
            let path = path.clone();
            async move { std::fs::write(&path, svg) }
        });
        cx.spawn(async move |this, cx| {
            let result = write.await;
            this.update(cx, |this, cx| {
                this.message = Some(match result {
                    Ok(()) => (Color::Muted, format!("Saved to {}", path.display()).into()),
                    Err(error) => (
                        Color::Error,
                        format!("The picture was not saved: {error}").into(),
                    ),
                });
                cx.notify();
            })
            // The tab was closed when this fails.
            .ok();
        })
        .detach();
    }

    fn export(&mut self, _: &ExportDiagram, window: &mut Window, cx: &mut Context<Self>) {
        if self.diagram.tables.is_empty() {
            return;
        }
        let directory = self
            .store
            .read(cx)
            .folder_path(self.source.worktree_id)
            .map(|folder| folder.to_path_buf())
            .unwrap_or_else(|| util::paths::home_dir().clone());
        // A name of a database must not lead anywhere else.
        let name: String = self
            .title()
            .chars()
            .map(|character| {
                if character.is_alphanumeric() || matches!(character, '-' | '_' | ' ') {
                    character
                } else {
                    '_'
                }
            })
            .collect();
        let path = cx.prompt_for_new_path(&directory, Some(&format!("{name}.svg")));
        cx.spawn_in(window, async move |this, cx| {
            let chosen = path.await;
            update_in(&this, cx, |this, _, cx| match chosen {
                Ok(Ok(Some(path))) => this.write_svg(path, cx),
                Ok(Err(error)) => {
                    this.message = Some((
                        Color::Error,
                        format!("The file dialog did not open: {error:#}").into(),
                    ));
                    cx.notify();
                }
                // Nothing was chosen.
                Ok(Ok(None)) | Err(_) => {}
            });
        })
        .detach();
    }

    /// Enlarges or shrinks around the middle of what is on the screen.
    fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        let zoom = zoom.clamp(SMALLEST_ZOOM, LARGEST_ZOOM);
        let bounds = self.viewport.get();
        let middle = point(bounds.size.width / 2., bounds.size.height / 2.);
        let ratio = zoom / self.zoom;
        let offset = point(
            middle.x - (middle.x - self.offset.x) * ratio,
            middle.y - (middle.y - self.offset.y) * ratio,
        );
        self.zoom = zoom;
        self.move_picture(offset, cx);
    }

    /// Puts the corner of the picture there, as far as that leaves something of it on the screen.
    fn move_picture(&mut self, offset: Point<Pixels>, cx: &mut Context<Self>) {
        let bounds = self.viewport.get();
        let tables = &self.diagram.tables;
        self.offset = offset;
        if !tables.is_empty() && bounds.size.width > px(0.) && bounds.size.height > px(0.) {
            let zoom = self.scale();
            let left = tables.iter().map(|table| table.x).fold(f32::MAX, f32::min);
            let top = tables.iter().map(|table| table.y).fold(f32::MAX, f32::min);
            let right = tables
                .iter()
                .map(|table| table.x + table.width())
                .fold(f32::MIN, f32::max);
            let bottom = tables
                .iter()
                .map(|table| table.y + table.height())
                .fold(f32::MIN, f32::max);
            self.offset = point(
                px(offset_in_view(
                    f32::from(offset.x),
                    left * zoom,
                    right * zoom,
                    f32::from(bounds.size.width),
                )),
                px(offset_in_view(
                    f32::from(offset.y),
                    top * zoom,
                    bottom * zoom,
                    f32::from(bounds.size.height),
                )),
            );
        }
        cx.notify();
    }

    /// How many pixels a unit of the picture takes.
    fn scale(&self) -> f32 {
        self.zoom * self.ide_zoom
    }

    /// The box of a table, from the corner of the window.
    fn place(&self, table: &DiagramTable) -> Bounds<Pixels> {
        Bounds::new(
            point(
                self.offset.x + px(table.x * self.scale()),
                self.offset.y + px(table.y * self.scale()),
            ),
            size(
                px(table.width() * self.scale()),
                px(table.height() * self.scale()),
            ),
        )
    }

    fn select(&mut self, forward: bool, cx: &mut Context<Self>) {
        let count = self.diagram.tables.len();
        if count == 0 {
            return;
        }
        let next = match self.selected {
            Some(index) if forward => (index + 1) % count,
            Some(index) => (index + count - 1) % count,
            None if forward => 0,
            None => count - 1,
        };
        self.selected = Some(next);
        // Into the middle of the window, when it is not all on the screen.
        let bounds = self.viewport.get();
        if let Some(table) = self.diagram.tables.get(next) {
            let place = self.place(table);
            let is_seen = place.origin.x >= px(0.)
                && place.origin.y >= px(0.)
                && place.origin.x + place.size.width <= bounds.size.width
                && place.origin.y + place.size.height <= bounds.size.height;
            if !is_seen {
                self.offset = point(
                    self.offset.x + bounds.size.width / 2.
                        - (place.origin.x + place.size.width / 2.),
                    self.offset.y + px(24.) - place.origin.y,
                );
            }
        }
        cx.notify();
    }

    /// An arrow key: moves the selected table, or else the picture.
    fn step(&mut self, across: f32, down: f32, cx: &mut Context<Self>) {
        let selected = self
            .selected
            .and_then(|index| Some((index, self.diagram.tables.get(index)?)));
        match selected {
            Some((index, table)) => {
                let (x, y) = (table.x + across * TABLE_STEP, table.y + down * TABLE_STEP);
                self.move_table(index, x, y, cx);
            }
            None => {
                let offset = point(
                    self.offset.x - px(across * PICTURE_STEP),
                    self.offset.y - px(down * PICTURE_STEP),
                );
                self.move_picture(offset, cx);
            }
        }
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !event.dragging() {
            self.drag = None;
            return;
        }
        match self.drag {
            Some(Drag::Table { index, start, from }) => {
                let across = f32::from(event.position.x - start.x) / self.scale();
                let down = f32::from(event.position.y - start.y) / self.scale();
                self.move_table(index, from.0 + across, from.1 + down, cx);
            }
            Some(Drag::Picture { start, from }) => {
                let offset = point(
                    from.x + event.position.x - start.x,
                    from.y + event.position.y - start.y,
                );
                self.move_picture(offset, cx);
            }
            None => {}
        }
    }

    fn scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(window.line_height());
        if event.modifiers.control {
            if delta.y > px(0.) {
                self.set_zoom(self.zoom * ZOOM_STEP, cx);
            } else if delta.y < px(0.) {
                self.set_zoom(self.zoom / ZOOM_STEP, cx);
            }
        } else {
            let offset = point(self.offset.x + delta.x, self.offset.y + delta.y);
            self.move_picture(offset, cx);
        }
        cx.stop_propagation();
    }

    fn render_table(
        &self,
        index: usize,
        table: &DiagramTable,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let zoom = self.scale();
        let place = self.place(table);
        let colors = cx.theme().colors();
        let is_selected = self.selected == Some(index);
        let (background, header, border, muted) = (
            colors.elevated_surface_background,
            colors.element_background,
            if is_selected {
                colors.border_focused
            } else {
                colors.border
            },
            colors.text_muted,
        );
        let row = px(DIAGRAM_ROW_HEIGHT * zoom);
        let inset = px(12. * zoom);
        v_flex()
            .id(("diagram-table", index))
            .absolute()
            .left(place.origin.x)
            .top(place.origin.y)
            .w(place.size.width)
            .h(place.size.height)
            .overflow_hidden()
            .bg(background)
            .border_1()
            .border_color(border)
            .when(is_selected, |this| this.border_2())
            .rounded(px(6. * zoom))
            .text_size(px(TEXT_SIZE * zoom))
            .line_height(row)
            .font_buffer(cx)
            .child(
                div()
                    .flex_none()
                    .h(px(DIAGRAM_HEADER_HEIGHT * zoom))
                    .px(inset)
                    .py(px(4. * zoom))
                    .bg(header)
                    .whitespace_nowrap()
                    .child(SharedString::from(table.title.clone())),
            )
            .children(table.columns.iter().map(|column| {
                let kind = format!("{} {}", column.type_name, column.mark());
                h_flex()
                    .flex_none()
                    .h(row)
                    .px(inset)
                    .gap_2()
                    .justify_between()
                    .whitespace_nowrap()
                    .child(div().child(SharedString::from(column.name.clone())))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_color(muted)
                            .child(SharedString::from(kind.trim().to_string())),
                    )
            }))
            .when(table.hidden_columns > 0, |this| {
                this.child(
                    div()
                        .flex_none()
                        .h(row)
                        .px(inset)
                        .text_color(muted)
                        .child(format!("{} more columns", table.hidden_columns)),
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    // Not also the picture behind the box.
                    cx.stop_propagation();
                    window.focus(&this.focus_handle, cx);
                    this.selected = Some(index);
                    this.drag = this.diagram.tables.get(index).map(|table| Drag::Table {
                        index,
                        start: event.position,
                        from: (table.x, table.y),
                    });
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    /// The lines of the foreign keys, below the boxes.
    fn render_relations(&self, cx: &Context<Self>) -> AnyElement {
        let routes: Vec<[(f32, f32); 4]> = self
            .diagram
            .relations
            .iter()
            .filter_map(|relation| self.diagram.route(relation))
            .collect();
        let (offset, zoom) = (self.offset, self.scale());
        let color = cx.theme().colors().text_muted;
        let viewport = self.viewport.clone();
        let fits = self.needs_fit.then(|| cx.weak_entity());
        canvas(
            move |bounds, _, cx| {
                viewport.set(bounds);
                if let Some(view) = fits {
                    // The tab was closed when this fails.
                    cx.defer(move |cx| {
                        view.update(cx, |view, cx| view.fit(cx)).ok();
                    });
                }
            },
            move |bounds, (), window, _| {
                let on_screen = |(x, y): (f32, f32)| {
                    point(
                        bounds.origin.x + offset.x + px(x * zoom),
                        bounds.origin.y + offset.y + px(y * zoom),
                    )
                };
                for [start, first, second, end] in routes {
                    let mut line = PathBuilder::stroke(px(1.));
                    line.move_to(on_screen(start));
                    line.cubic_bezier_to(on_screen(end), on_screen(first), on_screen(second));
                    // The arrow points at the row that the key names.
                    let back = if second.0 < end.0 { -8. } else { 8. };
                    for side in [-4., 4.] {
                        line.move_to(on_screen(end));
                        line.line_to(on_screen((end.0 + back, end.1 + side)));
                    }
                    // A line without any length cannot be drawn, and then it is not.
                    if let Some(path) = line.build().log_err() {
                        window.paint_path(path, color);
                    }
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full()
        .into_any_element()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let is_empty = self.diagram.tables.is_empty();
        let left_out = (self.diagram.left_out > 0).then(|| {
            format!(
                "{} more tables are not drawn. Show the diagram of one table to see its neighbours.",
                self.diagram.left_out
            )
        });
        h_flex()
            .flex_none()
            .w_full()
            .px_2()
            .py_1()
            .gap_2()
            .flex_wrap()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                IconButton::new("diagram-reload", IconName::RotateCw)
                    .aria_label("Reload")
                    .tab_index(0isize)
                    .disabled(self.is_loading)
                    .tooltip(|_, cx| Tooltip::for_action("Reload", &ReloadDiagram, cx))
                    .on_click(cx.listener(|this, _, window, cx| this.load(window, cx))),
            )
            .child(
                IconButton::new("diagram-zoom-out", IconName::Dash)
                    .aria_label("Zoom Out")
                    .tab_index(0isize)
                    .tooltip(|_, cx| Tooltip::for_action("Zoom Out", &DiagramZoomOut, cx))
                    .on_click(
                        cx.listener(|this, _, _, cx| this.set_zoom(this.zoom / ZOOM_STEP, cx)),
                    ),
            )
            .child(
                Label::new(format!("{}%", (self.zoom * 100.).round()))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                IconButton::new("diagram-zoom-in", IconName::Plus)
                    .aria_label("Zoom In")
                    .tab_index(0isize)
                    .tooltip(|_, cx| Tooltip::for_action("Zoom In", &DiagramZoomIn, cx))
                    .on_click(
                        cx.listener(|this, _, _, cx| this.set_zoom(this.zoom * ZOOM_STEP, cx)),
                    ),
            )
            .child(
                IconButton::new("diagram-fit", IconName::Maximize)
                    .aria_label("Fit Content")
                    .tab_index(0isize)
                    .disabled(is_empty)
                    .tooltip(Tooltip::text("Fit Content"))
                    .on_click(cx.listener(|this, _, _, cx| this.fit(cx))),
            )
            .child(
                Button::new("diagram-export", "Export to SVG…")
                    .label_size(LabelSize::Small)
                    .tab_index(0isize)
                    .disabled(is_empty)
                    .tooltip(|_, cx| Tooltip::for_action("Export to SVG", &ExportDiagram, cx))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.export(&ExportDiagram, window, cx)),
                    ),
            )
            .when(self.is_loading, |this| {
                this.child(
                    Label::new("Loading…")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            })
            .children(left_out.map(|text| {
                Label::new(text)
                    .size(LabelSize::Small)
                    .color(Color::Warning)
            }))
            .children(
                self.message
                    .clone()
                    .map(|(color, text)| Label::new(text).size(LabelSize::Small).color(color)),
            )
    }
}

impl EventEmitter<DiagramChanged> for DiagramView {}

impl Focusable for DiagramView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for DiagramView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ide_zoom = ui::utils::ide_zoom(cx);
        let bounds = self.viewport.get();
        // Only the boxes on the screen. Before the first frame nobody knows how large it is.
        let shown: Vec<usize> = self
            .diagram
            .tables
            .iter()
            .enumerate()
            .filter(|(_, table)| {
                let place = self.place(table);
                bounds.size.width <= px(0.)
                    || place.origin.x < bounds.size.width
                        && place.origin.y < bounds.size.height
                        && place.origin.x + place.size.width > px(0.)
                        && place.origin.y + place.size.height > px(0.)
            })
            .map(|(index, _)| index)
            .collect();
        let tables: Vec<AnyElement> = shown
            .into_iter()
            .filter_map(|index| Some(self.render_table(index, self.diagram.tables.get(index)?, cx)))
            .collect();
        let is_empty = self.diagram.tables.is_empty() && !self.is_loading && self.message.is_none();
        v_flex()
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .key_context("DatabaseDiagram")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::export))
            .on_action(cx.listener(|this, _: &ReloadDiagram, window, cx| this.load(window, cx)))
            .on_action(cx.listener(|this, _: &DiagramZoomIn, _, cx| {
                this.set_zoom(this.zoom * ZOOM_STEP, cx)
            }))
            .on_action(cx.listener(|this, _: &DiagramZoomOut, _, cx| {
                this.set_zoom(this.zoom / ZOOM_STEP, cx)
            }))
            .on_action(cx.listener(|this, _: &DiagramNextTable, _, cx| this.select(true, cx)))
            .on_action(cx.listener(|this, _: &DiagramPreviousTable, _, cx| this.select(false, cx)))
            .on_action(cx.listener(|this, _: &DiagramLeft, _, cx| this.step(-1., 0., cx)))
            .on_action(cx.listener(|this, _: &DiagramRight, _, cx| this.step(1., 0., cx)))
            .on_action(cx.listener(|this, _: &DiagramUp, _, cx| this.step(0., -1., cx)))
            .on_action(cx.listener(|this, _: &DiagramDown, _, cx| this.step(0., 1., cx)))
            .on_action(cx.listener(|this, _: &Cancel, _, cx| {
                this.selected = None;
                cx.notify();
            }))
            .child(self.render_toolbar(cx))
            .child(
                div()
                    .id("diagram-picture")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(self.render_relations(cx))
                    .children(tables)
                    .when(is_empty, |this| {
                        this.child(
                            div().p_4().child(
                                Label::new("There is no table to draw.").color(Color::Muted),
                            ),
                        )
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            window.focus(&this.focus_handle, cx);
                            this.selected = None;
                            this.drag = Some(Drag::Picture {
                                start: event.position,
                                from: this.offset,
                            });
                            cx.notify();
                        }),
                    )
                    .on_mouse_move(cx.listener(Self::mouse_move))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.drag = None),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.drag = None),
                    )
                    .on_scroll(cx.listener(Self::scroll)),
            )
    }
}

impl Item for DiagramView {
    type Event = DiagramChanged;

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        self.title()
    }

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Blocks))
    }

    fn to_item_events(_: &Self::Event, emit: &mut dyn FnMut(ItemEvent)) {
        emit(ItemEvent::UpdateTab)
    }
}
