use feather_background::{BackgroundAgentState, BackgroundRequest, UNKNOWN_JOBS, is_limit_pause};
use feather_update::AvailableRelease;
use gpui::{
    Action, Anchor, AnyView, AvailableSpace, Bounds, Entity, FocusHandle, FontWeight, Hsla, Role,
    Stateful, WeakEntity, anchored, canvas, img, point, size, transparent_black,
};
use semver::Version;
use std::{cell::Cell, rc::Rc};
use ui::{
    ButtonLike, ContextMenu, Metrics, PopoverMenu, PopoverMenuHandle, ProgressBar, Switch,
    ToggleState, Tooltip, WithScrollbar as _, focus_ring, hover_state_layer, prelude::*,
    tooltip_container,
};
use util::ResultExt as _;

use super::{
    Activity, Loadable, Page, ShowProjects, ShowTools, StartSearch, TrayPopup, VersionChange,
};
use crate::{backend::OpenTarget, installation::RunningSession, projects::Project};

/// Tab stops with the same index follow the order in which they are drawn.
const TAB_INDEX: isize = 0;
const LOGO: &str = "images/feather_logo.png";
/// The least height of a row, in pixels at the usual font size.
const ROW_HEIGHT: f32 = 58.;

/// What a row stands for. Its focus and its menu stay with it when the list changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RowKey {
    Ide,
    Agent(u64),
    /// The head of the projects, which folds them.
    Section,
    Project(Vec<std::path::PathBuf>),
    OlderVersion(Version),
}

/// A row that the arrow keys reach.
#[derive(Clone)]
pub(super) struct Row {
    key: RowKey,
    main: FocusHandle,
    more: FocusHandle,
    menu: PopoverMenuHandle<ContextMenu>,
    texts: RowTexts,
    /// Its place in the list that scrolls, if it is in one.
    item: Option<usize>,
}

impl Row {
    #[cfg(test)]
    pub(super) fn key(&self) -> &RowKey {
        &self.key
    }

    pub(super) fn focus_handle(&self) -> &FocusHandle {
        &self.main
    }

    #[cfg(test)]
    pub(super) fn text_bounds(&self) -> Bounds<Pixels> {
        self.texts.0.get().bounds
    }

    pub(super) fn is_focused_by(&self, focused: &FocusHandle) -> bool {
        self.main == *focused || self.more == *focused
    }

    pub(super) fn item(&self) -> Option<usize> {
        self.item
    }

    pub(super) fn show_menu(&self, window: &mut Window, cx: &mut App) {
        self.menu.show(window, cx);
    }

    #[cfg(test)]
    pub(super) fn is_menu_open(&self) -> bool {
        self.menu.is_deployed()
    }

    /// Returns whether it was open.
    pub(super) fn close_menu(&self, cx: &mut App) -> bool {
        let was_open = self.menu.is_deployed();
        if was_open {
            self.menu.hide(cx);
        }
        was_open
    }
}

impl Render for TrayPopup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ui_font = theme_settings::setup_ui_font(window, cx);
        let looks_idle = self.looks_idle();
        let inset = Metrics::get(cx).popup_inset.rems();
        let previous_rows = std::mem::take(&mut self.rows);
        let content = match self.activity.clone() {
            Activity::Idle | Activity::Opening { is_slow: false } => {
                let query = self.query(cx);
                match self.page {
                    Page::Tools => self.render_tools(&previous_rows, None, &query, window, cx),
                    Page::Projects => self.render_projects(&previous_rows, &query, window, cx),
                    Page::Settings => vec![self.render_settings(cx)],
                }
            }
            Activity::Downloading { version, fraction } => {
                self.render_tools(&previous_rows, Some((version, fraction)), "", window, cx)
            }
            Activity::Opening { is_slow: true } => vec![Self::render_work(
                "Opening Feather…".to_string(),
                "Its window appears in a moment. After a long rest in the background it takes \
                 longer.",
                false,
                cx,
            )],
            Activity::Confirm(change) => vec![Self::render_question(&change, cx)],
            Activity::WaitingForIde => vec![Self::render_work(
                "Waiting for Feather to close…".to_string(),
                "Feather may ask about unsaved files. Nothing is changed if you cancel there.",
                true,
                cx,
            )],
            Activity::WaitingForAgents(count) => vec![self.render_waiting_for_agents(count, cx)],
            Activity::ConfirmUninstall => vec![Self::render_uninstall_question(cx)],
            Activity::Starting => vec![Self::render_work(
                "Starting the installer…".to_string(),
                "This window closes in a moment.",
                false,
                cx,
            )],
            Activity::Stopped(reason) => vec![Self::render_stopped(reason, cx)],
        };

        v_flex()
            .id("feather-tray")
            .key_context(super::KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::focus_next))
            .on_action(cx.listener(Self::focus_previous))
            .on_action(cx.listener(Self::dismiss))
            .on_action(cx.listener(Self::show_tools))
            .on_action(cx.listener(Self::show_projects))
            .on_action(cx.listener(Self::start_search))
            .on_action(cx.listener(Self::show_menu))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .size_full()
            .p(inset)
            .gap(inset)
            .font(ui_font)
            .text_ui(cx)
            .text_color(cx.theme().colors().text)
            .bg(cx.theme().colors().background)
            .border_1()
            .border_color(cx.theme().colors().border)
            .child(self.render_header(cx))
            .when(looks_idle, |this| this.child(self.render_bar(cx)))
            .child(v_flex().flex_1().min_h_0().gap(inset).children(content))
    }
}

