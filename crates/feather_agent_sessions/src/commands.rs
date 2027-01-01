//! What the tool window does to sessions and projects, and the menus that offer it.

use std::{path::PathBuf, rc::Rc, time::Duration};

use agent::ThreadStore;
use agent_ui::{
    Agent, AgentPanel, AgentSessionTab, SessionConversation, SessionExtras, SessionGroupId,
    SessionProject, SessionStore, can_keep_running, draft_prompt_store,
    feather_outside_sessions::ContinueAs,
    keep_entry, load_project, open_session,
    terminal_thread_metadata_store::TerminalThreadMetadataStore,
    thread_metadata_store::{ThreadMetadata, ThreadMetadataStore},
    thread_worktree_archive::cleanup_thread_archived_worktrees,
};
use chrono::Utc;
use editor::{Editor, EditorEvent};
use feather_schedules::ScheduledJob;
use git_ui_core::feather_session_records::session_at;
use gpui::{
    AnyWindowHandle, App, ClipboardItem, Context, DismissEvent, Entity, Focusable as _,
    PathPromptOptions, Pixels, Point, PromptLevel, SharedString, WeakEntity, Window,
};
use menu::Confirm;
use settings::Settings as _;
use ui::{ContextMenu, ContextMenuEntry, PopoverMenu, ToolWindowHeader, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    MultiWorkspace, OpenMode, OpenOptions, OpenTerminal, SaveIntent, Workspace,
    notifications::NotifyTaskExt as _,
};
use zed_actions::feather_agent_sessions::{
    CopySessionId, DeleteSelected, RenameSelected, ToggleArchived, ToggleKeepRunning, TogglePinned,
    ToggleUnread,
};

use crate::{
    model::{Grouping, ProjectKey, Row, RowId, Scope, Section, Session, ViewOptions, cost_text},
    outside_commands::began_elsewhere,
    outside_sessions::OutsideSessionsSettings,
    session_panel::{AgentSessionsPanel, Rename, RenameTarget},
};

const REPOSITORY_CHECKS: usize = 50;
const REPOSITORY_WAIT: Duration = Duration::from_millis(100);

impl AgentSessionsPanel {
    pub(crate) fn open_conversation(
        &mut self,
        conversation: SessionConversation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_conversation_as(conversation, None, window, cx);
    }

    /// `form` is how a session that was not started in Feather goes on.
    pub(crate) fn open_conversation_as(
        &mut self,
        conversation: SessionConversation,
        form: Option<ContinueAs>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ended = self
            .list
            .read(cx)
            .loaded_panel(conversation, cx)
            .filter(|(panel, _)| panel.read(cx).joined_session_has_ended(conversation));
        let Some((panel, panel_window)) = ended else {
            self.open_listed_conversation(conversation, form, window, cx);
            return;
        };
        let panel_window = panel_window.unwrap_or_else(|| window.window_handle());
        cx.spawn_in(window, async move |this, cx| {
            let leaving = panel_window.update(cx, |_, window, cx| {
                panel.update(cx, |panel, cx| {
                    panel.leave_ended_session(conversation, window, cx)
                })
            });
            if let Some(leaving) = leaving.log_err() {
                leaving.await;
            }
            this.update_in(cx, |this, window, cx| {
                this.open_listed_conversation(conversation, form, window, cx);
            })
            .log_err();
        })
        .detach();
    }

