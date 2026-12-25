//! The background image: a picture behind the code and the tool windows, and one for the window
//! without an open file. `theme` paints them. This crate reads the settings, loads the pictures
//! and has the dialog.

mod dialog;
mod picture;
#[cfg(test)]
mod tests;

use std::{
    path::PathBuf,
    sync::{Arc, Weak},
};

use fs::Fs;
use gpui::{
    App, AppContext as _, Context, Entity, Global, RenderImage, SharedString, Subscription, Task,
    WeakEntity, Window, WindowId,
};
use project::{Project, WorktreeId, trusted_worktrees::TrustedWorktrees};
use settings::{
    BackgroundImageContent, BackgroundImageFill, BackgroundImagePlace, BackgroundImagesContent,
    SettingsContent, SettingsStore,
};
use theme::{Backdrop, BackdropFill, BackdropPlace, BackdropSide, WindowBackdrops};
use util::ResultExt as _;
use workspace::{
    MultiWorkspace, MultiWorkspaceEvent, Toast, Workspace, notifications::NotificationId,
};

use picture::Location;

const DEFAULT_OPACITY: u32 = 15;

pub fn init(cx: &mut App) {
    // Also a window with tabs of another one. One with a single tool window does not paint them.
    cx.observe_new(|_: &mut MultiWorkspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        let window_id = window.window_handle().window_id();
        let multi_workspace = cx.entity();
        let images = cx.new(|cx| WindowImages::new(&multi_workspace, window, cx));
        cx.default_global::<ImagesOfWindows>()
            .0
            .insert(window_id, images);
    })
    .detach();
    cx.observe_new(|workspace: &mut Workspace, _, _| dialog::register(workspace))
        .detach();
    cx.on_window_closed(|cx, window_id| {
        cx.default_global::<ImagesOfWindows>().0.remove(&window_id);
        theme::set_window_backdrops(window_id, WindowBackdrops::default(), cx);
    })
    .detach();
}

/// Which of the two images.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Slot {
    EditorAndTools,
    EmptyFrame,
}

impl Slot {
    const ALL: [Self; 2] = [Self::EditorAndTools, Self::EmptyFrame];

    fn index(self) -> usize {
        match self {
            Self::EditorAndTools => 0,
            Self::EmptyFrame => 1,
        }
    }

    fn of(self, images: &BackgroundImagesContent) -> Option<&BackgroundImageContent> {
        match self {
            Self::EditorAndTools => images.editor_and_tools.as_ref(),
            Self::EmptyFrame => images.empty_frame.as_ref(),
        }
    }

    /// Writes the image into the content of a settings file, or takes it out.
    fn write(self, image: Option<&BackgroundImage>, settings: &mut SettingsContent) {
        let images = settings.project.background_image.get_or_insert_default();
        let content = image.map(BackgroundImage::to_content);
        match self {
            Self::EditorAndTools => images.editor_and_tools = content,
            Self::EmptyFrame => images.empty_frame = content,
        }
        if images.editor_and_tools.is_none() && images.empty_frame.is_none() {
            settings.project.background_image = None;
        }
    }
}

/// One image as the settings describe it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BackgroundImage {
    /// A path or an address on the web. Empty for no image.
    pub image: String,
    /// From 0 to 100.
    pub opacity: u32,
    pub fill: BackgroundImageFill,
    pub place: BackgroundImagePlace,
    pub mirror_horizontally: bool,
    pub mirror_vertically: bool,
}

impl Default for BackgroundImage {
    fn default() -> Self {
        Self::from_content(&BackgroundImageContent::default())
    }
}

impl BackgroundImage {
    fn from_content(content: &BackgroundImageContent) -> Self {
        Self {
            image: content
                .image
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_string(),
            opacity: content.opacity.unwrap_or(DEFAULT_OPACITY).min(100),
            fill: content.fill.unwrap_or_default(),
            place: content.place.unwrap_or_default(),
            mirror_horizontally: content.mirror_horizontally.unwrap_or_default(),
            mirror_vertically: content.mirror_vertically.unwrap_or_default(),
        }
    }