impl TrayPopup {
    fn looks_idle(&self) -> bool {
        matches!(
            self.activity,
            Activity::Idle | Activity::Opening { is_slow: false }
        )
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .flex_none()
            .h(rems_from_px(40_f32))
            .px_2()
            .gap_2()
            .justify_between()
            .child(
                h_flex()
                    .gap_2()
                    .child(logo(28.))
                    .child(Headline::new("Feather").size(HeadlineSize::Small)),
            )
            .when(self.looks_idle(), |this| {
                this.child(
                    IconButton::new("tray-settings", IconName::Settings)
                        .size(ButtonSize::Large)
                        .toggle_state(self.page == Page::Settings)
                        .aria_label("Settings")
                        .tooltip(Tooltip::text("Settings"))
                        .tab_index(TAB_INDEX)
                        .on_click(cx.listener(|this, _, _, cx| this.show_page(Page::Settings, cx))),
                )
            })
            .into_any_element()
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .flex_none()
            .h(rems_from_px(44_f32))
            .px(Metrics::get(cx).popup_inset.rems())
            .gap_1()
            .rounded_lg()
            .bg(card_color(cx))
            .child(self.render_tab(
                Page::Tools,
                "Tools",
                "Switch to tools",
                "Ctrl+1",
                &ShowTools,
                cx,
            ))
            .child(self.render_tab(
                Page::Projects,
                "Projects",
                "Switch to projects",
                "Ctrl+2",
                &ShowProjects,
                cx,
            ))
            .map(|this| match &self.search {
                Some(search) => this
                    .child(div().flex_1().min_w_0().child(search.field.clone()))
                    .child(
                        IconButton::new("close-search", IconName::Close)
                            .size(ButtonSize::Large)
                            .aria_label("Close Search")
                            .tooltip(Tooltip::text("Close Search"))
                            .tab_index(TAB_INDEX)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_search(window, cx);
                            })),
                    ),
                None => this
                    .child(div().flex_1())
                    .when(self.page != Page::Settings, |this| {
                        this.child(
                            IconButton::new("search", IconName::MagnifyingGlass)
                                .size(ButtonSize::Large)
                                .aria_label("Search")
                                .tooltip(Tooltip::for_action_title("Search", &StartSearch))
                                .tab_index(TAB_INDEX)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.start_search(&StartSearch, window, cx);
                                })),
                        )
                    }),
            })
            .into_any_element()
    }

    fn render_tab(
        &self,
        page: Page,
        title: &'static str,
        tooltip: &'static str,
        shortcut: &'static str,
        action: &dyn Action,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_selected = self.page == page;
        let underline = if is_selected {
            cx.theme().colors().text_accent
        } else {
            transparent_black()
        };
        let ring = focus_ring(cx);
        h_flex()
            .id(title)
            .flex_none()
            .h_full()
            .px_2()
            .border_b_2()
            .border_color(underline)
            .role(Role::Tab)
            .aria_label(title)
            .aria_selected(is_selected)
            .aria_keyshortcuts(shortcut)
            .tab_index(TAB_INDEX)
            .cursor_pointer()
            .focus_visible(move |style| style.shadow(vec![ring]))
            .tooltip(Tooltip::for_action_title(tooltip, action))
            .on_click(cx.listener(move |this, _, _, cx| this.show_page(page, cx)))
            .child(Label::new(title).color(if is_selected {
                Color::Default
            } else {
                Color::Muted
            }))
            .into_any_element()
    }

    /// The row of `key`, with the focus and the menu that it had in the last drawing.
    fn row(&mut self, previous_rows: &[Row], key: RowKey, item: Option<usize>, cx: &App) -> Row {
        let tab_stop = || cx.focus_handle().tab_index(TAB_INDEX).tab_stop(true);
        let mut row = previous_rows
            .iter()
            .find(|row| row.key == key)
            .cloned()
            .unwrap_or_else(|| Row {
                main: tab_stop(),
                more: tab_stop(),
                menu: PopoverMenuHandle::default(),
                texts: RowTexts::default(),
                item,
                key,
            });
        row.item = item;
        self.rows.push(row.clone());
        row
    }

    fn newer_release(&self) -> Option<AvailableRelease> {
        let installed_version = self.installed_version.loaded()?;
        feather_update::newer_release(self.releases.loaded()?, installed_version).cloned()
    }

    fn older_releases(&self) -> Vec<AvailableRelease> {
        let Some(installed_version) = self.installed_version.loaded() else {
            return Vec::new();
        };
        self.releases
            .loaded()
            .into_iter()
            .flatten()
            .filter(|release| {
                release.version < *installed_version
                    && !feather_update::is_same_version(&release.version, installed_version)
            })
            .cloned()
            .collect()
    }

    /// The installed IDE and the running sessions, or the older versions. `download` is the version that
    /// is on its way, and the part of it that has arrived.
    fn render_tools(
        &mut self,
        previous_rows: &[Row],
        download: Option<(Version, Option<f32>)>,
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if self.shows_older_versions && download.is_none() {
            return vec![self.render_older_versions(previous_rows, query, window, cx)];
        }
        let shows_ide = matches_query(query, &["Feather"]);
        let sessions: Vec<RunningSession> = if download.is_some() {
            Vec::new()
        } else {
            self.running_sessions
                .iter()
                .filter(|RunningSession { agent, .. }| {
                    matches_query(query, &[&agent.session, &agent.agent, &agent.project])
                })
                .cloned()
                .collect()
        };
        if !shows_ide && sessions.is_empty() {
            return vec![render_note(
                format!("No tool matches “{query}”.").into(),
                Color::Muted,
                cx,
            )];
        }

        let mut cards = Vec::new();
        if shows_ide {
            let notes = self.render_update_notes(download.as_ref(), cx);
            cards.push(
                card(cx)
                    .flex_none()
                    .child(section_title("Installed"))
                    .child(self.render_ide_row(previous_rows, download.as_ref(), cx))
                    .children(notes)
                    .children(self.render_problem())
                    .into_any_element(),
            );
        }
        if !sessions.is_empty() {
            let rows = sessions
                .iter()
                .enumerate()
                .map(|(index, session)| self.render_session(previous_rows, index, session, cx))
                .collect::<Vec<_>>();
            cards.push(
                card(cx)
                    .min_h(rems_from_px(104_f32))
                    .child(section_title("Running Sessions"))
                    .child(
                        v_flex()
                            .id("agents")
                            .min_h_0()
                            .children(rows)
                            .vertical_scrollbar_for(&self.list_scroll, window, cx),
                    )
                    .into_any_element(),
            );
        }
        cards
    }

    fn render_ide_row(
        &mut self,
        previous_rows: &[Row],
        download: Option<&(Version, Option<f32>)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_installed = self.installed_version.loaded().is_some();
        let is_downloading = download.is_some();
        let can_open = is_installed && !is_downloading;
        let newer_release = self.newer_release().filter(|_| !is_downloading);
        let version_line: SharedString = match &self.installed_version {
            Loadable::Loading => "Looking for the installed version…".into(),
            Loadable::Loaded(version) => format!("Version {version}").into(),
            Loadable::Failed(error) => error.clone(),
        };
        let status_line: Option<SharedString> = match (download, &self.releases) {
            (Some((version, _)), _) => Some(format!("Downloading Feather {version}…").into()),
            _ if !is_installed => None,
            (None, Loadable::Loading) => Some("Checking for updates…".into()),
            // Told below the row, with the reason.
            (None, Loadable::Failed(_)) => None,
            (None, Loadable::Loaded(_)) => Some(match &newer_release {
                Some(release) => format!("{} is available", release.version).into(),
                None => "Up to date".into(),
            }),
        };
        let lines = std::iter::once(version_line.clone())
            .chain(status_line.clone())
            .collect::<Vec<_>>();

        let is_running = self.ide_is_running;
        let icon = div()
            .relative()
            .flex_none()
            .child(logo(40.))
            .when(is_running, |this| {
                this.child(
                    div()
                        .id("running")
                        .absolute()
                        .right(px(-2.))
                        .bottom(px(-2.))
                        .size(rems_from_px(13_f32))
                        .rounded_full()
                        .border_2()
                        .border_color(card_color(cx))
                        .bg(cx.theme().status().success)
                        .role(Role::Image)
                        .aria_label("Feather is running")
                        .tooltip(Tooltip::text("Feather is running")),
                )
            });
        let tip = self.ide_texts.tip("Feather".into(), lines.clone());
        let text = self.ide_texts.render("Feather".into(), None, lines, None);
        let row = can_open.then(|| self.row(previous_rows, RowKey::Ide, None, cx));
        let main = match &row {
            Some(row) => {
                let mut label = format!("Open Feather, {version_line}");
                if is_running {
                    label.push_str(", running");
                }
                if let Some(status_line) = &status_line {
                    label.push_str(", ");
                    label.push_str(status_line);
                }
                row_button("ide-row", &row.main, label, cx)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open(OpenTarget::Ide, window, cx);
                    }))
                    .when_some(tip, |this, tip| this.tooltip(tip))
                    .child(icon)
                    .child(text)
                    .into_any_element()
            }
            None => h_flex()
                .id("ide-row")
                .flex_1()
                .min_w_0()
                .gap_3()
                .px_2()
                .py_1()
                .when_some(tip, |this, tip| this.tooltip(tip))
                .child(icon)
                .child(text)
                .into_any_element(),
        };

        row_frame("ide-frame", cx)
            .child(main)
            .when_some(newer_release, |this, release| {
                let version = release.version.clone();
                this.child(
                    Button::new("update", "Update")
                        .style(ButtonStyle::Filled)
                        .size(ButtonSize::Large)
                        .aria_label(format!("Update to version {version}"))
                        .tooltip(Tooltip::text(format!("Update to {version}")))
                        .tab_index(TAB_INDEX)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.ask_to_change(release.clone(), window, cx);
                        })),
                )
            })
            .when(is_downloading, |this| {
                this.child(Self::render_cancel_button("Cancel", cx))
            })
            .when_some(row, |this, row| this.child(self.render_ide_menu(&row, cx)))
            .into_any_element()
    }

    fn render_ide_menu(&self, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let popup = cx.weak_entity();
        let has_older_versions = !self.older_releases().is_empty();
        render_more(
            row,
            "ide-menu",
            "Feather",
            move |window, cx| {
                build_menu(window, cx, |menu| {
                    let menu = menu_entry(menu, "Open", &popup, |popup, window, cx| {
                        popup.open(OpenTarget::Ide, window, cx);
                    });
                    let menu = menu_entry(menu, "IDE Settings", &popup, |popup, window, cx| {
                        popup.open(OpenTarget::IdeSettings, window, cx);
                    });
                    let menu = menu_entry(menu, "Show in Explorer", &popup, |popup, window, cx| {
                        popup.open(OpenTarget::InstallFolder, window, cx);
                    });
                    let menu = menu_entry(menu, "Check for Updates", &popup, |popup, _, cx| {
                        popup.fetch_releases_again(cx);
                    });
                    let menu = menu.when(has_older_versions, |menu| {
                        menu_entry(menu, "Older Versions…", &popup, |popup, window, cx| {
                            popup.set_shows_older_versions(true, window, cx);
                        })
                    });
                    menu_entry(
                        menu.separator(),
                        "Uninstall…",
                        &popup,
                        |popup, window, cx| popup.ask_to_uninstall(window, cx),
                    )
                })
            },
            cx,
        )
    }

    /// What there is to say below the row of the IDE.
    fn render_update_notes(
        &self,
        download: Option<&(Version, Option<f32>)>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut notes = Vec::new();
        let note = |text: &'static str| {
            div()
                .px_2()
                .child(Label::new(text).size(LabelSize::Small).color(Color::Muted))
                .into_any_element()
        };
        if let Some((_, fraction)) = download {
            notes.extend(fraction.map(|fraction| {
                div()
                    .px_2()
                    .child(ProgressBar::new("download-progress", fraction, 1.0, cx))
                    .into_any_element()
            }));
            notes.push(note("The download is checked before it is installed."));
            return notes;
        }
        if let Loadable::Failed(error) = &self.releases {
            notes.push(
                v_flex()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .items_start()
                    .child(Label::new("Could not check for updates.").color(Color::Warning))
                    .child(
                        Label::new(error.clone())
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Button::new("check-again", "Try Again")
                            .style(ButtonStyle::Outlined)
                            .size(ButtonSize::Large)
                            .tab_index(TAB_INDEX)
                            .on_click(cx.listener(|this, _, _, cx| this.fetch_releases_again(cx))),
                    )
                    .into_any_element(),
            );
        }
        let is_held_back = self.newer_release().is_some_and(|release| {
            self.update_hold
                .as_ref()
                .is_some_and(|hold| hold.holds_back(&release.version))
        });
        if is_held_back {
            notes.push(note(
                "You went back, so Feather will not install it by itself.",
            ));
        }
        notes
    }

    fn render_problem(&self) -> Option<AnyElement> {
        let problem = self.problem.clone()?;
        Some(
            div()
                .flex_none()
                .px_2()
                .child(Label::new(problem).color(Color::Error))
                .into_any_element(),
        )
    }

    fn render_session(
        &mut self,
        previous_rows: &[Row],
        index: usize,
        running: &RunningSession,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let agent = &running.agent;
        let id = agent.id;
        let row = self.row(previous_rows, RowKey::Agent(id), Some(index), cx);
        let session = SharedString::from(agent.session.clone());
        // Until it has a topic, a session is called like its agent.
        let origin: SharedString = if agent.session == agent.agent {
            agent.project.clone().into()
        } else {
            format!("{} · {}", agent.agent, agent.project).into()
        };
        let state: SharedString = state_in_words(&agent.state).into();
        let window_line = running
            .is_window_closed
            .then(|| SharedString::from("Window closed"));
        let mut label = format!(
            "Open {}, {} in {}, {state}",
            agent.session, agent.agent, agent.project
        );
        if let Some(window_line) = &window_line {
            label.push_str(&format!(", {window_line}"));
        }
        let lines = std::iter::once(origin)
            .chain(window_line)
            .collect::<Vec<_>>();
        let is_kept = matches!(&agent.state, BackgroundAgentState::CommandsLeft { kept, .. }
            if !kept.is_empty());
        let mut all_lines = lines.clone();
        all_lines.push(state.clone());
        let tip = row.texts.tip(session.clone(), all_lines);
        row_frame(("agent-frame", id), cx)
            .child(
                row_button(("background-agent", id), &row.main, label, cx)
                    .when_some(tip, |this, tip| this.tooltip(tip))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.send_to_ide(BackgroundRequest::Open(id), cx);
                    }))
                    .child(row.texts.render(
                        session,
                        is_kept.then_some(IconName::Coffee),
                        lines,
                        Some(state),
                    )),
            )
            .child(
                Button::new(("stop-agent", id), "Stop")
                    .size(ButtonSize::Large)
                    .aria_label(format!("Stop {}", agent.session))
                    .tab_index(TAB_INDEX)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.send_to_ide(BackgroundRequest::Stop(id), cx);
                    })),
            )
            .into_any_element()
    }

    fn render_older_versions(
        &mut self,
        previous_rows: &[Row],
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let releases = self
            .older_releases()
            .into_iter()
            .filter(|release| matches_query(query, &[&release.version.to_string()]))
            .collect::<Vec<_>>();
        let note: Option<SharedString> = match releases.is_empty() {
            false => None,
            true if query.is_empty() => Some("There is no older version.".into()),
            true => Some(format!("No version matches “{query}”.").into()),
        };
        let rows = releases
            .into_iter()
            .enumerate()
            .map(|(index, release)| {
                let key = RowKey::OlderVersion(release.version.clone());
                let row = self.row(previous_rows, key, Some(index), cx);
                let label = format!("Go back to version {}", release.version);
                row_frame(("older-version-frame", index), cx)
                    .child(
                        row_button(("older-version", index), &row.main, label, cx)
                            .justify_between()
                            .child(name_label(release.version.to_string().into()).truncate())
                            .child(Label::new("Go Back to This").color(Color::Accent))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.ask_to_change(release.clone(), window, cx);
                            })),
                    )
                    .into_any_element()
            })
            .collect::<Vec<_>>();

        card(cx)
            .min_h_0()
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .child(
                        IconButton::new("leave-older-versions", IconName::ArrowLeft)
                            .size(ButtonSize::Large)
                            .aria_label("Back")
                            .tooltip(Tooltip::text("Back"))
                            .tab_index(TAB_INDEX)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_shows_older_versions(false, window, cx);
                            })),
                    )
                    .child(Label::new("Older versions").color(Color::Muted)),
            )
            .children(note.map(|note| div().p_2().child(Label::new(note).color(Color::Muted))))
            .child(
                v_flex()
                    .id("older-versions")
                    .min_h_0()
                    .children(rows)
                    .vertical_scrollbar_for(&self.list_scroll, window, cx),
            )
            .children(self.render_problem())
            .into_any_element()
    }

    fn render_projects(
        &mut self,
        previous_rows: &[Row],
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let projects = match &self.projects {
            Loadable::Loading => {
                return vec![render_note(
                    "Looking for projects…".into(),
                    Color::Muted,
                    cx,
                )];
            }
            Loadable::Failed(error) => {
                return vec![render_note(error.clone(), Color::Error, cx)];
            }
            Loadable::Loaded(projects) if projects.is_empty() => {
                return vec![render_note(
                    "Folders that you open in Feather appear here.".into(),
                    Color::Muted,
                    cx,
                )];
            }
            Loadable::Loaded(projects) => projects
                .iter()
                .filter(|project| matches_query(query, &[&project.name(), &project.location()]))
                .cloned()
                .collect::<Vec<_>>(),
        };
        if projects.is_empty() {
            return vec![render_note(
                format!("No project matches “{query}”.").into(),
                Color::Muted,
                cx,
            )];
        }
        // A search shows what it finds, also in a folded section.
        let is_folded = self.projects_folded && query.is_empty();
        let header = self.render_section_header(previous_rows, is_folded, query.is_empty(), cx);
        let rows: Vec<AnyElement> = if is_folded {
            Vec::new()
        } else {
            projects
                .into_iter()
                .enumerate()
                .map(|(index, project)| self.render_project(previous_rows, index, project, cx))
                .collect()
        };

        vec![
            card(cx)
                .min_h_0()
                .children(self.render_problem())
                .child(
                    v_flex()
                        .id("projects")
                        .min_h_0()
                        .child(header)
                        .children(rows)
                        .vertical_scrollbar_for(&self.list_scroll, window, cx),
                )
                .into_any_element(),
        ]
    }

    fn render_section_header(
        &mut self,
        previous_rows: &[Row],
        is_folded: bool,
        can_fold: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let title = h_flex()
            .id("local-projects")
            .flex_none()
            .h(rems_from_px(32_f32))
            .px_2()
            .gap_1()
            .rounded(Metrics::get(cx).popup_row_radius.rems())
            .child(
                Icon::new(if is_folded {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .size(IconSize::Small)
                .color(Color::Muted),
            )
            .child(Label::new("Local").color(Color::Muted));
        if !can_fold {
            return title.into_any_element();
        }
        let row = self.row(previous_rows, RowKey::Section, Some(0), cx);
        let hover = hover_state_layer(card_color(cx), cx);
        let ring = focus_ring(cx);
        title
            .track_focus(&row.main)
            .role(Role::Button)
            .aria_label("Local")
            .aria_expanded(!is_folded)
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .focus_visible(move |style| style.shadow(vec![ring]))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_projects_folded(cx)))
            .into_any_element()
    }

    fn render_project(
        &mut self,
        previous_rows: &[Row],
        index: usize,
        project: Project,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The head of the section is the first item of the list.
        let key = RowKey::Project(project.folders.clone());
        let row = self.row(previous_rows, key, Some(index + 1), cx);
        let name = SharedString::from(project.name());
        let location = SharedString::from(project.location());
        let is_pinned = project.pinned;
        let pinned = if is_pinned { ", pinned" } else { "" };
        let label = format!("Open {name}{pinned}, {location}");
        let folders = project.folders.clone();
        let tip = row.texts.tip(name.clone(), vec![location.clone()]);
        let main = row_button(("project", index), &row.main, label, cx)
            .when_some(tip, |this, tip| this.tooltip(tip))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open(OpenTarget::Project(folders.clone()), window, cx);
            }))
            .child(logo(36.))
            .child(row.texts.render(
                name.clone(),
                is_pinned.then_some(IconName::Pin),
                vec![location],
                None,
            ));

        let popup = cx.weak_entity();
        let menu = render_more(
            &row,
            ("project-menu", index),
            &name,
            move |window, cx| build_project_menu(&project, &popup, window, cx),
            cx,
        );
        row_frame(("project-frame", index), cx)
            .child(main)
            .child(menu)
            .into_any_element()
    }

    fn render_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = if self.starts_with_windows {
            ToggleState::Selected
        } else {
            ToggleState::Unselected
        };
        card(cx)
            .flex_none()
            .child(section_title("Settings"))
            .child(
                h_flex()
                    .p_2()
                    .gap_2()
                    .justify_between()
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(Label::new("Start with Windows"))
                            .child(
                                Label::new("Shows this icon when you sign in.")
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            ),
                    )
                    .child(
                        Switch::new("start-with-windows", state)
                            .aria_label("Start with Windows")
                            .tab_index(TAB_INDEX)
                            .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                                this.set_starts_with_windows(*state == ToggleState::Selected, cx);
                            })),
                    ),
            )
            .children(self.render_problem())
            .into_any_element()
    }

    fn render_question(change: &VersionChange, cx: &mut Context<Self>) -> AnyElement {
        let version = &change.release.version;
        let (title, accept) = if change.is_roll_back {
            (format!("Go back to Feather {version}?"), "Go Back")
        } else {
            (format!("Update to Feather {version}?"), "Update")
        };
        let mut notes = Vec::new();
        if change.closes_ide {
            notes.push(
                "Feather is open. It is closed first, asks about unsaved files as usual, and \
                 opens again afterwards.",
            );
        }
        if change.is_roll_back {
            notes.push(note_of_roll_back(change.has_database_copy));
        }
        let accept = if change.closes_ide {
            format!("Close Feather and {accept}")
        } else {
            accept.to_string()
        };
        let change = change.clone();
        render_message(title, notes, cx)
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(Self::render_cancel_button("Cancel", cx))
                    .child(
                        Button::new("accept", accept)
                            .style(ButtonStyle::Filled)
                            .size(ButtonSize::Large)
                            .tab_index(TAB_INDEX)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.start_change(change.clone(), window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_work(
        title: String,
        note: &'static str,
        can_cancel: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        render_message(title, vec![note], cx)
            .when(can_cancel, |this| {
                this.child(
                    h_flex()
                        .justify_end()
                        .child(Self::render_cancel_button("Cancel", cx)),
                )
            })
            .into_any_element()
    }

    /// The sessions in closed windows that somebody keeps running, which can be without an end.
    pub(super) fn kept_sessions(&self) -> usize {
        self.running_sessions
            .iter()
            .filter(|session| {
                session.is_window_closed
                    && matches!(&session.agent.state, BackgroundAgentState::CommandsLeft { kept, .. }
                        if !kept.is_empty())
            })
            .count()
    }

    fn render_waiting_for_agents(&self, count: usize, cx: &mut Context<Self>) -> AnyElement {
        let title = if count == 1 {
            "Waiting for 1 agent to finish".to_string()
        } else {
            format!("Waiting for {count} agents to finish")
        };
        let now_button = self
            .closing
            .as_ref()
            .map_or("Update Now", |closing| closing.now_button);
        let notes = notes_while_waiting(self.kept_sessions(), now_button);
        render_message(title, notes, cx)
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(Self::render_cancel_button("Cancel", cx))
                    .child(
                        Button::new("end-agents", now_button)
                            .style(ButtonStyle::Filled)
                            .size(ButtonSize::Large)
                            .tab_index(TAB_INDEX)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.end_agents(window, cx)),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_uninstall_question(cx: &mut Context<Self>) -> AnyElement {
        render_message(
            "Uninstall Feather?".to_string(),
            vec![
                "Agents still work in closed windows of Feather. Feather is closed first, and \
                 the uninstaller starts when they are done.",
            ],
            cx,
        )
        .child(
            h_flex()
                .gap_2()
                .justify_end()
                .child(Self::render_cancel_button("Cancel", cx))
                .child(
                    Button::new("accept-uninstall", "Close Feather and Uninstall")
                        .style(ButtonStyle::Filled)
                        .size(ButtonSize::Large)
                        .tab_index(TAB_INDEX)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.start_uninstall(window, cx)),
                        ),
                ),
        )
        .into_any_element()
    }

    fn render_stopped(reason: SharedString, cx: &mut Context<Self>) -> AnyElement {
        card(cx)
            .flex_1()
            .justify_center()
            .p_4()
            .gap_3()
            .child(Label::new(reason))
            .child(
                h_flex()
                    .justify_end()
                    .child(Self::render_cancel_button("Back", cx)),
            )
            .into_any_element()
    }

    fn render_cancel_button(title: &'static str, cx: &mut Context<Self>) -> Button {
        Button::new("cancel", title)
            .size(ButtonSize::Large)
            .tab_index(TAB_INDEX)
            .on_click(cx.listener(|this, _, window, cx| this.cancel_change(window, cx)))
    }
}

/// What happens to the database, which holds more than the settings and files that stay.
pub(super) fn note_of_roll_back(has_database_copy: bool) -> &'static str {
    if has_database_copy {
        "The list of agent sessions, the recent projects and the window layouts go back to the \
         copy that Feather made before the update. What came into them since then is missing. \
         Your files stay as they are."
    } else {
        "There is no saved copy of the list of agent sessions, the recent projects and the window \
         layouts of that version. It may start without them."
    }
}

