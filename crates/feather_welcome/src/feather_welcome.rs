//! The welcome screen of a window without a project, laid out as in JetBrains IDEs, and the
//! dialog that creates a project.

mod new_project;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Result;
use client::{Client, UserStore, zed_urls};
use db::kvp::KeyValueStore;
use fs::Fs;
use gpui::{
    Anchor, AnyView, ClickEvent, ClipboardItem, Entity, ExternalPaths, FocusHandle, Focusable,
    Global, KeyDownEvent, PromptLevel, ScrollHandle, Subscription, Task, WeakEntity, actions,
};
use ui::{
    ContextMenu, Headline, HeadlineSize, PopoverMenu, PopoverMenuHandle, TintColor, Tooltip,
    WithScrollbar as _, prelude::*, right_click_menu,
};
use ui_input::{ErasedEditorEvent, InputField};
use util::ResultExt as _;
use workspace::{
    AppState, OpenMode, OpenOptions, RecentWorkspace, SerializedWorkspaceLocation, Workspace,
    WorkspaceDb, notifications::DetachAndPromptErr as _, open_new, open_paths,
};
use zed_actions::feather_project::NewProject;

pub use new_project::{NewProjectDialog, ProjectCommand, ProjectRunner, ProjectTemplate};

actions!(
    feather_welcome,
    [
        /// Move to the next control of the welcome screen. The arrow keys walk the projects.
        FocusNext,
        /// Move to the previous control of the welcome screen.
        FocusPrevious
    ]
);

const GUIDE_URL: &str = "https://github.com/Fly-onlyone/FeatherCode/blob/feather/docs/guide/";

const GUIDE_PAGES: [(&str, &str); 6] = [
    ("User Guide", "README.md"),
    ("Your first project", "getting-started/first-project.md"),
    (
        "Coming from a JetBrains IDE",
        "getting-started/coming-from-jetbrains.md",
    ),
    ("Keyboard shortcuts", "the-window/shortcuts.md"),
    ("Tool windows", "the-window/tool-windows.md"),
    ("Run and debug", "run-and-debug/README.md"),
];

/// Set while this crate draws the welcome screen. Without it the first start shows the upstream
/// onboarding.
struct Installed;

impl Global for Installed {}

pub fn init(cx: &mut App) {
    cx.set_global(Installed);
    // Feather: a side window leaves these to its main window.
    workspace::feather_side_windows::pass_on::<NewProject>(cx);
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        workspace.register_action(|workspace, _: &NewProject, window, cx| {
            NewProjectDialog::open(workspace, window, cx);
        });
        let Some(window) = window else {
            return;
        };
        // A window for some tabs closes with the last one.
        if workspace.is_side_window() {
            return;
        }
        let weak_workspace = workspace.weak_handle();
        let app_state = workspace.app_state().clone();
        let project = workspace.project().clone();
        let screen = cx.new(|cx| WelcomeScreen::new(weak_workspace, app_state, window, cx));
        screen.update(cx, |_, cx| {
            cx.subscribe(&project, |screen, _, event, cx| {
                if matches!(
                    event,
                    project::Event::WorktreeAdded(_) | project::Event::WorktreeRemoved(_)
                ) {
                    // The list changes with what this window had open.
                    screen.recent = None;
                    screen.load = None;
                    cx.notify();
                }
            })
            .detach();
        });
        let focus_handle = screen.focus_handle(cx);
        workspace.set_welcome_screen(screen.into(), focus_handle, cx);
    })
    .detach();
}

