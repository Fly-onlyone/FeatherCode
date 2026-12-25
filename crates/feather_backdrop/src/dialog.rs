//! The dialog "Background Image", laid out like the one of a JetBrains IDE.

use std::{cell::Cell, path::PathBuf, rc::Rc, sync::Arc, time::Duration};

use editor::{Editor, EditorEvent};
use fs::Fs;
use gpui::{
    Bounds, ContentMask, Context, Corners, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, MouseButton, MouseDownEvent, MouseMoveEvent, PathPromptOptions, Pixels, RenderImage,
    Role, ScrollHandle, Subscription, Task, WeakEntity, Window, canvas,
};
use image::RgbaImage;
use project::{Project, Worktree};
use settings::{BackgroundImageFill, BackgroundImagePlace};
use ui::{
    Metrics, ModalFooter, ModalHeader, ScrollAxes, Scrollbars, SwitchField, ToggleButtonGroup,
    ToggleButtonSimple, ToggleState, WithScrollbar, field_shape, focus_ring_color, prelude::*,
};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};
use zed_actions::feather_backdrop::{
    MoveDown, MoveFarDown, MoveFarUp, MoveLeft, MoveRight, MoveUp, SetBackgroundImage,
    SetBackgroundImageTo,
};

use crate::{
    BackgroundImage, PLACES, Slot, is_trusted,
    picture::{self, Location},
    place_in_grid, project_image, read_pictures_again, user_image,
};

const WIDTH_REMS: f32 = 38.;
const PREVIEW_WIDTH: Pixels = px(480.);
const PREVIEW_HEIGHT: Pixels = px(200.);
const SMALLEST_PREVIEW_HEIGHT_REMS: f32 = 6.;
/// What the rest of the dialog and the space around it take of the height of the window.
const HEIGHT_BESIDE_PREVIEW_REMS: f32 = 35.;
const SMALLEST_PREVIEW_TILE: u32 = 64;
/// While the user still types.
const FILE_DELAY: Duration = Duration::from_millis(250);
/// Longer, so that half an address asks no server.
const WEB_DELAY: Duration = Duration::from_millis(1000);
const FAR: u32 = 10;

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &SetBackgroundImage, window, cx| {
        open(workspace, None, window, cx);
    });
    workspace.register_action(|workspace, action: &SetBackgroundImageTo, window, cx| {
        open(workspace, Some(action.path.clone()), window, cx);
    });
}