    fn to_content(&self) -> BackgroundImageContent {
        BackgroundImageContent {
            image: Some(self.image.clone()),
            opacity: Some(self.opacity),
            fill: Some(self.fill),
            place: Some(self.place),
            mirror_horizontally: Some(self.mirror_horizontally),
            mirror_vertically: Some(self.mirror_vertically),
        }
    }

    fn is_shown(&self) -> bool {
        !self.image.is_empty() && self.opacity > 0
    }

    fn backdrop_fill(&self) -> BackdropFill {
        match self.fill {
            BackgroundImageFill::Once => BackdropFill::Once,
            BackgroundImageFill::Scale => BackdropFill::Scale,
            BackgroundImageFill::Tile => BackdropFill::Tile,
        }
    }

    fn backdrop_place(&self) -> BackdropPlace {
        let (row, column) = place_in_grid(self.place);
        BackdropPlace {
            horizontal: side(column),
            vertical: side(row),
        }
    }
}

/// The nine places from the top left to the bottom right.
pub(crate) const PLACES: [BackgroundImagePlace; 9] = [
    BackgroundImagePlace::TopLeft,
    BackgroundImagePlace::Top,
    BackgroundImagePlace::TopRight,
    BackgroundImagePlace::Left,
    BackgroundImagePlace::Center,
    BackgroundImagePlace::Right,
    BackgroundImagePlace::BottomLeft,
    BackgroundImagePlace::Bottom,
    BackgroundImagePlace::BottomRight,
];

/// The row and the column of a place, from 0 to 2.
pub(crate) fn place_in_grid(place: BackgroundImagePlace) -> (usize, usize) {
    let index = PLACES
        .iter()
        .position(|candidate| *candidate == place)
        .unwrap_or(4);
    (index / 3, index % 3)
}

fn side(position: usize) -> BackdropSide {
    match position {
        0 => BackdropSide::Start,
        1 => BackdropSide::Middle,
        _ => BackdropSide::End,
    }
}

/// The image in the settings of the user.
pub(crate) fn user_image(slot: Slot, cx: &App) -> BackgroundImage {
    cx.global::<SettingsStore>()
        .merged_settings()
        .project
        .background_image
        .as_ref()
        .and_then(|images| slot.of(images))
        .map(BackgroundImage::from_content)
        .unwrap_or_default()
}

/// The image in the settings of a project, when they name one. An empty name says that the
/// project has none, whatever the user has. The rest does not come from the user's settings, so
/// that a project looks the same for everybody.
pub(crate) fn project_image(
    slot: Slot,
    worktree_id: WorktreeId,
    cx: &App,
) -> Option<BackgroundImage> {
    let (_, content) = cx
        .global::<SettingsStore>()
        .local_settings(worktree_id)
        .find(|(path, _)| path.is_empty())?;
    let content = slot.of(content.background_image.as_ref()?)?;
    content.image.as_ref()?;
    Some(BackgroundImage::from_content(content))
}

pub(crate) fn is_trusted(project: &Entity<Project>, worktree_id: WorktreeId, cx: &mut App) -> bool {
    let Some(trusted_worktrees) = TrustedWorktrees::try_get_global(cx) else {
        return true;
    };
    let worktree_store = project.read(cx).worktree_store();
    trusted_worktrees.update(cx, |trusted_worktrees, cx| {
        trusted_worktrees.can_trust(&worktree_store, worktree_id, cx)
    })
}

/// An image that is to be shown and where it comes from, or the reason why it cannot be shown.
type Wanted = Option<Result<(Location, BackgroundImage), SharedString>>;

