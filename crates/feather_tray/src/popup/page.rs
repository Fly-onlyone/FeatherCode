use feather_background::{BackgroundAgent, BackgroundAgentState, BackgroundRequest};
use ui::{ButtonLike, Divider, ProgressBar, Switch, ToggleState, Tooltip, prelude::*};

use super::{Activity, Loadable, Page, TrayPopup, VersionChange};
use crate::{backend::OpenTarget, projects::Project};

/// Tab stops with the same index follow the order in which they are drawn.
const TAB_INDEX: isize = 0;

impl Render for TrayPopup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ui_font = theme_settings::setup_ui_font(window, cx);
        let is_idle = self.activity == Activity::Idle;
        let content = match &self.activity {
            Activity::Idle => match self.page {
                Page::Tools => self.render_tools(cx),
                Page::Projects => self.render_projects(cx),
                Page::Settings => self.render_settings(cx),
            },
            Activity::Confirm(change) => Self::render_question(change, cx),
            Activity::Downloading { version, fraction } => Self::render_work(
                format!("Downloading Feather {version}…"),
                "The download is checked before it is installed.",
                *fraction,
                true,
                cx,
            ),
            Activity::WaitingForIde => Self::render_work(
                "Waiting for Feather to close…".to_string(),
                "Feather may ask about unsaved files. Nothing is changed if you cancel there.",
                None,
                true,
                cx,
            ),
            Activity::WaitingForAgents(count) => self.render_waiting_for_agents(*count, cx),
            Activity::ConfirmUninstall => Self::render_uninstall_question(cx),
            Activity::Starting => Self::render_work(
                "Starting the installer…".to_string(),
                "This window closes in a moment.",
                None,
                false,
                cx,
            ),
            Activity::Stopped(reason) => Self::render_stopped(reason.clone(), cx),
        };

        v_flex()
            .id("feather-tray")
            .key_context(super::KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::focus_next))
            .on_action(cx.listener(Self::focus_previous))
            .on_action(cx.listener(Self::dismiss))
            .size_full()
            .font(ui_font)
            .text_ui(cx)
            .text_color(cx.theme().colors().text)
            .bg(cx.theme().colors().elevated_surface_background)
            .border_1()
            .border_color(cx.theme().colors().border)
            .when(is_idle, |this| this.child(self.render_page_buttons(cx)))
            .child(content)
    }
}

impl TrayPopup {
    fn render_page_buttons(&self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .p_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .children(
                [
                    (Page::Tools, "Tools"),
                    (Page::Projects, "Projects"),
                    (Page::Settings, "Settings"),
                ]
                .map(|(page, title)| {
                    Button::new(title, title)
                        .size(ButtonSize::Large)
                        .toggle_state(self.page == page)
                        .tab_index(TAB_INDEX)
                        .on_click(cx.listener(move |this, _, _, cx| this.show_page(page, cx)))
                }),
            )
            .into_any_element()
    }