/// What a change that waits for the agents says. `kept` is how many of them are kept running.
pub(super) fn notes_while_waiting(kept: usize, now_button: &str) -> Vec<String> {
    if kept == 0 {
        return vec![
            "Feather closes when the work in its closed windows is done. You can also end the \
             agents now. Their conversations are saved first."
                .to_string(),
        ];
    }
    let kept = if kept == 1 {
        "1 session is kept running.".to_string()
    } else {
        format!("{kept} sessions are kept running.")
    };
    vec![
        format!("{kept} Feather does not close by itself while a session is kept."),
        format!(
            "“{now_button}” ends all agents in closed windows, the kept ones too. Their \
             conversations are saved first."
        ),
    ]
}

pub(super) fn state_in_words(state: &BackgroundAgentState) -> String {
    match state {
        BackgroundAgentState::Working => "Working".to_string(),
        BackgroundAgentState::WaitingForAnswer => "Waiting for your answer".to_string(),
        BackgroundAgentState::CommandsLeft {
            commands,
            jobs,
            kept,
        } => {
            let mut parts = Vec::new();
            if !commands.is_empty() {
                parts.push(format!("Still running: {}", commands.join(", ")));
            }
            let (pauses, named) = jobs
                .iter()
                .filter(|job| !kept.contains(job))
                .map(String::as_str)
                .filter(|job| *job != UNKNOWN_JOBS)
                .partition::<Vec<_>, _>(|job| is_limit_pause(job));
            parts.extend(pauses.into_iter().map(str::to_string));
            if !named.is_empty() {
                parts.push(format!(
                    "Waits for its next scheduled run: {}",
                    named.join("; ")
                ));
            }
            parts.extend(kept.iter().cloned());
            if jobs.iter().any(|job| job == UNKNOWN_JOBS) {
                if parts.is_empty() {
                    parts.push("Idle".to_string());
                }
                parts.push("It may have scheduled jobs.".to_string());
            }
            parts.join(". ")
        }
    }
}