/// The first project of the window that names an image wins over the settings of the user.
fn wanted_image(slot: Slot, project: &Entity<Project>, cx: &mut App) -> Wanted {
    let worktrees: Vec<(WorktreeId, PathBuf)> = project
        .read(cx)
        .visible_worktrees(cx)
        .map(|worktree| {
            let worktree = worktree.read(cx);
            (worktree.id(), worktree.abs_path().to_path_buf())
        })
        .collect();
    let of_a_project = worktrees.into_iter().find_map(|(worktree_id, root)| {
        Some((project_image(slot, worktree_id, cx)?, worktree_id, root))
    });
    let (image, location) = match of_a_project {
        Some((image, worktree_id, root)) => {
            if !image.is_shown() {
                return None;
            }
            let is_trusted = is_trusted(project, worktree_id, cx);
            let location = picture::locate(&image.image, Some(&root), is_trusted);
            (image, location)
        }
        None => {
            let image = user_image(slot, cx);
            if !image.is_shown() {
                return None;
            }
            let location = picture::locate(&image.image, None, true);
            (image, location)
        }
    };
    Some(location.map(|location| (location, image)))
}

#[derive(Default)]
struct ImagesOfWindows(collections::HashMap<WindowId, Entity<WindowImages>>);

impl Global for ImagesOfWindows {}

/// Counts up when the pictures have to be read again, because one may have changed on the disk or
/// on the web.
#[derive(Default)]
struct Generation(usize);

impl Global for Generation {}

fn generation(cx: &App) -> usize {
    cx.try_global::<Generation>()
        .map_or(0, |generation| generation.0)
}

pub(crate) fn read_pictures_again(cx: &mut App) {
    cx.default_global::<Generation>().0 += 1;
}

/// The pictures that are in use, so that windows with the same image share its pixels.
#[derive(Default)]
struct PreparedPictures(Vec<(Location, BackgroundImage, usize, Weak<RenderImage>)>);

impl Global for PreparedPictures {}

impl PreparedPictures {
    fn find(
        location: &Location,
        image: &BackgroundImage,
        generation: usize,
        cx: &mut App,
    ) -> Option<Arc<RenderImage>> {
        let pictures = &mut cx.default_global::<Self>().0;
        pictures.retain(|(_, _, _, picture)| picture.strong_count() > 0);
        pictures
            .iter()
            .find(|(known, known_image, known_generation, _)| {
                known == location && known_image == image && *known_generation == generation
            })
            .and_then(|(_, _, _, picture)| picture.upgrade())
    }
}

/// Keeps the images of one window as the settings want them.
struct WindowImages {
    multi_workspace: WeakEntity<MultiWorkspace>,
    wanted: [Wanted; 2],
    generation: usize,
    load: Task<()>,
    _subscriptions: [Subscription; 3],
}

impl WindowImages {
    fn new(
        multi_workspace: &Entity<MultiWorkspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = [
            cx.observe_global_in::<SettingsStore>(window, |this, window, cx| {
                this.refresh(window, cx)
            }),
            cx.observe_global_in::<Generation>(window, |this, window, cx| this.refresh(window, cx)),
            cx.subscribe_in(
                multi_workspace,
                window,
                |this, _, event: &MultiWorkspaceEvent, window, cx| {
                    if matches!(event, MultiWorkspaceEvent::ActiveWorkspaceChanged { .. }) {
                        this.refresh(window, cx);
                    }
                },
            ),
        ];
        // The window is still being built.
        cx.defer_in(window, |this, window, cx| this.refresh(window, cx));
        Self {
            multi_workspace: multi_workspace.downgrade(),
            wanted: [None, None],
            generation: generation(cx),
            load: Task::ready(()),
            _subscriptions: subscriptions,
        }
    }