    fn render_tools(&self, cx: &mut Context<Self>) -> AnyElement {
        let installed_version: SharedString = match &self.installed_version {
            Loadable::Loading => "Looking for the installed version…".into(),
            Loadable::Loaded(version) => format!("Version {version}").into(),
            Loadable::Failed(error) => error.clone(),
        };
        let is_installed = self.installed_version.loaded().is_some();

        v_flex()
            .id("tools")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .justify_between()
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(Headline::new("Feather").size(HeadlineSize::Small))
                            .child(Label::new(installed_version).color(Color::Muted)),
                    )
                    .child(
                        Button::new("open-ide", "Open")
                            .style(ButtonStyle::Filled)
                            .size(ButtonSize::Large)
                            .disabled(!is_installed)
                            .tab_index(TAB_INDEX)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open(OpenTarget::Ide, window, cx);
                            })),
                    ),
            )
            .children(self.render_problem())
            .children(self.render_background_agents(cx))
            .child(self.render_update(cx))
            .children(self.render_older_versions(cx))
            .child(Divider::horizontal())
            .child(
                h_flex().flex_wrap().gap_1().children(
                    [
                        ("IDE Settings", OpenTarget::IdeSettings),
                        ("Show in Explorer", OpenTarget::InstallFolder),
                        ("Uninstall…", OpenTarget::Uninstaller),
                    ]
                    .map(|(title, target)| {
                        Button::new(title, title)
                            .size(ButtonSize::Large)
                            .disabled(!is_installed)
                            .tab_index(TAB_INDEX)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if target == OpenTarget::Uninstaller {
                                    this.ask_to_uninstall(window, cx);
                                } else {
                                    this.open(target.clone(), window, cx);
                                }
                            }))
                    }),
                ),
            )
            .into_any_element()
    }

    fn render_problem(&self) -> Option<AnyElement> {
        let problem = self.problem.clone()?;
        Some(Label::new(problem).color(Color::Error).into_any_element())
    }

    fn render_background_agents(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.background_agents.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .gap_1()
                .child(Label::new("Working in the background").color(Color::Muted))
                .children(
                    self.background_agents
                        .iter()
                        .map(|agent| Self::render_agent(agent, cx)),
                )
                .child(Divider::horizontal())
                .into_any_element(),
        )
    }

    fn render_agent(agent: &BackgroundAgent, cx: &mut Context<Self>) -> AnyElement {
        let id = agent.id;
        let origin = format!("{} · {}", agent.agent, agent.project);
        let state = state_in_words(&agent.state);
        h_flex()
            .gap_1()
            .child(
                div().flex_1().min_w_0().child(
                    ButtonLike::new(("background-agent", id))
                        .full_width()
                        .height(rems(3.75).into())
                        .aria_label(format!(
                            "Open {}, {} in {}, {state}",
                            agent.session, agent.agent, agent.project
                        ))
                        .tab_index(TAB_INDEX)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.send_to_ide(BackgroundRequest::Open(id), window, cx);
                        }))
                        .child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .text_left()
                                .child(Label::new(agent.session.clone()).single_line().truncate())
                                .child(
                                    Label::new(origin)
                                        .size(LabelSize::Small)
                                        .color(Color::Muted)
                                        .truncate(),
                                )
                                .child(
                                    Label::new(state)
                                        .size(LabelSize::Small)
                                        .color(Color::Muted)
                                        .single_line()
                                        .truncate(),
                                ),
                        ),
                ),
            )
            .child(
                Button::new(("stop-agent", id), "Stop")
                    .size(ButtonSize::Large)
                    .aria_label(format!("Stop {}", agent.session))
                    .tab_index(TAB_INDEX)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.send_to_ide(BackgroundRequest::Stop(id), window, cx);
                    })),
            )
            .into_any_element()
    }

    fn render_update(&self, cx: &mut Context<Self>) -> AnyElement {
        let releases = match &self.releases {
            Loadable::Loading => {
                return Label::new("Checking for updates…")
                    .color(Color::Muted)
                    .into_any_element();
            }
            Loadable::Failed(error) => {
                return v_flex()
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
                    .into_any_element();
            }
            Loadable::Loaded(releases) => releases,
        };
        let Some(installed_version) = self.installed_version.loaded() else {
            return div().into_any_element();
        };
        let Some(release) = feather_update::newer_release(releases, installed_version).cloned()
        else {
            return Label::new("Feather is up to date.")
                .color(Color::Muted)
                .into_any_element();
        };
        let is_held_back = self
            .update_hold
            .as_ref()
            .is_some_and(|hold| hold.holds_back(&release.version));
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .justify_between()
                    .child(Label::new(format!(
                        "Version {} is available",
                        release.version
                    )))
                    .child(
                        Button::new("update", "Update")
                            .style(ButtonStyle::Filled)
                            .size(ButtonSize::Large)
                            .tab_index(TAB_INDEX)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.ask_to_change(release.clone(), window, cx);
                            })),
                    ),
            )
            .when(is_held_back, |this| {
                this.child(
                    Label::new("You went back, so Feather will not install it by itself.")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            })
            .into_any_element()
    }

    fn render_older_versions(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let installed_version = self.installed_version.loaded()?;
        let older = self
            .releases
            .loaded()?
            .iter()
            .filter(|release| {
                release.version < *installed_version
                    && !feather_update::is_same_version(&release.version, installed_version)
            })
            .cloned()
            .collect::<Vec<_>>();
        if older.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .gap_1()
                .child(Label::new("Older versions").color(Color::Muted))
                .children(older.into_iter().enumerate().map(|(index, release)| {
                    h_flex()
                        .gap_2()
                        .justify_between()
                        .child(Label::new(release.version.to_string()))
                        .child(
                            Button::new(("roll-back", index), "Go Back to This")
                                .size(ButtonSize::Large)
                                .aria_label(format!("Go back to version {}", release.version))
                                .tab_index(TAB_INDEX)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.ask_to_change(release.clone(), window, cx);
                                })),
                        )
                }))
                .into_any_element(),
        )
    }

    fn render_projects(&self, cx: &mut Context<Self>) -> AnyElement {
        let projects = match &self.projects {
            Loadable::Loading => {
                return render_note("Looking for projects…".into(), Color::Muted);
            }
            Loadable::Failed(error) => return render_note(error.clone(), Color::Error),
            Loadable::Loaded(projects) if projects.is_empty() => {
                return render_note(
                    "Folders that you open in Feather appear here.".into(),
                    Color::Muted,
                );
            }
            Loadable::Loaded(projects) => projects,
        };
        v_flex()
            .id("projects")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .gap_1()
            .children(self.render_problem())
            .children(
                projects
                    .iter()
                    .enumerate()
                    .map(|(index, project)| Self::render_project(index, project.clone(), cx)),
            )
            .into_any_element()
    }

    fn render_project(index: usize, project: Project, cx: &mut Context<Self>) -> AnyElement {
        let name = project.name();
        let is_pinned = project.pinned;
        let pin_title = if is_pinned { "Unpin" } else { "Pin" };
        let folders = project.folders.clone();
        h_flex()
            .gap_1()
            .child(
                div().flex_1().min_w_0().child(
                    ButtonLike::new(("project", index))
                        .full_width()
                        .height(rems(2.75).into())
                        .aria_label(format!("Open {name}"))
                        .tab_index(TAB_INDEX)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open(OpenTarget::Project(folders.clone()), window, cx);
                        }))
                        .child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .text_left()
                                .child(Label::new(name).truncate())
                                .child(
                                    Label::new(project.location())
                                        .size(LabelSize::Small)
                                        .color(Color::Muted)
                                        .truncate(),
                                ),
                        ),
                ),
            )
            .child(
                IconButton::new(("pin", index), IconName::Pin)
                    .size(ButtonSize::Large)
                    .toggle_state(is_pinned)
                    .aria_label(pin_title)
                    .tooltip(Tooltip::text(pin_title))
                    .tab_index(TAB_INDEX)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_pinned(&project, !is_pinned, cx);
                    })),
            )
            .into_any_element()
    }

    fn render_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = if self.starts_with_windows {
            ToggleState::Selected
        } else {
            ToggleState::Unselected
        };
        v_flex()
            .flex_1()
            .p_4()
            .gap_3()
            .children(self.render_problem())
            .child(
                h_flex()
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
        if change.is_roll_back && change.has_database_copy {
            notes.push(
                "Recent projects and window layouts go back to how they were when you left that \
                 version.",
            );
        } else if change.is_roll_back {
            notes.push(
                "There is no saved copy of the recent projects and window layouts of that \
                 version. It may start without them.",
            );
        }
        let accept = if change.closes_ide {
            format!("Close Feather and {accept}")
        } else {
            accept.to_string()
        };
        let change = change.clone();
        render_message(title, notes)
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
        fraction: Option<f32>,
        can_cancel: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        render_message(title, vec![note])
            .children(
                fraction.map(|fraction| ProgressBar::new("download-progress", fraction, 1.0, cx)),
            )
            .when(can_cancel, |this| {
                this.child(
                    h_flex()
                        .justify_end()
                        .child(Self::render_cancel_button("Cancel", cx)),
                )
            })
            .into_any_element()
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
        render_message(
            title,
            vec![
                "Feather closes when the work in its closed windows is done. You can also end \
                 the agents now. Their conversations are saved first.",
            ],
        )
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
                        .on_click(cx.listener(|this, _, window, cx| this.end_agents(window, cx))),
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
        v_flex()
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

fn state_in_words(state: &BackgroundAgentState) -> String {
    match state {
        BackgroundAgentState::Working => "Working".to_string(),
        BackgroundAgentState::WaitingForAnswer => "Waiting for your answer".to_string(),
        BackgroundAgentState::CommandsLeft { commands } => {
            format!("Still running: {}", commands.join(", "))
        }
    }
}

fn render_note(text: SharedString, color: Color) -> AnyElement {
    v_flex()
        .flex_1()
        .p_4()
        .child(Label::new(text).color(color))
        .into_any_element()
}

fn render_message(title: String, notes: Vec<&'static str>) -> Div {
    v_flex()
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
