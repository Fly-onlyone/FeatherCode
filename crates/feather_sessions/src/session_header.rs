//! The line at the top of a session's tab: its project, its branch, and at the right the review of
//! what it changed, with the number of lines.

use std::time::Duration;

use agent_ui::{
    AgentSessionTab, LineCounts, SessionConversation, SessionStore,
    terminal_thread_metadata_store::TerminalThreadMetadataStore,
    thread_metadata_store::ThreadMetadataStore,
};
use collections::HashMap;
use git_ui_core::feather_session_records::SessionRepository;
use gpui::{Anchor, AnyView, Entity, EntityId, Global, Subscription, Task, WeakEntity};
use project::git_store::{GitStoreEvent, RepositoryEvent};
use ui::{
    ButtonLike, ContextMenu, ContextMenuEntry, DiffStat, Metrics, PopoverMenu, SplitButton,
    SplitButtonStyle, ToolWindowHeader, Tooltip, prelude::*,
};
use workspace::Workspace;

use crate::{
    bring_back_modal,
    review::create_pull_request,
    session::{folder_name, open_session},
    session_changes::{ReviewKind, changed_repositories, count_changes, open_review},
};

/// Git compares all files for a count, so there is a pause after each one.
const COUNT_PAUSE: Duration = Duration::from_secs(2);
const COMMIT_LENGTH: usize = 8;

/// The headers that are there, each as long as its tab.
#[derive(Default)]
struct Headers(HashMap<EntityId, Entity<SessionHeader>>);

impl Global for Headers {}

/// The header of a tab. The tab itself may be updating, so nothing of it is read here.
pub fn session_header(tab: Entity<AgentSessionTab>, _: &mut Window, cx: &mut App) -> AnyView {
    let tab_id = tab.entity_id();
    if let Some(header) = cx.default_global::<Headers>().0.get(&tab_id) {
        return header.clone().into();
    }
    let header = cx.new(|cx| SessionHeader::new(&tab, cx));
    cx.observe_release(&tab, move |_, cx| {
        cx.default_global::<Headers>().0.remove(&tab_id);
    })
    .detach();
    cx.default_global::<Headers>()
        .0
        .insert(tab_id, header.clone());
    header.into()
}

pub(crate) struct SessionHeader {
    tab: WeakEntity<AgentSessionTab>,
    /// The workspace whose changes are followed.
    watched: Option<(EntityId, [Subscription; 2])>,
    /// Whether something changed since the last count. Only a header on the screen counts.
    is_stale: bool,
    counting: Option<Task<()>>,
    /// Why there is no number.
    problem: Option<SharedString>,
    /// The part of a session with a worktree of its own.
    worktree: Option<SessionRepository>,
    _tab_observation: Subscription,
}

impl SessionHeader {
    fn new(tab: &Entity<AgentSessionTab>, cx: &mut Context<Self>) -> Self {
        Self {
            tab: tab.downgrade(),
            watched: None,
            is_stale: true,
            counting: None,
            problem: None,
            worktree: None,
            // The project of the tab can be loaded later than the tab.
            _tab_observation: cx.observe(tab, |_, _, cx| cx.notify()),
        }
    }

    fn watch(&mut self, owner: &Entity<Workspace>, cx: &mut Context<Self>) {
        if self
            .watched
            .as_ref()
            .is_some_and(|(watched, _)| *watched == owner.entity_id())
        {
            return;
        }
        let project = owner.read(cx).project().clone();
        let git_store = project.read(cx).git_store().clone();
        let subscriptions = [
            cx.subscribe(&git_store, |this, _, event: &GitStoreEvent, cx| {
                if matches!(
                    event,
                    GitStoreEvent::RepositoryUpdated(
                        _,
                        RepositoryEvent::StatusesChanged | RepositoryEvent::HeadChanged,
                        _
                    ) | GitStoreEvent::RepositoryAdded
                        | GitStoreEvent::RepositoryRemoved(_)
                        | GitStoreEvent::ActiveRepositoryChanged(_)
                ) {
                    this.changed(cx);
                }
            }),
            // The status of a new file stays the same while the agent goes on writing it.
            cx.subscribe(&project, |this, _, event: &project::Event, cx| {
                if matches!(event, project::Event::WorktreeUpdatedEntries(..)) {
                    this.changed(cx);
                }
            }),
        ];
        self.watched = Some((owner.entity_id(), subscriptions));
        self.is_stale = true;
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        if !self.is_stale {
            self.is_stale = true;
            cx.notify();
        }
    }