    fn workspace(&self, cx: &App) -> Option<Entity<Workspace>> {
        let multi_workspace = self.multi_workspace.upgrade()?;
        Some(multi_workspace.read(cx).workspace().clone())
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace(cx) else {
            return;
        };
        let project = workspace.read(cx).project().clone();
        let wanted = Slot::ALL.map(|slot| wanted_image(slot, &project, cx));
        let generation = generation(cx);
        if wanted == self.wanted && generation == self.generation {
            return;
        }
        let is_fresh = generation != self.generation;
        self.wanted = wanted.clone();
        self.generation = generation;
        if wanted.iter().all(Option::is_none) {
            self.load = Task::ready(());
            show(WindowBackdrops::default(), window, cx);
            return;
        }

        let fs = <dyn Fs>::global(cx);
        let http_client = cx.http_client();
        self.load = cx.spawn_in(window, async move |this, cx| {
            let mut pictures = [None, None];
            let mut problems: Vec<SharedString> = Vec::new();
            for (picture, wanted) in pictures.iter_mut().zip(wanted) {
                let (location, image) = match wanted {
                    None => continue,
                    Some(Err(problem)) => {
                        problems.push(problem);
                        continue;
                    }
                    Some(Ok(wanted)) => wanted,
                };
                let known = cx
                    .update(|_, cx| PreparedPictures::find(&location, &image, generation, cx))
                    .ok()
                    .flatten();
                let (fill, place) = (image.backdrop_fill(), image.backdrop_place());
                let prepared = match known {
                    Some(known) => known,
                    None => {
                        let loaded = cx
                            .background_spawn({
                                let (fs, http_client) = (fs.clone(), http_client.clone());
                                let (location, image) = (location.clone(), image.clone());
                                async move {
                                    let pixels =
                                        picture::load(&location, is_fresh, fs, http_client).await?;
                                    Ok::<_, SharedString>(Arc::new(picture::prepare(
                                        pixels,
                                        &image,
                                        picture::SMALLEST_TILE,
                                    )))
                                }
                            })
                            .await;
                        let prepared = match loaded {
                            Ok(prepared) => prepared,
                            Err(problem) => {
                                problems.push(problem);
                                continue;
                            }
                        };
                        let shared = Arc::downgrade(&prepared);
                        cx.update(|_, cx| {
                            cx.default_global::<PreparedPictures>()
                                .0
                                .push((location, image, generation, shared));
                        })
                        .log_err();
                        prepared
                    }
                };
                *picture = Some(Backdrop {
                    picture: prepared,
                    fill,
                    place,
                });
            }
            this.update_in(cx, |this, window, cx| {
                let [editor_and_tools, empty_frame] = pictures;
                show(
                    WindowBackdrops {
                        editor_and_tools,
                        empty_frame,
                    },
                    window,
                    cx,
                );
                this.tell(problems, cx);
            })
            .log_err();
        });
    }

    fn tell(&self, mut problems: Vec<SharedString>, cx: &mut Context<Self>) {
        problems.dedup();
        let Some(workspace) = self.workspace(cx).filter(|_| !problems.is_empty()) else {
            return;
        };
        struct BackgroundImageProblem;
        let message = format!("The background image is not shown. {}", problems.join(" "));
        log::warn!("{message}");
        workspace.update(cx, |workspace, cx| {
            workspace.show_toast(
                Toast::new(NotificationId::unique::<BackgroundImageProblem>(), message),
                cx,
            );
        });
    }
}

/// Puts the pictures into the window and takes those that nobody uses any more off the graphics
/// card.
fn show(backdrops: WindowBackdrops, window: &mut Window, cx: &mut App) {
    let window_id = window.window_handle().window_id();
    let previous = theme::window_backdrops(window_id, cx).cloned();
    theme::set_window_backdrops(window_id, backdrops, cx);
    let Some(previous) = previous else {
        return;
    };
    let pictures = [previous.editor_and_tools, previous.empty_frame]
        .into_iter()
        .flatten()
        .map(|backdrop| backdrop.picture);
    for picture in pictures {
        if Arc::strong_count(&picture) == 1 {
            cx.drop_image(picture, Some(window));
        }
    }
}