/// What a start for the first time shows: the welcome screen at "Customize", which asks
/// everything that the onboarding asks.
pub fn show_first_start(app_state: Arc<AppState>, cx: &mut App) -> Task<Result<()>> {
    if !cx.has_global::<Installed>() {
        return onboarding::show_onboarding_view(app_state, cx);
    }
    open_new(Default::default(), app_state, cx, |workspace, _, cx| {
        if let Some(screen) = workspace
            .welcome_screen()
            .and_then(|view: AnyView| view.downcast::<WelcomeScreen>().ok())
        {
            screen.update(cx, |screen, cx| {
                screen.show_page(WelcomePage::Customize, cx)
            });
        }
        let store = KeyValueStore::global(cx);
        db::write_and_log(cx, move || async move {
            store
                .write_kvp(onboarding::FIRST_OPEN.to_string(), "false".to_string())
                .await
        });
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WelcomePage {
    Projects,
    Customize,
    Learn,
}

#[derive(Clone)]
struct RecentProject {
    workspace: RecentWorkspace,
    folders: Vec<PathBuf>,
    name: SharedString,
    path: SharedString,
    branch: Option<SharedString>,
}

impl RecentProject {
    fn matches(&self, query: &str) -> bool {
        query.is_empty()
            || self.name.to_lowercase().contains(query)
            || self.path.to_lowercase().contains(query)
    }
}

/// The letters of the square that stands for a project: the first letters of its first two words.
fn initials(name: &str) -> String {
    name.split(|character: char| !character.is_alphanumeric())
        .filter_map(|word| word.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

/// The branch that is checked out, or the start of the commit when none is.
async fn read_branch(folder: &Path, fs: &dyn Fs) -> Option<SharedString> {
    let dot_git = folder.join(".git");
    let git_folder = if fs.is_dir(&dot_git).await {
        dot_git
    } else {
        // A linked worktree has a file that names its folder.
        let link = fs.load(&dot_git).await.ok()?;
        folder.join(link.strip_prefix("gitdir:")?.trim())
    };
    let head = fs.load(&git_folder.join("HEAD")).await.ok()?;
    let head = head.trim();
    let branch = match head.strip_prefix("ref: refs/heads/") {
        Some(branch) => branch,
        None => head.get(..7)?,
    };
    Some(branch.to_string().into())
}

async fn read_recent_projects(db: WorkspaceDb, fs: Arc<dyn Fs>) -> Result<Vec<RecentProject>> {
    let mut projects = Vec::new();
    for workspace in db.recent_project_workspaces(fs.as_ref()).await? {
        // Remote projects stay in "Open Remote".
        if !matches!(workspace.location, SerializedWorkspaceLocation::Local) {
            continue;
        }
        let folders: Vec<PathBuf> = workspace.paths.ordered_paths().cloned().collect();
        let Some(first) = folders.first() else {
            continue;
        };
        let branch = read_branch(first, fs.as_ref()).await;
        let name = folders
            .iter()
            .filter_map(|folder| folder.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(", ");
        let path = first.to_string_lossy().into_owned();
        projects.push(RecentProject {
            name: if name.is_empty() {
                path.clone().into()
            } else {
                name.into()
            },
            path: path.into(),
            branch,
            folders,
            workspace,
        });
    }
    Ok(projects)
}

pub struct WelcomeScreen {
    workspace: WeakEntity<Workspace>,
    app_state: Arc<AppState>,
    user_store: Entity<UserStore>,
    focus_handle: FocusHandle,
    page: WelcomePage,
    search: Option<Entity<InputField>>,
    recent: Option<Vec<RecentProject>>,
    /// The index of the marked project among those that match the search.
    selected: usize,
    error: Option<SharedString>,
    load: Option<Task<()>>,
    menu_handle: PopoverMenuHandle<ContextMenu>,
    scroll_handle: ScrollHandle,
    _search_subscription: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl WelcomeScreen {
    fn new(
        workspace: WeakEntity<Workspace>,
        app_state: Arc<AppState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let subscriptions = vec![
            cx.observe_global::<settings::SettingsStore>(|_, cx| cx.notify()),
            // The screen as a whole passes the focus on to the search field.
            cx.on_focus(&focus_handle, window, |this, window, cx| {
                if this.page == WelcomePage::Projects
                    && let Some(search) = &this.search
                {
                    let search_focus = search.focus_handle(cx);
                    window.focus(&search_focus, cx);
                }
            }),
        ];
        Self {
            workspace,
            user_store: app_state.user_store.clone(),
            app_state,
            focus_handle,
            page: WelcomePage::Projects,
            search: None,
            recent: None,
            selected: 0,
            error: None,
            load: None,
            menu_handle: Default::default(),
            scroll_handle: ScrollHandle::new(),
            _search_subscription: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn show_page(&mut self, page: WelcomePage, cx: &mut Context<Self>) {
        self.page = page;
        cx.notify();
    }

    pub fn page(&self) -> WelcomePage {
        self.page
    }

    fn search_field(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputField> {
        if let Some(search) = &self.search {
            return search.clone();
        }
        let search = cx.new(|cx| InputField::new(window, cx, "Search projects").tab_index(0));
        let editor = search.read(cx).editor().clone();
        let this = cx.weak_entity();
        self._search_subscription = Some(editor.subscribe(
            Box::new(move |event, _, cx| {
                if event == ErasedEditorEvent::BufferEdited {
                    this.update(cx, |this, cx| {
                        this.selected = 0;
                        cx.notify();
                    })
                    .log_err();
                }
            }),
            window,
            cx,
        ));
        self.search = Some(search.clone());
        search
    }

    fn load_recent_projects(&mut self, cx: &mut Context<Self>) {
        let db = WorkspaceDb::global(cx);
        let fs = self.app_state.fs.clone();
        self.load = Some(cx.spawn(async move |this, cx| {
            let loaded = read_recent_projects(db, fs).await;
            this.update(cx, |this, cx| {
                match loaded {
                    Ok(projects) => this.recent = Some(projects),
                    Err(error) => {
                        this.recent = Some(Vec::new());
                        this.error =
                            Some(format!("The recent projects cannot be read: {error:#}").into());
                    }
                }
                cx.notify();
            })
            .log_err();
        }));
    }

    fn matching_projects(&self, cx: &App) -> Vec<RecentProject> {
        let query = self
            .search
            .as_ref()
            .map(|search| search.read(cx).text(cx).trim().to_lowercase())
            .unwrap_or_default();
        self.recent
            .iter()
            .flatten()
            .filter(|project| project.matches(&query))
            .cloned()
            .collect()
    }

    fn open(&mut self, folders: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        // Opening replaces this workspace, which holds this view.
        window.defer(cx, move |window, cx| {
            let Some(workspace) = workspace.upgrade() else {
                return;
            };
            let task = workspace.update(cx, |workspace, cx| {
                workspace.open_workspace_for_paths(OpenMode::Activate, folders, window, cx)
            });
            task.detach_and_prompt_err("Cannot open the project", window, cx, |_, _, _| None);
        });
    }

    fn open_in_new_window(&self, folders: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
        let options = OpenOptions {
            open_mode: OpenMode::NewWindow,
            ..Default::default()
        };
        open_paths(&folders, self.app_state.clone(), options, cx).detach_and_prompt_err(
            "Cannot open the project",
            window,
            cx,
            |_, _, _| None,
        );
    }

    /// Asks first, and removes only the entry of the list.
    fn remove_from_recent(
        &mut self,
        project: RecentProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(
            PromptLevel::Info,
            &format!(
                "Remove \u{201c}{}\u{201d} from the recent projects?",
                project.name
            ),
            Some("The folder and its files stay."),
            &["Remove", "Cancel"],
            cx,
        );
        let db = WorkspaceDb::global(cx);
        let fs = self.app_state.fs.clone();
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let removed = db
                .delete_recent_workspace_group(&project.workspace, fs.as_ref())
                .await;
            this.update(cx, |this, cx| {
                if let Err(error) = removed {
                    this.error = Some(format!("Cannot remove the project: {error:#}").into());
                }
                this.recent = None;
                this.load = None;
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        // A focused button answers Enter itself.
        let is_in_list = self.page == WelcomePage::Projects
            && (self.focus_handle.is_focused(window)
                || self
                    .search
                    .as_ref()
                    .is_some_and(|search| search.focus_handle(cx).contains_focused(window, cx)));
        let project = self.matching_projects(cx).into_iter().nth(self.selected);
        match project {
            Some(project) if is_in_list => self.open(project.folders, window, cx),
            _ => cx.propagate(),
        }
    }

    fn move_selection(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let is_searching = self
            .search
            .as_ref()
            .is_some_and(|search| search.focus_handle(cx).contains_focused(window, cx));
        if self.page != WelcomePage::Projects || !is_searching {
            if forward {
                window.focus_next(cx);
            } else {
                window.focus_prev(cx);
            }
            return;
        }
        let count = self.matching_projects(cx).len();
        if count == 0 {
            return;
        }
        self.selected = if forward {
            (self.selected + 1) % count
        } else {
            (self.selected + count - 1) % count
        };
        self.scroll_handle.scroll_to_item(self.selected);
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let opens_menu = key == "menu" || (key == "f10" && event.keystroke.modifiers.shift);
        if opens_menu && self.page == WelcomePage::Projects {
            self.menu_handle.show(window, cx);
            cx.stop_propagation();
        }
    }

    fn sign_in(&mut self, _: &onboarding::SignIn, window: &mut Window, cx: &mut Context<Self>) {
        let client = Client::global(cx);
        window
            .spawn(cx, async move |cx| {
                client
                    .sign_in_with_optional_connect(true, &cx)
                    .await
                    .log_err();
            })
            .detach();
    }

    fn render_navigation(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let pages = [
            (WelcomePage::Projects, "Projects"),
            (WelcomePage::Customize, "Customize"),
            (WelcomePage::Learn, "Learn"),
        ];
        v_flex()
            .flex_none()
            .w_56()
            .h_full()
            .p_3()
            .gap_1()
            .border_r_1()
            .border_color(cx.theme().colors().border_variant)
            .bg(cx.theme().colors().panel_background)
            .child(
                h_flex()
                    .gap_2()
                    .pb_3()
                    .child(
                        gpui::img("images/feather_logo.png")
                            .size(rems(2.))
                            .flex_none(),
                    )
                    .child(Label::new("Feather")),
            )
            .children(pages.into_iter().map(|(page, label)| {
                Button::new(label, label)
                    .full_width()
                    .toggle_state(self.page == page)
                    .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                    .tab_index(0isize)
                    .on_click(cx.listener(move |this, _, _, cx| this.show_page(page, cx)))
            }))
    }

    fn render_project_menu(
        &self,
        project: &RecentProject,
        cx: &mut Context<Self>,
    ) -> impl Fn(&mut Window, &mut App) -> Entity<ContextMenu> + 'static + use<> {
        let this = cx.weak_entity();
        let project = project.clone();
        move |window, cx| {
            let this = this.clone();
            let project = project.clone();
            ContextMenu::build(window, cx, move |menu, _, _| {
                let new_window = (this.clone(), project.folders.clone());
                let folders = project.folders.clone();
                let shown = project.folders.first().cloned();
                menu.entry("Open in New Window", None, move |window, cx| {
                    let (this, folders) = new_window.clone();
                    this.update(cx, |this, cx| this.open_in_new_window(folders, window, cx))
                        .log_err();
                })
                .entry("Copy Path", None, move |_, cx| {
                    let paths = folders
                        .iter()
                        .map(|folder| folder.to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("\n");
                    cx.write_to_clipboard(ClipboardItem::new_string(paths));
                })
                .entry("Show in Explorer", None, move |_, cx| {
                    if let Some(folder) = &shown {
                        cx.reveal_path(folder);
                    }
                })
                .separator()
                .entry("Remove from Recent Projects", None, move |window, cx| {
                    let project = project.clone();
                    this.update(cx, |this, cx| this.remove_from_recent(project, window, cx))
                        .log_err();
                })
            })
        }
    }

    fn render_project(
        &self,
        index: usize,
        project: RecentProject,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_selected = index == self.selected;
        let hash = project.path.bytes().fold(0u32, |hash, byte| {
            hash.wrapping_mul(31).wrapping_add(u32::from(byte))
        });
        let color = cx.theme().players().color_for_participant(hash).cursor;
        let selected_background = cx.theme().colors().ghost_element_selected;
        let hover_background = cx.theme().colors().ghost_element_hover;
        let button_menu = self.render_project_menu(&project, cx);
        let row_menu = self.render_project_menu(&project, cx);
        let RecentProject {
            folders,
            name,
            path,
            branch,
            ..
        } = project;

        // The button of the menu lies beside the part that opens, not in it, so that a click on
        // the button does not open the project as well.
        let opener = h_flex()
            .id(("recent-project", index))
            .debug_selector(|| format!("RECENT-{name}"))
            .flex_1()
            .min_w_0()
            .gap_3()
            .cursor_pointer()
            .child(
                h_flex()
                    .flex_none()
                    .size(rems(2.))
                    .justify_center()
                    .rounded_md()
                    .bg(color.opacity(0.3))
                    .child(Label::new(initials(&name)).size(LabelSize::Small)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(Label::new(name).truncate())
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Label::new(path)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate(),
                            )
                            .when_some(branch, |this, branch| {
                                this.child(
                                    h_flex()
                                        .flex_none()
                                        .gap_1()
                                        .child(
                                            Icon::new(IconName::GitBranch)
                                                .size(IconSize::XSmall)
                                                .color(Color::Muted),
                                        )
                                        .child(
                                            Label::new(branch)
                                                .size(LabelSize::Small)
                                                .color(Color::Muted),
                                        ),
                                )
                            }),
                    ),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.selected = index;
                this.open(folders.clone(), window, cx);
            }));
        let menu_button = PopoverMenu::new(("recent-project-menu", index))
            .when(is_selected, |this| {
                this.with_handle(self.menu_handle.clone())
            })
            .trigger_with_tooltip(
                IconButton::new(("recent-project-more", index), IconName::Ellipsis)
                    .tab_index(0isize)
                    .aria_label("Project Actions"),
                Tooltip::text("Project Actions"),
            )
            .anchor(Anchor::TopRight)
            .menu(move |window, cx| Some(button_menu(window, cx)));
        let row = h_flex()
            .id(("recent-project-row", index))
            .w_full()
            .px_3()
            .py_2()
            .gap_3()
            .rounded_md()
            .when(is_selected, |this| this.bg(selected_background))
            .when(!is_selected, |this| {
                this.hover(|style| style.bg(hover_background))
            })
            .child(opener)
            .child(menu_button);

        right_click_menu(("recent-project-context", index))
            .trigger(move |_, _, _| row)
            .menu(row_menu)
            .into_any_element()
    }

    fn render_projects(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let search = self.search_field(window, cx);
        let projects = self.matching_projects(cx);
        self.selected = self.selected.min(projects.len().saturating_sub(1));
        let is_loading = self.recent.is_none();
        let has_none = self.recent.as_ref().is_some_and(Vec::is_empty);
        let rows: Vec<_> = projects
            .into_iter()
            .enumerate()
            .map(|(index, project)| self.render_project(index, project, cx))
            .collect();

        v_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(search))
                    .child(
                        Button::new("new-project", "New Project")
                            .style(ButtonStyle::Filled)
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.workspace
                                    .update(cx, |workspace, cx| {
                                        NewProjectDialog::open(workspace, window, cx)
                                    })
                                    .log_err();
                            })),
                    )
                    .child(
                        Button::new("open-project", "Open")
                            .style(ButtonStyle::Outlined)
                            .tab_index(0isize)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(workspace::Open::default()), cx)
                            }),
                    )
                    .child(
                        Button::new("clone-repository", "Clone Repository")
                            .style(ButtonStyle::Outlined)
                            .tab_index(0isize)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(git::Clone), cx)
                            }),
                    ),
            )
            .when_some(self.error.clone(), |this, error| {
                this.child(Label::new(error).color(Color::Error))
            })
            .when(!is_loading && has_none, |this| {
                this.child(
                    v_flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap_1()
                        .child(
                            Label::new("Create a new project to start from scratch.")
                                .color(Color::Muted),
                        )
                        .child(
                            Label::new("Open existing project from disk or version control.")
                                .color(Color::Muted),
                        )
                        .child(
                            Label::new("Drop files here to open")
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                )
            })
            .when(!has_none, |this| {
                this.child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(
                            v_flex()
                                .id("recent-projects")
                                .size_full()
                                .gap_1()
                                .overflow_y_scroll()
                                .track_scroll(&self.scroll_handle)
                                .children(rows),
                        )
                        .vertical_scrollbar_for(&self.scroll_handle, window, cx),
                )
            })
    }

    fn render_customize(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let choices = onboarding::render_customize_page(&self.user_store, cx);
        v_flex()
            .id("welcome-customize")
            .flex_1()
            .h_full()
            .min_w_0()
            .overflow_y_scroll()
            .p_8()
            .child(
                v_flex()
                    .w_full()
                    .max_w(rems(48.))
                    .gap_6()
                    .child(
                        h_flex()
                            .justify_between()
                            .child(Headline::new("Customize").size(HeadlineSize::Small))
                            .child(
                                Button::new("customize-done", "Done")
                                    .style(ButtonStyle::Filled)
                                    .tab_index(0isize)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_page(WelcomePage::Projects, cx)
                                    })),
                            ),
                    )
                    .child(choices),
            )
    }

    fn render_learn(&self) -> impl IntoElement + use<> {
        v_flex()
            .flex_1()
            .h_full()
            .p_8()
            .gap_2()
            .items_start()
            .child(Headline::new("Learn").size(HeadlineSize::Small))
            .children(GUIDE_PAGES.into_iter().map(|(label, page)| {
                Button::new(page, label)
                    .end_icon(
                        Icon::new(IconName::ArrowUpRight)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .tab_index(0isize)
                    .on_click(move |_, _, cx| cx.open_url(&format!("{GUIDE_URL}{page}")))
            }))
    }
}