    /// Counts when it is time to. Called while the header is drawn, so a hidden tab never counts.
    fn count_if_stale(
        &mut self,
        session: SessionConversation,
        owner: &Entity<Workspace>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_stale || self.counting.is_some() {
            return;
        }
        self.is_stale = false;
        let owner = owner.downgrade();
        self.counting = Some(cx.spawn(async move |this, cx| {
            let counting = this.update(cx, |this, cx| {
                let owner = owner.upgrade()?;
                let workspace = owner.read(cx);
                let project = workspace.project().clone();
                this.worktree = open_session(workspace, cx).map(|session| session.part);
                if !project.read(cx).is_local() {
                    return None;
                }
                let repositories = changed_repositories(Some(session), &project, cx);
                (!repositories.is_empty()).then(|| count_changes(&repositories, cx))
            });
            let counts = match counting {
                Ok(Some(counting)) => Some(counting.await),
                Ok(None) => None,
                // The tab was closed.
                Err(_) => return,
            };
            let shown = this.update(cx, |this, cx| {
                match counts {
                    Some(Ok(lines)) => {
                        this.problem = None;
                        set_lines(session, Some(lines), cx);
                    }
                    Some(Err(error)) => {
                        log::error!("the changes of a session were not counted: {error:#}");
                        this.problem =
                            Some(format!("The lines could not be counted. {error:#}").into());
                        set_lines(session, None, cx);
                    }
                    None => {}
                }
                cx.notify();
            });
            if shown.is_err() {
                return;
            }
            cx.background_executor().timer(COUNT_PAUSE).await;
            this.update(cx, |this, cx| {
                this.counting = None;
                if this.is_stale {
                    cx.notify();
                }
            })
            // The tab was closed.
            .ok();
        }));
    }

    fn render_place(&self, owner: &Entity<Workspace>, cx: &App) -> impl IntoElement + use<> {
        let project = owner.read(cx).project().read(cx);
        let names = match &self.worktree {
            // The folder of a worktree says less than the checkout it came from.
            Some(part) => folder_name(&part.source_path),
            None => project
                .visible_worktrees(cx)
                .map(|worktree| worktree.read(cx).root_name_str().to_string())
                .collect::<Vec<_>>()
                .join(", "),
        };
        let branch = project.active_repository(cx).and_then(|repository| {
            let repository = repository.read(cx);
            match &repository.branch {
                Some(branch) => Some(branch.name().to_string()),
                None => Some(short_commit(&repository.head_commit.as_ref()?.sha)),
            }
        });
        let base = self.worktree.as_ref().map(|part| {
            part.base_branch
                .clone()
                .unwrap_or_else(|| short_commit(&part.base_sha))
        });
        render_place(names, base, branch, cx)
    }