    fn open_listed_conversation(
        &mut self,
        conversation: SessionConversation,
        form: Option<ContinueAs>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let list = self.list.read(cx);
        let Some(session) = list.session(conversation) else {
            return;
        };
        let project = SessionProject {
            folders: session.folders.clone(),
            remote: session.remote.clone(),
        };
        // A loaded session goes on even when its folder is gone.
        let is_loaded = list.loaded_panel(conversation, cx).is_some();
        let outside = self.prepare_outside(session, form, is_loaded, cx);
        let this = cx.weak_entity();
        let fs = self.project.read(cx).fs().clone();
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let opening = window.spawn(cx, async move |cx| {
                if project.remote.is_none() && !is_loaded {
                    for folder in project.folders.ordered_paths() {
                        anyhow::ensure!(
                            fs.is_dir(folder).await,
                            "The folder {} is not there, so this session cannot be opened.",
                            folder.display()
                        );
                    }
                }
                let Some(conversation) = outside.continue_as(conversation, this, cx).await? else {
                    return Ok(());
                };
                cx.update(|window, cx| open_session(conversation, project, true, window, cx))?
                    .await?;
                anyhow::Ok(())
            });
            opening.detach_and_notify_err(workspace, window, cx);
        });
    }

    pub(crate) fn rename_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = match &self.selected {
            Some(RowId::Session(conversation)) => RenameTarget::Session(*conversation),
            Some(RowId::Section(Section::Group(group))) => RenameTarget::Group(*group),
            _ => return,
        };
        self.start_rename(target, window, cx);
    }

    pub(crate) fn start_rename(
        &mut self,
        target: RenameTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let list = self.list.read(cx);
        let name = match target {
            RenameTarget::Session(conversation) => list
                .session(conversation)
                .map(|session| session.title.clone()),
            RenameTarget::Group(group) => list
                .groups
                .iter()
                .find(|(id, _)| *id == group)
                .map(|(_, name)| name.clone()),
        };
        let Some(name) = name else {
            return;
        };
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_text(name, window, cx);
            editor.select_all(&editor::actions::SelectAll, window, cx);
            editor
        });
        let subscription = cx.subscribe_in(&editor, window, |this, _, event, window, cx| {
            if let EditorEvent::Blurred = event {
                this.finish_rename(true, window, cx);
            }
        });
        window.focus(&editor.focus_handle(cx), cx);
        self.rename = Some(Rename {
            target,
            editor,
            _subscription: subscription,
        });
        cx.notify();
    }

    pub(crate) fn finish_rename(
        &mut self,
        keeps_name: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(rename) = self.rename.take() else {
            return;
        };
        let name = rename.editor.read(cx).text(cx).trim().to_string();
        if rename.editor.focus_handle(cx).is_focused(window) {
            window.focus(&self.focus_handle, cx);
        }
        if keeps_name && !name.is_empty() {
            match rename.target {
                RenameTarget::Session(conversation) => {
                    self.rename_session(conversation, name.into(), window, cx);
                }
                RenameTarget::Group(group) => {
                    if let Some(store) = SessionStore::try_global(cx) {
                        store.update(cx, |store, cx| store.rename_group(group, name.into(), cx));
                    }
                }
            }
            self.list.update(cx, |list, cx| list.rebuild(cx));
        }
        cx.notify();
    }

    fn rename_session(
        &mut self,
        conversation: SessionConversation,
        name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let list = self.list.read(cx);
        // A session keeps its name when the user leaves the field without a change.
        if list
            .session(conversation)
            .is_none_or(|session| session.title == name)
        {
            return;
        }
        let loaded = list.loaded_panel(conversation, cx);
        if self.is_unopened(conversation, cx) {
            self.change_extras(
                &[conversation],
                |extras| extras.name = Some(name.clone()),
                cx,
            );
            return;
        }
        match conversation {
            SessionConversation::Thread(thread_id) => {
                if let Some(store) = ThreadMetadataStore::try_global(cx) {
                    store.update(cx, |store, cx| {
                        store.set_title_override(thread_id, name.clone(), cx)
                    });
                }
                // The agent keeps the name too, while it runs.
                if let Some((panel, handle)) = loaded {
                    in_window_of(handle, window, cx, move |window, cx| {
                        let view = panel
                            .read(cx)
                            .conversation_view_for_id(&thread_id, cx)
                            .and_then(|view| view.read(cx).root_thread_view());
                        if let Some(view) = view {
                            view.update(cx, |view, cx| view.sync_renamed_title(name, window, cx));
                        }
                    });
                }
            }
            SessionConversation::Terminal(terminal_id) => match loaded {
                Some((panel, _)) => {
                    panel.update(cx, |panel, cx| panel.rename_terminal(terminal_id, name, cx));
                }
                None => {
                    if let Some(store) = TerminalThreadMetadataStore::try_global(cx) {
                        store.update(cx, |store, cx| store.rename_terminal(terminal_id, name, cx));
                    }
                }
            },
        }
    }

    pub(crate) fn change_extras(
        &mut self,
        targets: &[SessionConversation],
        change: impl Fn(&mut SessionExtras),
        cx: &mut Context<Self>,
    ) {
        let Some(store) = SessionStore::try_global(cx) else {
            return;
        };
        store.update(cx, |store, cx| {
            for &conversation in targets {
                store.update_extras(conversation, &change, cx);
            }
        });
        self.list.update(cx, |list, cx| list.rebuild(cx));
    }

    /// Whether the test holds for each of the sessions.
    fn all_are(
        &self,
        targets: &[SessionConversation],
        test: fn(&Session) -> bool,
        cx: &App,
    ) -> bool {
        let list = self.list.read(cx);
        targets
            .iter()
            .all(|conversation| list.session(*conversation).is_some_and(test))
    }

    pub(crate) fn toggle_pinned(
        &mut self,
        targets: Vec<SessionConversation>,
        cx: &mut Context<Self>,
    ) {
        let is_pinned = self.all_are(&targets, |session| session.extras.pinned_at.is_some(), cx);
        let now = Utc::now();
        self.change_extras(
            &targets,
            |extras| {
                extras.pinned_at = (!is_pinned).then(|| extras.pinned_at.unwrap_or(now));
            },
            cx,
        );
    }

    pub(crate) fn toggle_unread(
        &mut self,
        targets: Vec<SessionConversation>,
        cx: &mut Context<Self>,
    ) {
        let is_unread = self.all_are(&targets, |session| session.extras.unread, cx);
        self.change_extras(&targets, |extras| extras.unread = !is_unread, cx);
    }

    /// Those of the sessions that can go on when their window closes.
    fn that_can_keep_running(
        &self,
        targets: &[SessionConversation],
        cx: &App,
    ) -> Vec<SessionConversation> {
        let list = self.list.read(cx);
        targets
            .iter()
            .copied()
            .filter(|conversation| {
                list.session(*conversation).is_some_and(|session| {
                    !session.elsewhere.is_unopened
                        && !session.elsewhere.is_in_background
                        && can_keep_running(*conversation, &session.agent, cx)
                })
            })
            .collect()
    }

    pub(crate) fn toggle_keep_running(
        &mut self,
        targets: Vec<SessionConversation>,
        cx: &mut Context<Self>,
    ) {
        let targets = self.that_can_keep_running(&targets, cx);
        let is_kept = self.all_are(&targets, |session| session.extras.keeps_running, cx);
        self.change_extras(&targets, |extras| extras.keeps_running = !is_kept, cx);
    }

    fn move_to_group(
        &mut self,
        targets: Vec<SessionConversation>,
        group: Option<SessionGroupId>,
        cx: &mut Context<Self>,
    ) {
        self.change_extras(
            &targets,
            |extras| {
                extras.group = group;
                // A pinned session would stay with the pinned ones.
                if group.is_some() {
                    extras.pinned_at = None;
                }
            },
            cx,
        );
    }

    fn new_group(
        &mut self,
        targets: Vec<SessionConversation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = SessionStore::try_global(cx) else {
            return;
        };
        let created = store.update(cx, |store, cx| store.create_group("New Group".into(), cx));
        cx.spawn_in(window, async move |this, cx| {
            let group = created.await?;
            this.update_in(cx, |this, window, cx| {
                this.move_to_group(targets, Some(group), cx);
                this.start_rename(RenameTarget::Group(group), window, cx);
            })
        })
        .detach_and_notify_err(self.workspace.clone(), window, cx);
    }

    pub(crate) fn toggle_archived(
        &mut self,
        targets: Vec<SessionConversation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if targets.is_empty() {
            return;
        }
        let archive = !self.all_are(&targets, |session| session.archived, cx);
        let list = self.list.read(cx);
        let busy = targets
            .iter()
            .filter(|conversation| list.session(**conversation).is_some_and(Session::is_busy))
            .count();
        let paused = targets
            .iter()
            .filter(|conversation| {
                let jobs = list.waiting_jobs(**conversation);
                !list.session(**conversation).is_some_and(Session::is_busy)
                    && !jobs.is_empty()
                    && jobs.iter().all(ScheduledJob::is_limit_reset)
            })
            .count();
        let waiting = targets
            .iter()
            .filter(|conversation| {
                !list.session(**conversation).is_some_and(Session::is_busy)
                    && list
                        .waiting_jobs(**conversation)
                        .iter()
                        .any(|job| !job.is_limit_reset())
            })
            .count();
        let only_kept = targets
            .iter()
            .filter(|conversation| {
                !list.session(**conversation).is_some_and(Session::is_busy)
                    && list.waiting_jobs(**conversation).is_empty()
                    && !list.keep_texts(**conversation).is_empty()
            })
            .count();
        if !archive || busy + paused + waiting + only_kept == 0 {
            self.set_archived(targets, archive, window, cx);
            return;
        }
        let question = match (busy + paused, waiting, only_kept) {
            (1, 0, 0) if paused == 1 => {
                "An agent is paused until its usage limit resets. Archive and stop it?".to_string()
            }
            (_, 0, 0) if busy == 0 => format!(
                "{paused} agents are paused until their usage limits reset. Archive and stop them?"
            ),
            (1, 0, 0) => "An agent is still working. Archive and stop it?".to_string(),
            (_, 0, 0) => format!("{busy} agents are still working. Archive and stop them?"),
            (0, 1, 0) => {
                "An agent waits for its next scheduled run. Archive and end its jobs?".to_string()
            }
            (0, _, 0) => format!(
                "{waiting} agents wait for their next scheduled runs. Archive and end their jobs?"
            ),
            (0, 0, 1) => "A session is kept running. Archive and end it?".to_string(),
            (0, 0, _) => format!("{only_kept} sessions are kept running. Archive and end them?"),
            (_, _, 0) => format!(
                "{} agents are still working or have scheduled jobs. Archive and stop them?",
                busy + paused + waiting
            ),
            _ => format!(
                "{} sessions are still working, have scheduled jobs or are kept running. Archive \
                 and end them?",
                busy + paused + waiting + only_kept
            ),
        };
        let details = jobs_detail(&self.jobs_of(&targets, cx))
            .into_iter()
            .chain(kept_detail(&self.keep_texts_of(&targets, cx)))
            .collect::<Vec<_>>();
        let detail = (!details.is_empty()).then(|| details.join(" "));
        let answer = window.prompt(
            PromptLevel::Warning,
            &question,
            detail.as_deref(),
            &["Archive", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await? == 0 {
                this.update_in(cx, |this, window, cx| {
                    this.set_archived(targets, true, window, cx);
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    /// What ends with these sessions.
    fn jobs_of(&self, targets: &[SessionConversation], cx: &App) -> Vec<ScheduledJob> {
        let list = self.list.read(cx);
        targets
            .iter()
            .flat_map(|conversation| list.waiting_jobs(*conversation))
            .collect()
    }

    /// Who keeps these sessions running. Each text once.
    fn keep_texts_of(&self, targets: &[SessionConversation], cx: &App) -> Vec<String> {
        let list = self.list.read(cx);
        let mut texts = Vec::new();
        for text in targets
            .iter()
            .flat_map(|conversation| list.keep_texts(*conversation))
        {
            if !texts.contains(&text) {
                texts.push(text);
            }
        }
        texts
    }

    fn set_archived(
        &mut self,
        targets: Vec<SessionConversation>,
        archive: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let worktree = match targets.as_slice() {
            [only] if archive => self.worktree_of(*only, cx),
            _ => None,
        };
        self.note_archived(&targets, archive, cx);
        for &conversation in &targets {
            if self.is_unopened(conversation, cx) {
                continue;
            }
            let list = self.list.read(cx);
            let is_terminal = matches!(conversation, SessionConversation::Terminal(_));
            let is_busy = list.session(conversation).is_some_and(Session::is_busy);
            let goes_on = !list.waiting_jobs(conversation).is_empty()
                || !list.keep_texts(conversation).is_empty();
            // An archived session does not go on unseen. Its conversation is kept.
            if archive
                && (is_terminal || is_busy || goes_on)
                && let Some((panel, handle)) = list.loaded_panel(conversation, cx)
            {
                in_window_of(handle, window, cx, move |window, cx| {
                    panel.update(cx, |panel, cx| {
                        panel.stop_session(conversation, window, cx);
                        if goes_on && let SessionConversation::Thread(thread_id) = conversation {
                            panel.end_thread(thread_id, window, cx);
                        }
                    });
                });
            }
            match conversation {
                SessionConversation::Thread(thread_id) => {
                    if let Some(store) = ThreadMetadataStore::try_global(cx) {
                        store.update(cx, |store, cx| {
                            if archive {
                                store.archive(thread_id, None, cx);
                            } else {
                                store.unarchive(thread_id, cx);
                            }
                        });
                    }
                }
                SessionConversation::Terminal(_) => self.change_extras(
                    &[conversation],
                    |extras| extras.terminal_archived = archive,
                    cx,
                ),
            }
        }
        if archive {
            close_tabs(targets, cx);
        }
        self.list.update(cx, |list, cx| list.rebuild(cx));
        if let Some((project, folder, branch)) = worktree {
            self.offer_worktree_removal(project, folder, branch, window, cx);
        }
    }

    /// The project, the folder and the branch of a session that has a worktree.
    fn worktree_of(
        &self,
        conversation: SessionConversation,
        cx: &App,
    ) -> Option<(SessionProject, PathBuf, String)> {
        let session = self.list.read(cx).session(conversation)?;
        if session.remote.is_some() || session.elsewhere.is_unopened {
            return None;
        }
        session.folders.ordered_paths().find_map(|folder| {
            let record = session_at(folder, cx)?;
            let branch = record.repository_at(folder)?.branch.clone();
            let project = SessionProject {
                folders: session.folders.clone(),
                remote: None,
            };
            Some((project, folder.clone(), branch))
        })
    }

    fn offer_worktree_removal(
        &mut self,
        project: SessionProject,
        folder: PathBuf,
        branch: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let detail = format!(
            "The worktree in {} and its branch “{branch}” stay until you remove them. Before \
             anything is removed, Feather names what would be lost and asks again.",
            folder.display()
        );
        let answer = window.prompt(
            PromptLevel::Info,
            "Remove the worktree of this session too?",
            Some(&detail),
            &["Remove Worktree…", "Keep Worktree"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await? == 0 {
                this.update_in(cx, |this, window, cx| {
                    this.ask_about_project(
                        project,
                        Some(folder),
                        feather_sessions::open_remove_dialog,
                        window,
                        cx,
                    );
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    /// Opens a dialog about a project once its repositories are known. The project on the screen
    /// stays there.
    fn ask_about_project(
        &mut self,
        project: SessionProject,
        repository: Option<PathBuf>,
        open_dialog: fn(&Entity<Workspace>, &mut Window, &mut App),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let loading = load_project(project, window, cx);
            let asking = window.spawn(cx, async move |cx| {
                let target = loading.await?;
                let project = target.read_with(cx, |workspace, _| workspace.project().clone());
                project
                    .read_with(cx, |project, cx| project.wait_for_initial_scan(cx))
                    .await;
                for _ in 0..REPOSITORY_CHECKS {
                    let is_known = project.read_with(cx, |project, cx| {
                        project.repositories(cx).values().any(|known| {
                            repository.as_ref().is_none_or(|folder| {
                                known.read(cx).work_directory_abs_path.as_ref() == folder.as_path()
                            })
                        })
                    });
                    if is_known {
                        break;
                    }
                    cx.background_executor().timer(REPOSITORY_WAIT).await;
                }
                cx.update(|window, cx| open_dialog(&target, window, cx))
            });
            asking.detach_and_notify_err(workspace, window, cx);
        });
    }

    pub(crate) fn ask_to_delete(
        &mut self,
        targets: Vec<SessionConversation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let list = self.list.read(cx);
        let sessions = targets
            .iter()
            .filter_map(|conversation| list.session(*conversation))
            .collect::<Vec<_>>();
        let only_hides = sessions.iter().all(|session| began_elsewhere(session));
        let (action, end) = if only_hides {
            ("Hide", " from the list")
        } else {
            ("Delete", "")
        };
        let question = match sessions.as_slice() {
            [] => return,
            [only] => format!("{action} “{}”{end}?", only.title),
            _ => format!("{action} {} sessions{end}?", sessions.len()),
        };
        let has_worktree = targets
            .iter()
            .any(|conversation| self.worktree_of(*conversation, cx).is_some());
        let jobs = self.jobs_of(&targets, cx);
        let kept = self.keep_texts_of(&targets, cx);
        let detail = delete_detail(&sessions, &jobs, &kept, has_worktree);
        let answer = window.prompt(
            PromptLevel::Warning,
            &question,
            Some(&detail),
            &[action, "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await? == 0 {
                this.update_in(cx, |this, window, cx| this.delete(targets, window, cx))?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn delete(
        &mut self,
        targets: Vec<SessionConversation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for &conversation in &targets {
            let origin = self.origin_of(conversation, cx);
            if self.is_unopened(conversation, cx) {
                if let Some(origin) = origin {
                    origin.hide(cx);
                }
                self.marked.remove(&conversation);
                continue;
            }
            let loaded = self.list.read(cx).loaded_panel(conversation, cx);
            match conversation {
                SessionConversation::Thread(thread_id) => {
                    if let Some(store) = ThreadMetadataStore::try_global(cx) {
                        let metadata = store.read(cx).entry(thread_id).cloned();
                        store.update(cx, |store, cx| store.delete(thread_id, cx));
                        if let Some(metadata) = metadata {
                            let is_kept = origin.as_ref().is_some_and(|origin| origin.is_elsewhere);
                            self.delete_from_agent(metadata, is_kept, cx);
                        }
                    }
                    if let Some((panel, handle)) = loaded {
                        in_window_of(handle, window, cx, move |window, cx| {
                            panel.update(cx, |panel, cx| {
                                panel.remove_thread_without_activating_draft(thread_id, window, cx)
                            });
                        });
                    }
                    draft_prompt_store::delete(thread_id, cx).detach_and_log_err(cx);
                }
                SessionConversation::Terminal(terminal_id) => {
                    if let Some((panel, handle)) = loaded {
                        in_window_of(handle, window, cx, move |window, cx| {
                            panel.update(cx, |panel, cx| {
                                panel.close_terminal_without_activating_draft(
                                    terminal_id,
                                    window,
                                    cx,
                                )
                            });
                        });
                    }
                    if let Some(store) = TerminalThreadMetadataStore::try_global(cx) {
                        store.update(cx, |store, cx| store.delete(terminal_id, cx));
                    }
                }
            }
            if let Some(store) = SessionStore::try_global(cx) {
                store.update(cx, |store, cx| store.forget(conversation, cx));
            }
            // What the agent keeps would come back as a session of another program.
            if let Some(origin) = origin {
                origin.hide(cx);
            }
            self.marked.remove(&conversation);
        }
        close_tabs(targets, cx);
        self.list.update(cx, |list, cx| list.rebuild(cx));
    }

    /// Deletes the conversation of a thread where its agent keeps it, if the agent can. One that was
    /// not started in Feather is kept there.
    fn delete_from_agent(&self, metadata: ThreadMetadata, is_kept: bool, cx: &mut Context<Self>) {
        if is_kept {
            let thread_id = metadata.thread_id;
            cx.spawn(async move |_, cx| cleanup_thread_archived_worktrees(thread_id, cx).await)
                .detach();
            return;
        }
        let panel = self
            .workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).panel::<AgentPanel>(cx));
        let Some(panel) = panel else {
            return;
        };
        let Some(session_id) = metadata.session_id.clone() else {
            return;
        };
        let agent = Agent::from(metadata.agent_id.clone());
        let server = agent.server(self.project.read(cx).fs().clone(), ThreadStore::global(cx));
        let connections = panel.read(cx).connection_store().clone();
        let connection = connections.update(cx, |connections, cx| {
            connections.request_connection(agent, server, cx)
        });
        let connected = connection.read(cx).wait_for_connection();
        let thread_id = metadata.thread_id;
        cx.spawn(async move |_, cx| {
            cleanup_thread_archived_worktrees(thread_id, cx).await;
            let state = connected.await?;
            let deletion = cx.update(|cx| {
                state
                    .connection
                    .session_list(cx)
                    .filter(|sessions| sessions.supports_delete())
                    .map(|sessions| sessions.delete_session(&session_id, cx))
            });
            if let Some(deletion) = deletion {
                deletion.await?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(crate) fn copy_session_id(&self, conversation: SessionConversation, cx: &mut App) {
        let id = self
            .list
            .read(cx)
            .session(conversation)
            .and_then(|session| session.external_id.clone());
        if let Some(id) = id {
            cx.write_to_clipboard(ClipboardItem::new_string(id.to_string()));
        }
    }

    fn copy_session_info(&self, conversation: SessionConversation, cx: &mut App) {
        let list = self.list.read(cx);
        let Some(session) = list.session(conversation) else {
            return;
        };
        let (_, agent) = self.agent_of(session, cx);
        let folders = session
            .folders
            .ordered_paths()
            .map(|folder| folder.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let mut lines = vec![
            format!("Title: {}", session.title),
            format!("Agent: {agent}"),
            format!("Folder: {folders}"),
        ];
        let branch = list
            .facts(&session.project)
            .and_then(|facts| facts.branch.clone());
        if let Some(branch) = branch {
            lines.push(format!("Project branch: {branch}"));
        }
        if let Some(branch) = &session.elsewhere.branch {
            lines.push(format!("Session branch: {branch}"));
        }
        if let Some(id) = &session.external_id {
            lines.push(format!("Session id: {id}"));
        }
        lines.push(format!("Last activity: {}", session.time.to_rfc3339()));
        if let Some(cost) = cost_text(&session.extras.costs) {
            lines.push(format!("Cost: {cost}"));
        }
        cx.write_to_clipboard(ClipboardItem::new_string(lines.join("\n")));
    }

    fn new_session(
        &mut self,
        project: SessionProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let loading = load_project(project.clone(), window, cx);
            let starting = window.spawn(cx, async move |cx| {
                let target = loading.await?;
                let conversation = cx
                    .update(|window, cx| {
                        feather_sessions::start_session_now(target, None, window, cx)
                    })?
                    .await?;
                cx.update(|window, cx| open_session(conversation, project, true, window, cx))?
                    .await?;
                anyhow::Ok(())
            });
            starting.detach_and_notify_err(workspace, window, cx);
        });
    }

    fn open_project(
        &mut self,
        project: SessionProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            if project.remote.is_none() {
                open_folders(project, OpenMode::Activate, workspace, window, cx);
                return;
            }
            let loading = load_project(project, window, cx);
            let shown = window.spawn(cx, async move |cx| {
                let target = loading.await?;
                cx.update(|window, cx| activate(&target, window, cx))
            });
            shown.detach_and_notify_err(workspace, window, cx);
        });
    }

    fn open_in_new_window(
        &mut self,
        project: SessionProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten() else {
                return;
            };
            let held = multi_workspace.read(cx).workspace_for_paths(
                &project.folders,
                project.remote.as_ref(),
                cx,
            );
            match held {
                Some(held) => {
                    let key = held.read(cx).project_group_key(cx);
                    let moving = multi_workspace.update(cx, |multi_workspace, cx| {
                        multi_workspace.open_project_group_in_new_window(&key, window, cx)
                    });
                    moving.detach_and_notify_err(workspace, window, cx);
                }
                None => open_folders(project, OpenMode::NewWindow, workspace, window, cx),
            }
        });
    }

    pub(crate) fn add_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Add Folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Some(folders) = chosen.await?? {
                this.update(cx, |this, cx| {
                    this.list.update(cx, |list, cx| {
                        for folder in folders {
                            list.add_folder(folder, cx);
                        }
                    });
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_notify_err(self.workspace.clone(), window, cx);
    }

    fn set_view_options(&mut self, change: impl FnOnce(&mut ViewOptions), cx: &mut Context<Self>) {
        self.list.update(cx, |list, cx| {
            let mut options = list.options();
            change(&mut options);
            list.set_options(options, cx);
        });
    }

    fn collapse_all(&mut self, cx: &mut Context<Self>) {
        let sections = self.rows.iter().filter_map(|row| match row {
            Row::Section(section) => Some(section.clone()),
            _ => None,
        });
        self.collapsed.extend(sections);
        self.more.clear();
        self.rebuild_rows(cx);
    }

    fn expand_all(&mut self, cx: &mut Context<Self>) {
        self.collapsed.clear();
        self.rebuild_rows(cx);
    }

    fn mark_all_read(&mut self, cx: &mut Context<Self>) {
        let unread = self
            .list
            .read(cx)
            .sessions
            .iter()
            .filter(|session| session.extras.unread)
            .map(|session| session.conversation)
            .collect::<Vec<_>>();
        self.change_extras(&unread, |extras| extras.unread = false, cx);
    }

    // The menus

    pub(crate) fn open_row_menu(
        &mut self,
        index: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let menu = match self.rows.get(index).cloned() {
            Some(Row::Session { conversation, .. }) => self.session_menu(conversation, window, cx),
            Some(Row::Section(Section::Project(project))) => self.project_menu(project, window, cx),
            Some(Row::Section(Section::Group(group))) => Some(self.group_menu(group, window, cx)),
            _ => None,
        };
        let Some(menu) = menu else {
            return;
        };
        window.focus(&menu.focus_handle(cx), cx);
        let subscription =
            cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
                let has_focus = this
                    .context_menu
                    .as_ref()
                    .is_some_and(|(menu, ..)| menu.focus_handle(cx).contains_focused(window, cx));
                if has_focus {
                    window.focus(&this.focus_handle, cx);
                }
                this.context_menu = None;
                cx.notify();
            });
        self.context_menu = Some((menu, position, subscription));
        cx.notify();
    }

    fn session_menu(
        &self,
        clicked: SessionConversation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ContextMenu>> {
        let targets = self.targets();
        let is_single = targets.len() <= 1;
        let is_pinned = self.all_are(&targets, |session| session.extras.pinned_at.is_some(), cx);
        let is_unread = self.all_are(&targets, |session| session.extras.unread, cx);
        let is_archived = self.all_are(&targets, |session| session.archived, cx);
        let can_be_kept = self.that_can_keep_running(&targets, cx);
        let is_kept = self.all_are(&can_be_kept, |session| session.extras.keeps_running, cx);
        let list = self.list.read(cx);
        let session = list.session(clicked)?;
        let has_id = session.external_id.is_some();
        let forms = self.forms_of(session, cx);
        let is_loaded = list.loaded_panel(clicked, cx).is_some();
        let current_group = session.extras.group;
        let groups = list.groups.clone();
        let this = cx.weak_entity();
        let focus_handle = self.focus_handle.clone();

        Some(ContextMenu::build(window, cx, move |menu, _, _| {
            let on_targets =
                |run: fn(&mut Self, Vec<SessionConversation>, &mut Window, &mut Context<Self>)| {
                    let targets = targets.clone();
                    handler(&this, move |this, window, cx| {
                        run(this, targets.clone(), window, cx)
                    })
                };
            let mut menu = menu.context(focus_handle);
            if is_single {
                menu = menu.entry(
                    "Open",
                    Some(Box::new(Confirm)),
                    handler(&this, move |this, window, cx| {
                        this.open_conversation(clicked, window, cx)
                    }),
                );
                // With one form, "Open" says enough.
                if forms.len() > 1 {
                    for form in &forms {
                        let form = *form;
                        let label = match form {
                            ContinueAs::Chat => "Open as Chat",
                            ContinueAs::Terminal => "Open in Terminal",
                        };
                        menu = menu.item(
                            // It would run twice.
                            ContextMenuEntry::new(label)
                                .disabled(is_loaded)
                                .handler(handler(&this, move |this, window, cx| {
                                    this.open_conversation_as(clicked, Some(form), window, cx)
                                })),
                        );
                    }
                }
                menu = menu
                    .entry(
                        "Rename…",
                        Some(Box::new(RenameSelected)),
                        handler(&this, move |this, window, cx| {
                            this.start_rename(RenameTarget::Session(clicked), window, cx)
                        }),
                    )
                    .separator();
            }
            menu = menu.entry(
                if is_pinned { "Unpin" } else { "Pin" },
                Some(Box::new(TogglePinned)),
                on_targets(|this, targets, _, cx| this.toggle_pinned(targets, cx)),
            );
            menu = menu.submenu("Move to Group", {
                let this = this.clone();
                let targets = targets.clone();
                move |mut menu, _, _| {
                    for (group, name) in &groups {
                        let group = *group;
                        let targets = targets.clone();
                        menu = menu.toggleable_entry(
                            name.clone(),
                            current_group == Some(group),
                            IconPosition::Start,
                            None,
                            handler(&this, move |this, _, cx| {
                                this.move_to_group(targets.clone(), Some(group), cx)
                            }),
                        );
                    }
                    if !groups.is_empty() {
                        menu = menu.separator();
                    }
                    let new_targets = targets.clone();
                    menu = menu.entry(
                        "New Group…",
                        None,
                        handler(&this, move |this, window, cx| {
                            this.new_group(new_targets.clone(), window, cx)
                        }),
                    );
                    if current_group.is_some() {
                        let targets = targets.clone();
                        menu = menu.entry(
                            "Remove from Group",
                            None,
                            handler(&this, move |this, _, cx| {
                                this.move_to_group(targets.clone(), None, cx)
                            }),
                        );
                    }
                    menu
                }
            });
            menu = menu
                .entry(
                    if is_unread {
                        "Mark as Read"
                    } else {
                        "Mark as Unread"
                    },
                    Some(Box::new(ToggleUnread)),
                    on_targets(|this, targets, _, cx| this.toggle_unread(targets, cx)),
                )
                .when(!can_be_kept.is_empty(), |menu| {
                    menu.item(
                        keep_entry(is_kept)
                            .action(Box::new(ToggleKeepRunning))
                            .handler(on_targets(|this, targets, _, cx| {
                                this.toggle_keep_running(targets, cx)
                            })),
                    )
                })
                .separator()
                .entry(
                    if is_archived {
                        "Bring Back from Archive"
                    } else {
                        "Archive"
                    },
                    Some(Box::new(ToggleArchived)),
                    on_targets(|this, targets, window, cx| {
                        this.toggle_archived(targets, window, cx)
                    }),
                )
                .entry(
                    "Delete…",
                    Some(Box::new(DeleteSelected)),
                    on_targets(|this, targets, window, cx| this.ask_to_delete(targets, window, cx)),
                );
            if is_single {
                menu = menu
                    .separator()
                    .item(
                        ContextMenuEntry::new("Copy Session ID")
                            .disabled(!has_id)
                            .action(Box::new(CopySessionId))
                            .handler(handler(&this, move |this, _, cx| {
                                this.copy_session_id(clicked, cx)
                            })),
                    )
                    .entry(
                        "Copy Session Info",
                        None,
                        handler(&this, move |this, _, cx| {
                            this.copy_session_info(clicked, cx)
                        }),
                    );
            }
            menu
        }))
    }

    fn project_menu(
        &self,
        key: ProjectKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ContextMenu>> {
        let is_current = self.current_key(cx).as_ref() == Some(&key);
        let list = self.list.read(cx);
        let project = list.projects.iter().find(|project| project.key == key)?;
        let session_project = SessionProject {
            folders: key.folders.clone(),
            remote: project.remote.clone(),
        };
        let folder = key.folders.ordered_paths().next()?.clone();
        let is_remote = project.remote.is_some();
        let is_missing = list.facts(&key).is_some_and(|facts| facts.is_missing);
        let mut sessions = list
            .sessions
            .iter()
            .filter(|session| session.project == key);
        let is_busy = sessions.clone().any(Session::is_busy);
        let has_sessions =
            sessions.any(|session| !session.archived && !session.elsewhere.is_unopened);
        let this = cx.weak_entity();
        let focus_handle = self.focus_handle.clone();

        Some(ContextMenu::build(window, cx, move |menu, _, _| {
            let with_project =
                |run: fn(&mut Self, SessionProject, &mut Window, &mut Context<Self>)| {
                    let project = session_project.clone();
                    handler(&this, move |this, window, cx| {
                        run(this, project.clone(), window, cx)
                    })
                };
            let entry = |label: &'static str, is_disabled: bool| {
                ContextMenuEntry::new(label).disabled(is_disabled)
            };
            menu.context(focus_handle)
                .item(entry("New Session", is_missing).handler(with_project(
                    |this, project, window, cx| this.new_session(project, window, cx),
                )))
                .item(
                    entry("New Session in a New Worktree…", is_missing).handler(with_project(
                        |this, project, window, cx| {
                            this.ask_about_project(
                                project,
                                None,
                                feather_sessions::open_worktree_dialog,
                                window,
                                cx,
                            )
                        },
                    )),
                )
                .separator()
                .item(
                    entry("Open Project", is_current || is_missing).handler(with_project(
                        |this, project, window, cx| this.open_project(project, window, cx),
                    )),
                )
                .item(
                    // A view cannot change windows while its agent works.
                    entry("Open Project in New Window", is_busy || is_missing).handler(
                        with_project(|this, project, window, cx| {
                            this.open_in_new_window(project, window, cx)
                        }),
                    ),
                )
                .separator()
                .item(entry("Terminal", is_remote || is_missing).handler({
                    let folder = folder.clone();
                    handler(&this, move |_, window, cx| {
                        window.dispatch_action(
                            Box::new(OpenTerminal {
                                working_directory: folder.clone(),
                                local: true,
                            }),
                            cx,
                        );
                    })
                }))
                .item(entry("Show in Explorer", is_remote || is_missing).handler({
                    let folder = folder.clone();
                    handler(&this, move |_, _, cx| cx.reveal_path(&folder))
                }))
                .entry("Copy Path", None, {
                    let folder = folder.clone();
                    handler(&this, move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            folder.display().to_string(),
                        ));
                    })
                })
                .separator()
                .item(
                    entry("Remove from List", is_current || has_sessions).handler({
                        let key = key.clone();
                        handler(&this, move |this, _, cx| {
                            this.list
                                .update(cx, |list, cx| list.remove_project(&key, cx));
                        })
                    }),
                )
        }))
    }

    fn group_menu(
        &self,
        group: SessionGroupId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ContextMenu> {
        let this = cx.weak_entity();
        let focus_handle = self.focus_handle.clone();
        ContextMenu::build(window, cx, move |menu, _, _| {
            menu.context(focus_handle)
                .entry(
                    "Rename…",
                    Some(Box::new(RenameSelected)),
                    handler(&this, move |this, window, cx| {
                        this.start_rename(RenameTarget::Group(group), window, cx)
                    }),
                )
                .entry(
                    "Delete Group",
                    None,
                    handler(&this, move |this, _, cx| {
                        if let Some(store) = SessionStore::try_global(cx) {
                            store.update(cx, |store, cx| store.remove_group(group, cx));
                        }
                        this.list.update(cx, |list, cx| list.rebuild(cx));
                    }),
                )
        })
    }

    pub(crate) fn render_header_menu(&self, cx: &mut Context<Self>) -> PopoverMenu<ContextMenu> {
        let this = cx.weak_entity();
        let panel_id = cx.entity_id();
        PopoverMenu::new("agent-sessions-menu")
            .trigger_with_tooltip(
                ToolWindowHeader::button("agent-sessions-menu-button", IconName::Ellipsis)
                    .tab_index(0_isize)
                    .aria_label("Options"),
                Tooltip::text("Options"),
            )
            .anchor(gpui::Anchor::TopRight)
            .menu(move |window, cx| {
                let this = this.clone();
                Some(ContextMenu::build(window, cx, move |menu, window, cx| {
                    let menu = menu
                        .entry(
                            "Expand All",
                            None,
                            handler(&this, |this, _, cx| this.expand_all(cx)),
                        )
                        .entry(
                            "Collapse All",
                            None,
                            handler(&this, |this, _, cx| this.collapse_all(cx)),
                        )
                        .entry(
                            "Mark All as Read",
                            None,
                            handler(&this, |this, _, cx| this.mark_all_read(cx)),
                        )
                        .separator()
                        .entry(
                            "Add Folder…",
                            None,
                            handler(&this, |this, window, cx| this.add_folder(window, cx)),
                        );
                    workspace::add_tool_window_entries(menu.separator(), panel_id, window, cx)
                }))
            })
    }

    pub(crate) fn render_view_options(&self, cx: &mut Context<Self>) -> PopoverMenu<ContextMenu> {
        let this = cx.weak_entity();
        PopoverMenu::new("agent-sessions-view")
            .trigger_with_tooltip(
                IconButton::new("agent-sessions-view-button", IconName::Settings)
                    .icon_size(IconSize::Medium)
                    .tab_index(0_isize)
                    .aria_label("View Options"),
                Tooltip::text("View Options"),
            )
            .anchor(gpui::Anchor::TopLeft)
            .menu(move |window, cx| {
                let options = this
                    .read_with(cx, |this, cx| this.list.read(cx).options())
                    .log_err()?;
                let outside = *OutsideSessionsSettings::get_global(cx);
                Some(view_menu(this.clone(), options, outside, window, cx))
            })
    }
}

fn view_menu(
    this: WeakEntity<AgentSessionsPanel>,
    options: ViewOptions,
    outside: OutsideSessionsSettings,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    let shows_outside = outside.is_on;
    let shows_print_runs = outside.shows_print_runs;
    ContextMenu::build(window, cx, move |mut menu, _, _| {
        menu = menu.header("Show");
        for (label, scope) in [
            ("Active", Scope::Active),
            ("Archived", Scope::Archived),
            ("All", Scope::All),
        ] {
            menu = menu.toggleable_entry(
                label,
                options.scope == scope,
                IconPosition::Start,
                None,
                handler(&this, move |this, _, cx| {
                    this.set_view_options(|options| options.scope = scope, cx)
                }),
            );
        }
        menu = menu
            .separator()
            .toggleable_entry(
                "Sessions of Other Programs",
                shows_outside,
                IconPosition::Start,
                None,
                handler(&this, move |this, _, cx| {
                    this.set_shows_outside(!shows_outside, cx)
                }),
            )
            .toggleable_entry_disabled_when(
                "Sessions of claude -p",
                shows_print_runs,
                !shows_outside,
                IconPosition::Start,
                None,
                handler(&this, move |this, _, cx| {
                    this.set_shows_print_runs(!shows_print_runs, cx)
                }),
            )
            .toggleable_entry(
                "Cost",
                options.show_cost,
                IconPosition::Start,
                None,
                handler(&this, |this, _, cx| {
                    this.set_view_options(|options| options.show_cost = !options.show_cost, cx)
                }),
            )
            .toggleable_entry(
                "Changed Lines",
                options.show_changes,
                IconPosition::Start,
                None,
                handler(&this, |this, _, cx| {
                    this.set_view_options(
                        |options| options.show_changes = !options.show_changes,
                        cx,
                    )
                }),
            )
            .separator()
            .header("Group By");
        for (label, grouping) in [("Project", Grouping::Project), ("State", Grouping::State)] {
            menu = menu.toggleable_entry(
                label,
                options.grouping == grouping,
                IconPosition::Start,
                None,
                handler(&this, move |this, _, cx| {
                    this.set_view_options(|options| options.grouping = grouping, cx)
                }),
            );
        }
        let this = this.clone();
        menu.separator()
            .submenu("Rows per Project", move |mut menu, _, _| {
                for count in [5, 10, 20, 50] {
                    menu = menu.toggleable_entry(
                        count.to_string(),
                        options.rows_per_project == count,
                        IconPosition::Start,
                        None,
                        handler(&this, move |this, _, cx| {
                            this.set_view_options(|options| options.rows_per_project = count, cx)
                        }),
                    );
                }
                menu
            })
    })
}

/// For an entry of a menu. It runs when the menu is gone, which would take the focus back.
fn handler<Run>(
    this: &WeakEntity<AgentSessionsPanel>,
    run: Run,
) -> impl Fn(&mut Window, &mut App) + 'static + use<Run>
where
    Run: Fn(&mut AgentSessionsPanel, &mut Window, &mut Context<AgentSessionsPanel>) + 'static,
{
    let this = this.clone();
    let run = Rc::new(run);
    move |window, cx| {
        let this = this.clone();
        let run = run.clone();
        window.defer(cx, move |window, cx| {
            this.update(cx, |this, cx| run(this, window, cx)).log_err();
        });
    }
}

/// Runs in the window of the panel that has a session, when the running updates are over.
fn in_window_of(
    handle: Option<AnyWindowHandle>,
    window: &mut Window,
    cx: &mut App,
    run: impl FnOnce(&mut Window, &mut App) + 'static,
) {
    match handle {
        Some(handle) if handle != window.window_handle() => cx.defer(move |cx| {
            handle.update(cx, |_, window, cx| run(window, cx)).log_err();
        }),
        _ => window.defer(cx, run),
    }
}

/// Closes the tabs of sessions that are gone from the list, in every window.
fn close_tabs(conversations: Vec<SessionConversation>, cx: &mut App) {
    cx.defer(move |cx| {
        let windows = cx
            .windows()
            .into_iter()
            .filter_map(|window| window.downcast::<MultiWorkspace>());
        for window in windows {
            window
                .update(cx, |multi_workspace, window, cx| {
                    let workspaces = multi_workspace.workspaces().cloned().collect::<Vec<_>>();
                    for workspace in workspaces {
                        let workspace = workspace.read(cx);
                        let tabs = workspace
                            .items_of_type::<AgentSessionTab>(cx)
                            .filter(|tab| conversations.contains(&tab.read(cx).session()))
                            .filter_map(|tab| Some((workspace.pane_for(&tab)?, tab.entity_id())))
                            .collect::<Vec<_>>();
                        for (pane, item_id) in tabs {
                            pane.update(cx, |pane, cx| {
                                pane.close_item_by_id(item_id, SaveIntent::Skip, window, cx)
                            })
                            .detach_and_log_err(cx);
                        }
                    }
                })
                .log_err();
        }
    });
}

fn activate(workspace: &Entity<Workspace>, window: &mut Window, cx: &mut App) {
    if let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten() {
        multi_workspace.update(cx, |multi_workspace, cx| {
            multi_workspace.activate(workspace.clone(), None, window, cx);
        });
    }
}

/// Opens a local project as if the user had chosen its folders.
fn open_folders(
    project: SessionProject,
    open_mode: OpenMode,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(app_state) = workspace
        .upgrade()
        .map(|workspace| workspace.read(cx).app_state().clone())
    else {
        return;
    };
    let folders = project.folders.ordered_paths().cloned().collect::<Vec<_>>();
    let opening = workspace::open_paths(
        &folders,
        app_state,
        OpenOptions {
            requesting_window: window.window_handle().downcast::<MultiWorkspace>(),
            open_mode,
            ..Default::default()
        },
        cx,
    );
    let opened = window.spawn(cx, async move |_| {
        opening.await?;
        anyhow::Ok(())
    });
    opened.detach_and_notify_err(workspace, window, cx);
}

/// `None` without jobs.
fn jobs_detail(jobs: &[ScheduledJob]) -> Option<String> {
    let now = feather_schedules::now();
    let names = jobs
        .iter()
        .filter(|job| !job.is_limit_reset())
        .map(|job| format!("{}, {}", job.prompt, job.when(now)))
        .collect::<Vec<_>>();
    let jobs_end =
        (!names.is_empty()).then(|| format!("Scheduled jobs end: {}.", names.join("; ")));
    let pause_ends = jobs.iter().any(ScheduledJob::is_limit_reset).then(|| {
        "An agent that is paused at its usage limit does not go on after the reset.".to_string()
    });
    let details = pause_ends.into_iter().chain(jobs_end).collect::<Vec<_>>();
    (!details.is_empty()).then(|| details.join(" "))
}

/// `None` when nobody keeps one of the sessions running.
fn kept_detail(texts: &[String]) -> Option<String> {
    (!texts.is_empty()).then(|| format!("{}.", texts.join(". ")))
}

pub(crate) fn delete_detail(
    sessions: &[&Session],
    jobs: &[ScheduledJob],
    kept: &[String],
    has_worktree: bool,
) -> String {
    let goes_on = jobs_detail(jobs)
        .into_iter()
        .chain(kept_detail(kept))
        .map(|text| format!(" {text}"));
    const HIDDEN: &str = "Feather only takes it off the list, because it was not started in \
                          Feather. Its agent keeps it, and no file is deleted.";
    if sessions.iter().all(|session| began_elsewhere(session)) {
        let mut detail = HIDDEN.to_string();
        if sessions.iter().any(|session| session.is_busy()) {
            detail.push_str(" An agent is still working and is stopped.");
        }
        detail.extend(goes_on);
        return detail;
    }
    let is_mixed = sessions.iter().any(|session| began_elsewhere(session));
    let has_thread = sessions.iter().any(|session| {
        matches!(session.conversation, SessionConversation::Thread(_)) && !began_elsewhere(session)
    });
    let has_terminal = sessions
        .iter()
        .any(|session| matches!(session.conversation, SessionConversation::Terminal(_)));
    let mut detail = "This cannot be undone.".to_string();
    if is_mixed {
        detail.push_str(
            " Those that were not started in Feather are only taken off the list. Their agent \
             keeps them.",
        );
    }
    if has_thread {
        detail.push_str(" The conversation is removed from Feather, and from the agent if it can.");
    }
    if has_terminal {
        detail.push_str(
            " The terminal of the session closes and Feather forgets the session. What the agent \
             program saved itself stays on this computer.",
        );
    }
    if sessions.iter().any(|session| session.is_busy()) {
        detail.push_str(" An agent is still working and is stopped.");
    }
    detail.extend(goes_on);
    detail.push_str(" Files that an agent changed stay as they are.");
    if has_worktree {
        detail.push_str(" A worktree of a session stays on the disk.");
    }
    detail
}