impl Focusable for WelcomeScreen {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for WelcomeScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.recent.is_none() && self.load.is_none() {
            self.load_recent_projects(cx);
        }
        let page = match self.page {
            WelcomePage::Projects => self.render_projects(window, cx).into_any_element(),
            WelcomePage::Customize => self.render_customize(cx).into_any_element(),
            WelcomePage::Learn => self.render_learn().into_any_element(),
        };
        h_flex()
            .size_full()
            .items_start()
            .image_cache(gpui::retain_all("welcome-screen"))
            .key_context("FeatherWelcome menu")
            .track_focus(&self.focus_handle)
            .bg(cx.theme().colors().editor_background)
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(|this, _: &menu::SelectNext, window, cx| {
                this.move_selection(true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, window, cx| {
                this.move_selection(false, window, cx)
            }))
            .on_action(|_: &FocusNext, window, cx| window.focus_next(cx))
            .on_action(|_: &FocusPrevious, window, cx| window.focus_prev(cx))
            .on_action(cx.listener(Self::sign_in))
            .on_action(|_: &onboarding::OpenAccount, _, cx| cx.open_url(&zed_urls::account_url(cx)))
            .on_action(cx.listener(|this, _: &onboarding::Finish, _, cx| {
                this.show_page(WelcomePage::Projects, cx)
            }))
            .on_key_down(cx.listener(Self::key_down))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.open(paths.paths().to_vec(), window, cx)
            }))
            .child(self.render_navigation(cx))
            .child(page)
    }
}

#[cfg(test)]
mod tests;