    fn render_review(
        &self,
        session: SessionConversation,
        owner: &Entity<Workspace>,
        cx: &App,
    ) -> Option<impl IntoElement + use<>> {
        if owner
            .read(cx)
            .project()
            .read(cx)
            .repositories(cx)
            .is_empty()
        {
            return None;
        }
        let lines =
            SessionStore::try_global(cx).and_then(|store| store.read(cx).extras(session).lines);
        let explanation = self
            .problem
            .clone()
            .unwrap_or_else(|| "All changes in this project since the session began".into());
        let metrics = Metrics::get(cx);
        let owner = owner.downgrade();
        let button = ButtonLike::new("review-session")
            .height(metrics.header_button.rems().into())
            .aria_label(match lines {
                Some(lines) => format!(
                    "Review Code, {} lines added, {} removed",
                    lines.added, lines.removed
                ),
                None => "Review Code".to_string(),
            })
            .tab_index(0_isize)
            .child(
                h_flex()
                    .debug_selector(|| "review-session".into())
                    .gap_1p5()
                    .child(
                        Icon::new(IconName::Diff)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(Label::new("Review Code").size(metrics.bar_label_size()))
                    .children(lines.map(|lines| {
                        DiffStat::new(
                            "session-lines",
                            lines.added as usize,
                            lines.removed as usize,
                        )
                        .label_size(metrics.bar_label_size())
                    })),
            )
            .tooltip(Tooltip::text(explanation))
            .on_click({
                let owner = owner.clone();
                move |_, window, cx| {
                    if let Some(owner) = owner.upgrade() {
                        open_review(&owner, Some(session), ReviewKind::SinceStart, window, cx);
                    }
                }
            });
        let has_worktree = self.worktree.is_some();
        let menu = PopoverMenu::new("review-session-menu")
            .trigger_with_tooltip(
                IconButton::new("review-session-choices", IconName::ChevronDown)
                    .icon_size(IconSize::XSmall)
                    .icon_color(Color::Muted)
                    .tab_index(0_isize)
                    .aria_label("More Ways to Review"),
                Tooltip::text("More Ways to Review"),
            )
            .anchor(Anchor::TopRight)
            .menu(move |window, cx| {
                Some(review_menu(
                    owner.clone(),
                    session,
                    has_worktree,
                    window,
                    cx,
                ))
            });
        Some(SplitButton::new(button, menu.into_any_element()).style(SplitButtonStyle::Transparent))
    }
}

fn set_lines(session: SessionConversation, lines: Option<LineCounts>, cx: &mut App) {
    if let Some(store) = SessionStore::try_global(cx) {
        store.update(cx, |store, cx| {
            store.update_extras(session, |extras| extras.lines = lines, cx);
        });
    }
}

fn short_commit(commit: &str) -> String {
    commit.get(..COMMIT_LENGTH).unwrap_or(commit).to_string()
}

fn render_place(
    project: String,
    base: Option<String>,
    branch: Option<String>,
    cx: &App,
) -> impl IntoElement + use<> {
    let size = Metrics::get(cx).bar_label_size();
    let muted_icon = |name| {
        Icon::new(name)
            .size(IconSize::XSmall)
            .color(Color::Muted)
            .into_any_element()
    };
    let label = |text: String| {
        div()
            .min_w_0()
            .child(Label::new(text).size(size).truncate())
    };
    h_flex()
        .min_w_0()
        .flex_1()
        .gap_1p5()
        .child(label(project))
        .when(branch.is_some(), |this| {
            this.child(div().ml_1p5().child(muted_icon(IconName::GitBranch)))
        })
        .when_some(base.filter(|_| branch.is_some()), |this, base| {
            this.child(label(base))
                .child(muted_icon(IconName::ArrowRight))
        })
        .children(branch.map(label))
}

fn review_menu(
    owner: WeakEntity<Workspace>,
    session: SessionConversation,
    has_worktree: bool,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    let entry =
        |label: &'static str,
         act: fn(&Entity<Workspace>, SessionConversation, &mut Window, &mut App)| {
            let owner = owner.clone();
            ContextMenuEntry::new(label).handler(move |window, cx| {
                if let Some(owner) = owner.upgrade() {
                    act(&owner, session, window, cx);
                }
            })
        };
    let entries = [
        entry(
            "All Changes of the Session",
            |owner, session, window, cx| {
                open_review(owner, Some(session), ReviewKind::SinceStart, window, cx);
            },
        ),
        entry("Only Uncommitted Changes", |owner, session, window, cx| {
            open_review(owner, Some(session), ReviewKind::Uncommitted, window, cx);
        }),
    ];
    let further = [
        // A session in the project folder has nothing to bring back.
        entry("Bring Changes Back…", |owner, _, window, cx| {
            bring_back_modal::open_dialog(owner, window, cx);
        })
        .disabled(!has_worktree),
        entry("Create Pull Request…", |owner, _, window, cx| {
            create_pull_request(owner, window, cx);
        }),
    ];
    ContextMenu::build(window, cx, move |menu, _, _| {
        menu.extend(entries).separator().extend(further)
    })
}

/// The folders of a session whose project is not loaded.
fn saved_folders(session: SessionConversation, cx: &App) -> Option<String> {
    let folders = match session {
        SessionConversation::Thread(thread_id) => ThreadMetadataStore::try_global(cx)?
            .read(cx)
            .entry(thread_id)?
            .folder_paths()
            .clone(),
        SessionConversation::Terminal(terminal_id) => TerminalThreadMetadataStore::try_global(cx)?
            .read(cx)
            .entry(terminal_id)?
            .folder_paths()
            .clone(),
    };
    let names = folders
        .ordered_paths()
        .map(|path| folder_name(path))
        .collect::<Vec<_>>();
    Some(names.join(", "))
}

impl Render for SessionHeader {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let line = h_flex()
            .debug_selector(|| "session-header".into())
            .w_full()
            .h(ToolWindowHeader::height(cx))
            .pl(metrics.header_inset.rems())
            .pr(metrics.header_inset_end.rems())
            .gap(metrics.action_gap.rems())
            .justify_between();
        let Some(tab) = self.tab.upgrade() else {
            return line;
        };
        let (session, owner) = {
            let tab = tab.read(cx);
            (tab.session(), tab.owner())
        };
        let Some(owner) = owner else {
            return line.children(
                saved_folders(session, cx).map(|folders| render_place(folders, None, None, cx)),
            );
        };
        self.watch(&owner, cx);
        self.count_if_stale(session, &owner, cx);
        line.child(self.render_place(&owner, cx))
            .children(self.render_review(session, &owner, cx))
    }
}