/// Whether one of the texts holds what is searched for, in any case of letters.
fn matches_query(query: &str, texts: &[&str]) -> bool {
    let query = query.to_lowercase();
    query.is_empty()
        || texts
            .iter()
            .any(|text| text.to_lowercase().contains(&query))
}

/// The cards are lighter than the ground of the window, in dark themes and in light ones.
fn card_color(cx: &App) -> Hsla {
    cx.theme().colors().elevated_surface_background
}

fn card(cx: &App) -> Div {
    v_flex()
        .w_full()
        .p(Metrics::get(cx).popup_inset.rems())
        .gap_1()
        .rounded_lg()
        .bg(card_color(cx))
}

fn section_title(title: &'static str) -> Div {
    div()
        .flex_none()
        .px_2()
        .py_1()
        .child(Label::new(title).color(Color::Muted))
}

fn logo(size: f32) -> impl IntoElement {
    img(LOGO).flex_none().size(rems_from_px(size))
}

/// A row of a list. The pointer fills the whole of it, its buttons included.
/// GPUI draws an element again for its hover color only when it has an id.
fn row_frame(id: impl Into<ElementId>, cx: &App) -> Stateful<Div> {
    let hover = hover_state_layer(card_color(cx), cx);
    h_flex()
        .id(id)
        .w_full()
        .flex_none()
        .min_h(rems_from_px(ROW_HEIGHT))
        .gap_1()
        .pr_1()
        .rounded(Metrics::get(cx).popup_row_radius.rems())
        .hover(move |style| style.bg(hover))
}