fn open(
    workspace: &mut Workspace,
    picture: Option<PathBuf>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    let fs = workspace.app_state().fs.clone();
    workspace.toggle_modal(window, cx, move |window, cx| {
        BackgroundImageDialog::new(project, fs, picture, window, cx)
    });
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Draft {
    pub image: BackgroundImage,
    pub only_this_project: bool,
}

pub(crate) enum Source {
    Empty,
    Loading,
    Failed(SharedString),
    /// As small as it is in the preview.
    Ready(Arc<RgbaImage>),
}

pub(crate) struct BackgroundImageDialog {
    project: Entity<Project>,
    /// The folder whose settings "This project only" means.
    worktree: Option<WeakEntity<Worktree>>,
    fs: Arc<dyn Fs>,
    slot: Slot,
    initial: [Draft; 2],
    pub(crate) drafts: [Draft; 2],
    pub(crate) sources: [Source; 2],
    loads: [Task<()>; 2],
    pub(crate) path_editor: Entity<Editor>,
    preview: Option<Arc<RenderImage>>,
    error: Option<SharedString>,
    is_saving: bool,
    pub(crate) opacity_focus: FocusHandle,
    pub(crate) place_focus: FocusHandle,
    slider_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub(crate) scroll_handle: ScrollHandle,
    _subscriptions: [Subscription; 2],
}

impl BackgroundImageDialog {
    pub(crate) fn new(
        project: Entity<Project>,
        fs: Arc<dyn Fs>,
        picture: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let worktree = project.read(cx).visible_worktrees(cx).find(|worktree| {
            let worktree = worktree.read(cx);
            worktree.is_local() && !worktree.is_single_file()
        });
        let worktree_id = worktree.as_ref().map(|worktree| worktree.read(cx).id());
        let initial = Slot::ALL.map(|slot| {
            match worktree_id.and_then(|worktree_id| project_image(slot, worktree_id, cx)) {
                Some(image) => Draft {
                    image,
                    only_this_project: true,
                },
                None => Draft {
                    image: user_image(slot, cx),
                    only_this_project: false,
                },
            }
        });
        let slot = Slot::EditorAndTools;
        let mut drafts = initial.clone();
        if let Some(picture) = picture
            && let Some(draft) = drafts.get_mut(slot.index())
        {
            draft.image.image = picture.to_string_lossy().into_owned();
        }
        let text = drafts
            .get(slot.index())
            .map(|draft| draft.image.image.clone())
            .unwrap_or_default();
        let path_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Path of a picture, or its address on the web", window, cx);
            editor.set_text(text, window, cx);
            editor
        });
        let subscriptions = [
            cx.subscribe_in(
                &path_editor,
                window,
                |this, _, event: &EditorEvent, window, cx| {
                    if matches!(event, EditorEvent::BufferEdited) {
                        this.path_edited(window, cx);
                    }
                },
            ),
            cx.on_release_in(window, |this, window, cx| {
                if let Some(preview) = this.preview.take() {
                    cx.drop_image(preview, Some(window));
                }
            }),
        ];
        let mut this = Self {
            project,
            worktree: worktree.map(|worktree| worktree.downgrade()),
            fs,
            slot,
            initial,
            drafts,
            sources: [Source::Empty, Source::Empty],
            loads: [Task::ready(()), Task::ready(())],
            path_editor,
            preview: None,
            error: None,
            is_saving: false,
            opacity_focus: cx.focus_handle().tab_stop(true).tab_index(0),
            place_focus: cx.focus_handle().tab_stop(true).tab_index(0),
            slider_bounds: Rc::new(Cell::new(Bounds::default())),
            scroll_handle: ScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        for slot in Slot::ALL {
            this.load(slot, Duration::ZERO, window, cx);
        }
        this
    }

    fn draft(&self) -> &Draft {
        &self.drafts[self.slot.index()]
    }

    fn update_draft(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        update: impl FnOnce(&mut Draft),
    ) {
        update(&mut self.drafts[self.slot.index()]);
        self.error = None;
        self.update_preview(window, cx);
    }

    fn path_edited(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.path_editor.read(cx).text(cx).trim().to_string();
        if self.draft().image.image == text {
            return;
        }
        let delay = if text.contains("://") {
            WEB_DELAY
        } else {
            FILE_DELAY
        };
        self.update_draft(window, cx, |draft| draft.image.image = text);
        self.load(self.slot, delay, window, cx);
    }

    fn select(&mut self, slot: Slot, window: &mut Window, cx: &mut Context<Self>) {
        if self.slot == slot {
            return;
        }
        self.slot = slot;
        let text = self.draft().image.image.clone();
        self.path_editor
            .update(cx, |editor, cx| editor.set_text(text, window, cx));
        self.update_preview(window, cx);
    }

    /// Where the picture of a draft is, in the settings that it goes to.
    fn location(
        &self,
        slot: Slot,
        cx: &mut Context<Self>,
    ) -> Option<Result<Location, SharedString>> {
        let draft = &self.drafts[slot.index()];
        if draft.image.image.is_empty() {
            return None;
        }
        let worktree = draft
            .only_this_project
            .then(|| self.worktree.as_ref()?.upgrade())
            .flatten();
        let Some(worktree) = worktree else {
            return Some(picture::locate(&draft.image.image, None, true));
        };
        let (worktree_id, root) = {
            let worktree = worktree.read(cx);
            (worktree.id(), worktree.abs_path())
        };
        let is_trusted = is_trusted(&self.project, worktree_id, cx);
        Some(picture::locate(&draft.image.image, Some(&root), is_trusted))
    }

    fn load(&mut self, slot: Slot, delay: Duration, window: &mut Window, cx: &mut Context<Self>) {
        let (source, load) = match self.location(slot, cx) {
            None => (Source::Empty, Task::ready(())),
            Some(Err(problem)) => (Source::Failed(problem), Task::ready(())),
            Some(Ok(location)) => {
                let screen_width = f32::from(window.viewport_size().width) * window.scale_factor();
                let factor = f32::from(PREVIEW_WIDTH) / screen_width.max(1.);
                let fs = self.fs.clone();
                let http_client = cx.http_client();
                let load = cx.spawn_in(window, async move |this, cx| {
                    if !delay.is_zero() {
                        cx.background_executor().timer(delay).await;
                    }
                    let loaded = cx
                        .background_spawn(async move {
                            picture::load(&location, false, fs, http_client)
                                .await
                                .map(|picture| Arc::new(picture::thumbnail(picture, factor)))
                        })
                        .await;
                    this.update_in(cx, |this, window, cx| {
                        this.sources[slot.index()] = match loaded {
                            Ok(picture) => Source::Ready(picture),
                            Err(problem) => Source::Failed(problem),
                        };
                        if this.slot == slot {
                            this.update_preview(window, cx);
                        }
                    })
                    .log_err();
                });
                (Source::Loading, load)
            }
        };
        self.sources[slot.index()] = source;
        self.loads[slot.index()] = load;
        if self.slot == slot {
            self.update_preview(window, cx);
        }
    }

    fn update_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let preview = match &self.sources[self.slot.index()] {
            Source::Ready(picture) => Some(Arc::new(picture::prepare(
                (**picture).clone(),
                &self.draft().image,
                SMALLEST_PREVIEW_TILE,
            ))),
            Source::Empty | Source::Loading | Source::Failed(_) => None,
        };
        if let Some(previous) = std::mem::replace(&mut self.preview, preview) {
            cx.drop_image(previous, Some(window));
        }
        cx.notify();
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let chosen = match paths.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Ok(None)) | Err(_) => None,
                Ok(Err(error)) => {
                    this.update(cx, |this, cx| {
                        this.error =
                            Some(format!("The file dialog did not open: {error:#}").into());
                        cx.notify();
                    })
                    .log_err();
                    None
                }
            };
            let Some(path) = chosen else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                let text = path.to_string_lossy().into_owned();
                this.path_editor
                    .update(cx, |editor, cx| editor.set_text(text, window, cx));
            })
            .log_err();
        })
        .detach();
    }

    pub(crate) fn set_only_this_project(
        &mut self,
        only_this_project: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_draft(window, cx, |draft| {
            draft.only_this_project = only_this_project;
        });
        // The same text can be fine in one place and refused in the other.
        self.load(self.slot, Duration::ZERO, window, cx);
    }

    fn change_opacity(
        &mut self,
        change: impl FnOnce(u32) -> u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_draft(window, cx, |draft| {
            draft.image.opacity = change(draft.image.opacity).min(100);
        });
    }

    fn opacity_from_pointer(&mut self, x: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        let bounds = self.slider_bounds.get();
        if bounds.size.width <= px(0.) {
            return;
        }
        let share = ((x - bounds.left()) / bounds.size.width).clamp(0., 1.);
        self.change_opacity(|_| (share * 100.).round() as u32, window, cx);
    }

    fn move_place(
        &mut self,
        rows: isize,
        columns: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (row, column) = place_in_grid(self.draft().image.place);
        let step = |position: usize, by: isize| position.saturating_add_signed(by).min(2);
        if let Some(place) = PLACES.get(step(row, rows) * 3 + step(column, columns)) {
            self.set_place(*place, window, cx);
        }
    }

    fn set_place(
        &mut self,
        place: BackgroundImagePlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_draft(window, cx, |draft| draft.image.place = place);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    pub(crate) fn confirm(
        &mut self,
        _: &menu::Confirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for slot in Slot::ALL {
            let index = slot.index();
            if self.drafts[index] == self.initial[index] {
                continue;
            }
            if let Source::Failed(problem) = &self.sources[index] {
                let problem = problem.clone();
                self.select(slot, window, cx);
                self.error = Some(problem);
                cx.notify();
                return;
            }
        }
        self.save(window, cx);
    }

    /// Takes the image of the open tab away, in the settings that it comes from.
    pub(crate) fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drafts = self.initial.clone();
        self.drafts[self.slot.index()].image.image.clear();
        self.save(window, cx);
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_saving {
            return;
        }
        let worktree = self.worktree.as_ref().and_then(WeakEntity::upgrade);
        let root = worktree
            .as_ref()
            .map(|worktree| worktree.read(cx).abs_path());
        // What goes into the settings of the user and of the project. `None` takes the image out.
        let mut of_the_user: Vec<(Slot, Option<BackgroundImage>)> = Vec::new();
        let mut of_the_project: Vec<(Slot, Option<BackgroundImage>)> = Vec::new();
        for slot in Slot::ALL {
            let index = slot.index();
            let (draft, initial) = (&self.drafts[index], &self.initial[index]);
            if draft == initial {
                continue;
            }
            let has_image = !draft.image.image.is_empty();
            if draft.only_this_project {
                // A project without an image has to say so when the user has one.
                let is_needed = has_image || !user_image(slot, cx).image.is_empty();
                let mut image = draft.image.clone();
                if let Some(root) = &root
                    && let Ok(inside) = std::path::Path::new(&image.image).strip_prefix(root)
                {
                    image.image = inside.to_string_lossy().replace('\\', "/");
                }
                of_the_project.push((slot, is_needed.then_some(image)));
            } else {
                of_the_user.push((slot, has_image.then(|| draft.image.clone())));
                if initial.only_this_project {
                    of_the_project.push((slot, None));
                }
            }
        }

        let written_for_the_user = (!of_the_user.is_empty()).then(|| {
            settings::update_settings_file_with_completion(
                self.fs.clone(),
                cx,
                move |settings, _| {
                    for (slot, image) in &of_the_user {
                        slot.write(image.as_ref(), settings);
                    }
                },
            )
        });
        let written_for_the_project =
            worktree
                .filter(|_| !of_the_project.is_empty())
                .map(|worktree| {
                    settings_ui::update_project_settings(
                        &self.project,
                        &worktree,
                        move |settings, _| {
                            for (slot, image) in &of_the_project {
                                slot.write(image.as_ref(), settings);
                            }
                        },
                        cx,
                    )
                });
        self.is_saving = true;
        self.error = None;
        cx.spawn_in(window, async move |this, cx| {
            let mut problem = None;
            for written in [written_for_the_user, written_for_the_project]
                .into_iter()
                .flatten()
            {
                match written.await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => problem = Some(format!("{error:#}")),
                    Err(_) => problem = Some("the settings are being closed".to_string()),
                }
            }
            this.update(cx, |this, cx| {
                this.is_saving = false;
                match problem {
                    Some(problem) => {
                        this.error = Some(format!("The settings were not saved: {problem}").into());
                        cx.notify();
                    }
                    None => {
                        read_pictures_again(cx);
                        cx.emit(DismissEvent);
                    }
                }
            })
            .log_err();
        })
        .detach();
        cx.notify();
    }

    fn render_label(label: &'static str) -> impl IntoElement {
        div()
            .w(rems(7.))
            .flex_none()
            .child(Label::new(label).size(LabelSize::Small))
    }

    fn render_path(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let metrics = Metrics::get(cx);
        let focus_handle = self
            .path_editor
            .focus_handle(cx)
            .tab_index(0)
            .tab_stop(true);
        h_flex()
            .w_full()
            .gap_2()
            .child(Self::render_label("Image"))
            .child(
                field_shape(
                    h_flex().track_focus(&focus_handle),
                    focus_handle.is_focused(window),
                    cx,
                )
                .flex_1()
                .min_w_0()
                .min_h(metrics.control_height.rems())
                .px(metrics.control_inset.rems())
                .child(div().flex_1().min_w_0().child(self.path_editor.clone())),
            )
            .child(
                Button::new("browse-background-image", "Browse…")
                    .for_dialog()
                    .style(ButtonStyle::Outlined)
                    .tab_index(0_isize)
                    .on_click(cx.listener(|this, _, window, cx| this.browse(window, cx))),
            )
    }

    fn render_opacity(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let opacity = self.draft().image.opacity;
        let colors = cx.theme().colors();
        let (track_color, value_color) = (colors.border, colors.text_accent);
        let ring_color = if self.opacity_focus.is_focused(window) {
            focus_ring_color(cx)
        } else {
            gpui::transparent_black()
        };
        let share = opacity as f32 / 100.;
        let slider_bounds = self.slider_bounds.clone();
        h_flex()
            .w_full()
            .gap_2()
            .child(Self::render_label("Opacity"))
            .child(
                div()
                    .id("background-image-opacity")
                    .key_context("FeatherBackgroundImageValue")
                    .track_focus(&self.opacity_focus)
                    .role(Role::Slider)
                    .aria_label("Opacity")
                    .aria_numeric_value(f64::from(opacity))
                    .aria_min_numeric_value(0.)
                    .aria_max_numeric_value(100.)
                    .flex_1()
                    .h_6()
                    .px_2()
                    .rounded_sm()
                    .border_1()
                    .border_color(ring_color)
                    .cursor_pointer()
                    .on_action(cx.listener(|this, _: &MoveLeft, window, cx| {
                        this.change_opacity(|opacity| opacity.saturating_sub(1), window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &MoveDown, window, cx| {
                        this.change_opacity(|opacity| opacity.saturating_sub(1), window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &MoveRight, window, cx| {
                        this.change_opacity(|opacity| opacity + 1, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &MoveUp, window, cx| {
                        this.change_opacity(|opacity| opacity + 1, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &MoveFarDown, window, cx| {
                        this.change_opacity(|opacity| opacity.saturating_sub(FAR), window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &MoveFarUp, window, cx| {
                        this.change_opacity(|opacity| opacity + FAR, window, cx)
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            window.focus(&this.opacity_focus, cx);
                            this.opacity_from_pointer(event.position.x, window, cx);
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                        if event.pressed_button == Some(MouseButton::Left) {
                            this.opacity_from_pointer(event.position.x, window, cx);
                        }
                    }))
                    .child(
                        div()
                            .relative()
                            .size_full()
                            .child(
                                canvas(
                                    move |bounds, _, _| slider_bounds.set(bounds),
                                    |_, _, _, _| {},
                                )
                                .absolute()
                                .size_full(),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top(px(9.))
                                    .w_full()
                                    .h(px(4.))
                                    .rounded_full()
                                    .bg(track_color),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top(px(9.))
                                    .w(relative(share))
                                    .h(px(4.))
                                    .rounded_full()
                                    .bg(value_color),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .left(relative(share))
                                    .ml(px(-6.))
                                    .top(px(5.))
                                    .size(px(12.))
                                    .rounded_full()
                                    .bg(value_color),
                            ),
                    ),
            )
            .child(
                div().w(rems(3.)).flex_none().child(
                    Label::new(format!("{opacity} %"))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                ),
            )
    }

    fn render_fill(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let fills = [
            (BackgroundImageFill::Once, "One Copy"),
            (BackgroundImageFill::Scale, "Scale"),
            (BackgroundImageFill::Tile, "Tile"),
        ];
        let selected = fills
            .iter()
            .position(|(fill, _)| *fill == self.draft().image.fill)
            .unwrap_or_default();
        h_flex()
            .w_full()
            .gap_2()
            .child(Self::render_label("Fill"))
            .child(
                ToggleButtonGroup::single_row(
                    "background-image-fill",
                    fills.map(|(fill, label)| {
                        ToggleButtonSimple::new(
                            label,
                            cx.listener(move |this, _, window, cx| {
                                this.update_draft(window, cx, |draft| draft.image.fill = fill);
                            }),
                        )
                    }),
                )
                .selected_index(selected)
                .tab_index(&mut 0),
            )
    }

    fn render_place(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let current = self.draft().image.place;
        let colors = cx.theme().colors();
        let (border, selected) = (colors.border, colors.text_accent);
        let hover = colors.element_hover;
        let ring_color = if self.place_focus.is_focused(window) {
            focus_ring_color(cx)
        } else {
            gpui::transparent_black()
        };
        let rows = PLACES.chunks(3).enumerate().map(|(row, places)| {
            h_flex()
                .gap_1()
                .children(places.iter().enumerate().map(|(column, place)| {
                    let place = *place;
                    div()
                        .id(("background-image-place", row * 3 + column))
                        .w_6()
                        .h_4()
                        .rounded_xs()
                        .border_1()
                        .border_color(border)
                        .cursor_pointer()
                        .when(place == current, |this| this.bg(selected))
                        .when(place != current, |this| {
                            this.hover(move |style| style.bg(hover))
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            window.focus(&this.place_focus, cx);
                            this.set_place(place, window, cx);
                        }))
                }))
        });
        let grid = v_flex()
            .id("background-image-places")
            .key_context("FeatherBackgroundImageValue")
            .track_focus(&self.place_focus)
            .role(Role::RadioGroup)
            .aria_label("Place")
            .aria_value(place_name(current))
            .p_1()
            .gap_1()
            .rounded_sm()
            .border_1()
            .border_color(ring_color)
            .on_action(cx.listener(|this, _: &MoveLeft, window, cx| {
                this.move_place(0, -1, window, cx);
            }))
            .on_action(cx.listener(|this, _: &MoveRight, window, cx| {
                this.move_place(0, 1, window, cx);
            }))
            .on_action(cx.listener(|this, _: &MoveUp, window, cx| {
                this.move_place(-1, 0, window, cx);
            }))
            .on_action(cx.listener(|this, _: &MoveDown, window, cx| {
                this.move_place(1, 0, window, cx);
            }))
            .children(rows);
        h_flex()
            .w_full()
            .gap_2()
            .child(Self::render_label("Place"))
            .child(grid)
            .child(
                Label::new(place_name(current))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
    }

    fn render_switches(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let draft = self.draft();
        v_flex()
            .w_full()
            .gap_2()
            .child(
                SwitchField::new(
                    "mirror-background-image-horizontally",
                    Some("Mirror left and right"),
                    None,
                    draft.image.mirror_horizontally,
                    cx.listener(|this, state: &ToggleState, window, cx| {
                        let is_on = *state == ToggleState::Selected;
                        this.update_draft(window, cx, |draft| {
                            draft.image.mirror_horizontally = is_on;
                        });
                    }),
                )
                .tab_index(0),
            )
            .child(
                SwitchField::new(
                    "mirror-background-image-vertically",
                    Some("Mirror top and bottom"),
                    None,
                    draft.image.mirror_vertically,
                    cx.listener(|this, state: &ToggleState, window, cx| {
                        let is_on = *state == ToggleState::Selected;
                        this.update_draft(window, cx, |draft| {
                            draft.image.mirror_vertically = is_on;
                        });
                    }),
                )
                .tab_index(0),
            )
            .children(self.worktree.is_some().then(|| {
                SwitchField::new(
                    "background-image-of-this-project",
                    Some("This project only"),
                    Some("The image is kept in the settings of the project.".into()),
                    draft.only_this_project,
                    cx.listener(|this, state: &ToggleState, window, cx| {
                        this.set_only_this_project(*state == ToggleState::Selected, window, cx);
                    }),
                )
                .tab_index(0)
            }))
    }

    /// The window in small: the background of the editor, the picture and some code.
    fn render_preview(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let rem_size = window.rem_size();
        let height = (window.viewport_size().height - rem_size * HEIGHT_BESIDE_PREVIEW_REMS)
            .max(rem_size * SMALLEST_PREVIEW_HEIGHT_REMS)
            .min(PREVIEW_HEIGHT);
        let colors = cx.theme().colors();
        let image = &self.draft().image;
        let (fill, place) = (image.backdrop_fill(), image.backdrop_place());
        let picture = self.preview.clone();
        let hint = match &self.sources[self.slot.index()] {
            Source::Empty => Some(("No image".into(), Color::Muted)),
            Source::Loading => Some(("Loading…".into(), Color::Muted)),
            Source::Failed(problem) => Some((problem.clone(), Color::Error)),
            Source::Ready(_) => None,
        };
        let code = [
            "fn main() {",
            "    let names = [\"Ada\", \"Grace\"];",
            "    for name in names {",
            "        println!(\"Hello, {name}!\");",
            "    }",
            "}",
        ];
        div()
            .id("background-image-preview")
            .debug_selector(|| "background-image-preview".into())
            .relative()
            .flex_none()
            .w(PREVIEW_WIDTH)
            .max_w_full()
            .h(height)
            .overflow_hidden()
            .border_1()
            .border_color(colors.border)
            .bg(colors.editor_background)
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let Some(picture) = picture else {
                            return;
                        };
                        let picture_size = picture.size(0).map(|length| px(length.0 as f32));
                        let copies =
                            theme::picture_copies(fill, place, bounds, picture_size, bounds);
                        window.with_content_mask(Some(ContentMask { bounds }), |window| {
                            for copy in copies {
                                window
                                    .paint_image(
                                        copy,
                                        copy,
                                        Corners::default(),
                                        picture.clone(),
                                        0,
                                        false,
                                    )
                                    .log_err();
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(match hint {
                Some((hint, color)) => h_flex()
                    .size_full()
                    .p_4()
                    .justify_center()
                    .child(Label::new(hint).size(LabelSize::Small).color(color))
                    .into_any_element(),
                None => v_flex()
                    .p_4()
                    .children(code.map(|line| {
                        Label::new(line)
                            .size(LabelSize::Small)
                            .buffer_font(cx)
                            .single_line()
                    }))
                    .into_any_element(),
            })
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        ToggleButtonGroup::single_row(
            "background-image-tabs",
            [
                (Slot::EditorAndTools, "Editor and Tools"),
                (Slot::EmptyFrame, "Empty Frame"),
            ]
            .map(|(slot, label)| {
                ToggleButtonSimple::new(
                    label,
                    cx.listener(move |this, _, window, cx| this.select(slot, window, cx)),
                )
            }),
        )
        .selected_index(self.slot.index())
        .tab_index(&mut 0)
    }
}

fn place_name(place: BackgroundImagePlace) -> &'static str {
    match place {
        BackgroundImagePlace::TopLeft => "Top left",
        BackgroundImagePlace::Top => "Top",
        BackgroundImagePlace::TopRight => "Top right",
        BackgroundImagePlace::Left => "Left",
        BackgroundImagePlace::Center => "Center",
        BackgroundImagePlace::Right => "Right",
        BackgroundImagePlace::BottomLeft => "Bottom left",
        BackgroundImagePlace::Bottom => "Bottom",
        BackgroundImagePlace::BottomRight => "Bottom right",
    }
}

impl EventEmitter<DismissEvent> for BackgroundImageDialog {}
impl ModalView for BackgroundImageDialog {}

impl Focusable for BackgroundImageDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.path_editor.focus_handle(cx)
    }
}

impl Render for BackgroundImageDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        // Copies side by side have no place.
        let has_place = self.draft().image.fill != BackgroundImageFill::Tile;
        let form = v_flex()
            .w_full()
            .flex_none()
            .px(metrics.dialog_inset_x.rems())
            .pb(metrics.dialog_inset_y.rems())
            .gap_3()
            .child(self.render_tabs(cx))
            .child(self.render_path(window, cx))
            .child(self.render_opacity(window, cx))
            .child(self.render_fill(cx))
            .children(has_place.then(|| self.render_place(window, cx)))
            .child(self.render_switches(cx))
            .child(self.render_preview(window, cx))
            .children(
                self.error
                    .clone()
                    .map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
            );
        // Only the form scrolls, so that the title and the buttons stay in a low window.
        let body = div()
            .relative()
            .w_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                v_flex()
                    .id("background-image-body")
                    .debug_selector(|| "background-image-body".into())
                    .w_full()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .child(form),
            )
            .custom_scrollbars(
                Scrollbars::always_visible(ScrollAxes::Vertical)
                    .id("background-image-scrollbar")
                    .tracked_scroll_handle(&self.scroll_handle),
                window,
                cx,
            );
        v_flex()
            .id("background-image-dialog")
            .key_context("FeatherBackgroundImage")
            .w(rems(WIDTH_REMS))
            .max_w(window.viewport_size().width - window.rem_size() * 2.)
            .max_h(modal_max_height(window))
            .elevation_3(cx)
            .overflow_hidden()
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|_, _: &menu::SelectNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &menu::SelectPrevious, window, cx| window.focus_prev(cx)))
            .child(
                ModalHeader::new()
                    .headline("Background Image")
                    .show_dismiss_button(true),
            )
            .child(body)
            .child(
                ModalFooter::new()
                    .start_slot(
                        Button::new("clear-background-image", "Clear and Close")
                            .for_dialog()
                            .tab_index(0_isize)
                            .disabled(self.is_saving)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.clear(window, cx);
                            })),
                    )
                    .end_slot(
                        h_flex()
                            .gap(metrics.dialog_button_gap.rems())
                            .child(
                                Button::new("cancel-background-image", "Cancel")
                                    .for_dialog()
                                    .tab_index(0_isize)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.cancel(&menu::Cancel, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("save-background-image", "OK")
                                    .for_dialog()
                                    .style(ButtonStyle::Filled)
                                    .tab_index(0_isize)
                                    .disabled(self.is_saving)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.confirm(&menu::Confirm, window, cx);
                                    })),
                            ),
                    ),
            )
    }
}