/// The part of a row that a click or Enter opens.
fn row_button(
    id: impl Into<ElementId>,
    focus_handle: &FocusHandle,
    label: String,
    cx: &App,
) -> Stateful<Div> {
    let ring = focus_ring(cx);
    h_flex()
        .id(id)
        .flex_1()
        .min_w_0()
        .self_stretch()
        .gap_3()
        .px_2()
        .py_1()
        .rounded(Metrics::get(cx).popup_row_radius.rems())
        .track_focus(focus_handle)
        .role(Role::Button)
        .aria_label(label)
        .cursor_pointer()
        .focus_visible(move |style| style.shadow(vec![ring]))
}

fn name_label(name: SharedString) -> Label {
    Label::new(name).weight(FontWeight::BOLD)
}

fn line_label(line: SharedString) -> Label {
    Label::new(line).size(LabelSize::Small).color(Color::Muted)
}

#[derive(Clone, Copy, Default)]
struct DrawnTexts {
    bounds: Bounds<Pixels>,
    are_cut_off: bool,
}

/// The texts of a row as the last drawing left them, so that a tip shows only what the row cannot.
#[derive(Clone, Default)]
pub(super) struct RowTexts(Rc<Cell<DrawnTexts>>);

impl RowTexts {
    /// The name, with an icon behind it, and the lines below. The last one may wrap once.
    fn render(
        &self,
        name: SharedString,
        badge: Option<IconName>,
        lines: Vec<SharedString>,
        last_line: Option<SharedString>,
    ) -> Div {
        let texts = self.clone();
        self.0.set(DrawnTexts::default());
        v_flex()
            .relative()
            .flex_1()
            .min_w_0()
            .child(
                canvas(
                    move |bounds, _, _| {
                        let drawn = texts.0.get();
                        texts.0.set(DrawnTexts { bounds, ..drawn });
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                h_flex()
                    .gap_1()
                    .min_w_0()
                    .child(self.watched(1, move || name_label(name.clone())))
                    .children(
                        badge.map(|badge| {
                            Icon::new(badge).size(IconSize::XSmall).color(Color::Muted)
                        }),
                    ),
            )
            .children(
                lines
                    .into_iter()
                    .map(|line| self.watched(1, move || line_label(line.clone()))),
            )
            .children(last_line.map(|line| self.watched(2, move || line_label(line.clone()))))
    }

    /// Cuts the label off after some lines, and remembers that it was.
    fn watched(&self, line_count: usize, label: impl Fn() -> Label + 'static) -> Div {
        let texts = self.clone();
        let shown = match line_count {
            1 => label().truncate(),
            _ => label().line_clamp(line_count),
        };
        div().relative().min_w_0().child(shown).child(
            canvas(
                move |bounds, window, cx| {
                    let width = match line_count {
                        1 => AvailableSpace::MaxContent,
                        _ => AvailableSpace::Definite(bounds.size.width),
                    };
                    let whole = label().into_any_element().layout_as_root(
                        size(width, AvailableSpace::MaxContent),
                        window,
                        cx,
                    );
                    // The sizes of the layout are rounded.
                    if whole.width > bounds.size.width + px(1.)
                        || whole.height > bounds.size.height + px(1.)
                    {
                        let drawn = texts.0.get();
                        texts.0.set(DrawnTexts {
                            are_cut_off: true,
                            ..drawn
                        });
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full(),
        )
    }

    /// The whole texts, when the last drawing has cut one off. To be called before `render`.
    fn tip(
        &self,
        name: SharedString,
        lines: Vec<SharedString>,
    ) -> Option<impl Fn(&mut Window, &mut App) -> AnyView + 'static + use<>> {
        let texts = self.clone();
        self.0
            .get()
            .are_cut_off
            .then_some(move |_: &mut Window, cx: &mut App| {
                cx.new(|_| WholeTexts {
                    name: name.clone(),
                    lines: lines.clone(),
                    bounds: texts.0.get().bounds,
                })
                .into()
            })
    }
}

/// Lies over the texts that it completes, so that the next row stays free.
struct WholeTexts {
    name: SharedString,
    lines: Vec<SharedString>,
    bounds: Bounds<Pixels>,
}

impl Render for WholeTexts {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // What `tooltip_container` leaves free around its content.
        let rem = window.rem_size();
        let corner = self.bounds.origin - point(rem, rem * 0.875);
        let width = self.bounds.size.width + rem;
        div().child(
            anchored()
                .position(corner)
                .snap_to_window()
                .child(tooltip_container(cx, |tip, _| {
                    tip.debug_selector(|| "whole-texts".to_string())
                        .w(width)
                        .child(Label::new(self.name.clone()).weight(FontWeight::BOLD))
                        .children(self.lines.iter().cloned().map(line_label))
                })),
        )
    }
}

/// The button with three dots at the end of a row, and its menu.
fn render_more(
    row: &Row,
    id: impl Into<ElementId>,
    name: &str,
    menu: impl Fn(&mut Window, &mut App) -> Entity<ContextMenu> + 'static,
    cx: &App,
) -> AnyElement {
    let color = cx.theme().colors().icon_muted;
    PopoverMenu::new(id)
        .with_handle(row.menu.clone())
        .anchor(Anchor::TopRight)
        .attach(Anchor::BottomRight)
        .offset(point(px(0.), px(0.)))
        .trigger_with_tooltip(
            ButtonLike::new("more")
                .size(ButtonSize::Large)
                .width(rems_from_px(28_f32))
                .aria_label(format!("More actions for {name}"))
                .track_focus(&row.more)
                .child(
                    v_flex()
                        .items_center()
                        .gap(px(2.))
                        .children((0..3).map(|_| div().size(px(3.)).rounded_full().bg(color))),
                ),
            Tooltip::text("More actions"),
        )
        .menu(move |window, cx| Some(menu(window, cx)))
        .into_any_element()
}

fn build_menu(
    window: &mut Window,
    cx: &mut App,
    build: impl FnOnce(ContextMenu) -> ContextMenu,
) -> Entity<ContextMenu> {
    let menu = ContextMenu::build(window, cx, |menu, _, _| build(menu));
    // A menu that the keyboard opened has its first entry marked, so that Enter means something.
    if window.last_input_was_keyboard() {
        menu.update(cx, |menu, cx| {
            menu.select_first(&menu::SelectFirst, window, cx);
        });
    }
    menu
}

fn menu_entry(
    menu: ContextMenu,
    label: &'static str,
    popup: &WeakEntity<TrayPopup>,
    run: impl Fn(&mut TrayPopup, &mut Window, &mut Context<TrayPopup>) + 'static,
) -> ContextMenu {
    let popup = popup.clone();
    menu.entry(label, None, move |window, cx| {
        popup
            .update(cx, |popup, cx| run(popup, window, cx))
            .log_err();
    })
}

fn build_project_menu(
    project: &Project,
    popup: &WeakEntity<TrayPopup>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    build_menu(window, cx, |menu| {
        let folders = project.folders.clone();
        let menu = menu_entry(menu, "Open", popup, move |popup, window, cx| {
            popup.open(OpenTarget::Project(folders.clone()), window, cx);
        });
        let folders = project.folders.clone();
        let menu = menu_entry(
            menu,
            "Open in New Window",
            popup,
            move |popup, window, cx| {
                popup.open(OpenTarget::ProjectInNewWindow(folders.clone()), window, cx);
            },
        );
        let pinned_project = project.clone();
        let title = if project.pinned { "Unpin" } else { "Pin" };
        let menu = menu_entry(menu, title, popup, move |popup, _, cx| {
            popup.set_pinned(&pinned_project, !pinned_project.pinned, cx);
        });
        let menu = menu.when_some(project.folders.first().cloned(), |menu, folder| {
            menu_entry(menu, "Show in Explorer", popup, move |popup, window, cx| {
                popup.open(OpenTarget::ProjectFolder(folder.clone()), window, cx);
            })
        });
        let copied_project = project.clone();
        menu_entry(menu, "Copy Path", popup, move |popup, _, cx| {
            popup.copy_path(&copied_project, cx);
        })
    })
}

fn render_note(text: SharedString, color: Color, cx: &App) -> AnyElement {
    card(cx)
        .flex_none()
        .p_4()
        .child(Label::new(text).color(color))
        .into_any_element()
}

fn render_message(title: String, notes: Vec<impl Into<SharedString>>, cx: &App) -> Div {
    card(cx)
        .flex_1()
        .justify_center()
        .p_4()
        .gap_3()
        .child(Headline::new(title).size(HeadlineSize::Small))
        .children(
            notes
                .into_iter()
                .map(|note| Label::new(note).color(Color::Muted)),
        )
}
