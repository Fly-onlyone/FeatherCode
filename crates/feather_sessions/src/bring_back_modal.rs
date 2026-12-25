//! The dialog that brings the changes of a session into the checkout it came from.

use std::path::{Path, PathBuf};

use anyhow::ensure;
use editor::Editor;
use git_ui_core::feather_session_records::save_session;
use gpui::{
    Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, ScrollHandle, Task,
    TaskExt as _, WeakEntity, Window,
};
use ui::{
    KeyBinding, Metrics, Modal, ModalFooter, ModalHeader, ToggleButtonGroup, ToggleButtonSimple,
    field_shape, prelude::*,
};
use util::ResultExt as _;
use workspace::{ModalView, MultiWorkspace, Workspace};
use zed_actions::feather_sessions::BringSessionBack;

use crate::{
    bring_back::{Check, Method, Obstacle, bring_back, check, commit_session_work},
    remove_modal,
    review::{create_pull_request, in_front, show_not_a_session},
    session::{OpenSession, folder_name, open_session, with_git},
    session_changes::shown_workspace,
};

const WIDTH_REMS: f32 = 40.;

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &BringSessionBack, window, cx| {
        in_front(workspace, window, cx, |target, window, cx| {
            open_dialog(&target.owner, window, cx);
        });
    });
}

/// Asks here, whatever project the session belongs to. No workspace of the window may be updating.
pub fn open_dialog(owner: &Entity<Workspace>, window: &mut Window, cx: &mut App) {
    let Some(shown) = shown_workspace(window, cx) else {
        return;
    };
    let Some(session) = open_session(owner.read(cx), cx) else {
        return show_not_a_session(window, cx);
    };
    let owner = owner.downgrade();
    shown.update(cx, |workspace, cx| {
        workspace.toggle_modal(window, cx, |window, cx| {
            BringBackModal::new(session, owner, window, cx)
        });
    });
}

pub(crate) struct BringBackModal {
    session: OpenSession,
    /// The workspace of the session's project.
    owner: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    method: Method,
    message_editor: Entity<Editor>,
    /// The message for work of the session that is in no commit yet.
    work_message_editor: Entity<Editor>,
    /// `None` while the checkout is looked at.
    check: Option<Result<Check, SharedString>>,
    is_busy: bool,
    error: Option<SharedString>,
    /// The place the changes went to.
    done: Option<SharedString>,
    scroll_handle: ScrollHandle,
    _check: Task<()>,
}

impl BringBackModal {
    fn new(
        session: OpenSession,
        owner: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = session.record.title.clone();
        let message = default_message(&session, Method::Merge);
        let message_editor = cx.new(|cx| {
            let mut editor = Editor::auto_height(1, 6, window, cx);
            editor.set_text(message, window, cx);
            editor
        });
        let work_message_editor = cx.new(|cx| {
            let mut editor = Editor::auto_height(1, 6, window, cx);
            editor.set_text(title, window, cx);
            editor
        });
        // The workspace is still busy with the action that opens the dialog.
        cx.defer_in(window, |this, window, cx| this.look(window, cx));
        Self {
            session,
            owner,
            focus_handle: message_editor.focus_handle(cx),
            method: Method::Merge,
            message_editor,
            work_message_editor,
            check: None,
            is_busy: false,
            error: None,
            done: None,
            scroll_handle: ScrollHandle::new(),
            _check: Task::ready(()),
        }
    }

    fn select_method(&mut self, method: Method, window: &mut Window, cx: &mut Context<Self>) {
        let message = self.message_editor.read(cx).text(cx);
        // A message the user has written goes along to the other method.
        if message.is_empty() || message == default_message(&self.session, self.method) {
            let message = default_message(&self.session, method);
            self.message_editor
                .update(cx, |editor, cx| editor.set_text(message, window, cx));
        }
        self.method = method;
        self.error = None;
        self.look(window, cx);
    }

    /// Looks for obstacles again.
    fn look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.check = None;
        let source_path = self.session.part.source_path.clone();
        let unsaved = unsaved_files(&source_path, window, cx);
        let method = self.method;
        let result = with_git(
            &self.session.repository,
            "check_session",
            move |git| async move {
                ensure_checkout(&source_path)?;
                check(&git.in_folder(&source_path), &git, method, &unsaved).await
            },
            cx,
        );
        self._check = cx.spawn(async move |this, cx| {
            let result = result.await;
            this.update(cx, |this, cx| {
                this.check = Some(result.map_err(|error| format!("{error:#}").into()));
                cx.notify();
            })
            .log_err();
        });
        cx.notify();
    }

    fn obstacles(&self) -> &[Obstacle] {
        match &self.check {
            Some(Ok(check)) => &check.obstacles,
            _ => &[],
        }
    }

    fn has_uncommitted_work(&self) -> bool {
        self.obstacles()
            .iter()
            .any(|obstacle| matches!(obstacle, Obstacle::UncommittedWork(_)))
    }

    fn can_start(&self) -> bool {
        !self.is_busy
            && self.done.is_none()
            && matches!(&self.check, Some(Ok(check)) if check.obstacles.is_empty())
    }

    fn commit_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        self.error = None;
        let message = self.work_message_editor.read(cx).text(cx);
        let result = with_git(
            &self.session.repository,
            "commit_session_work",
            move |git| async move { commit_session_work(&git, &message).await },
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let result = result.await;
            this.update_in(cx, |this, window, cx| {
                this.is_busy = false;
                if let Err(error) = result {
                    this.error = Some(format!("{error:#}").into());
                }
                this.look(window, cx);
            })
        })
        .detach_and_log_err(cx);
        cx.notify();
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.done.is_some() {
            self.offer_removal(window, cx);
            return;
        }
        if !self.can_start() {
            return;
        }
        self.is_busy = true;
        self.error = None;
        let source_path = self.session.part.source_path.clone();
        let unsaved = unsaved_files(&source_path, window, cx);
        let branch = self.session.part.branch.clone();
        let method = self.method;
        let message = self.message_editor.read(cx).text(cx);
        let result = with_git(
            &self.session.repository,
            "bring_session_back",
            move |git| async move {
                ensure_checkout(&source_path)?;
                let checkout = git.in_folder(&source_path);
                bring_back(&checkout, &git, &branch, method, &message, &unsaved).await
            },
            cx,
        );
        // Detached, so that a closed dialog does not stop Git halfway.
        cx.spawn_in(window, async move |this, cx| {
            let result = result.await;
            this.update_in(cx, |this, window, cx| {
                this.is_busy = false;
                match result {
                    Ok(()) => this.finish(cx),
                    Err(error) => {
                        this.error = Some(format!("{error:#}").into());
                        this.look(window, cx);
                    }
                }
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
        cx.notify();
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        let place = match &self.check {
            Some(Ok(Check {
                branch: Some(branch),
                ..
            })) => branch.clone(),
            _ => folder_name(&self.session.part.source_path),
        };
        self.done = Some(match self.method {
            Method::Merge | Method::Squash => format!("The changes are in “{place}”.").into(),
            Method::Apply => {
                format!("The changes are in the files of “{place}” and not committed.").into()
            }
        });
        if self.method != Method::Merge {
            let worktree_path = &self.session.part.worktree_path;
            if let Some(part) = self
                .session
                .record
                .repositories
                .iter_mut()
                .find(|part| part.worktree_path == *worktree_path)
            {
                part.brought_back = true;
            }
            cx.background_spawn(save_session(&self.session.record, cx))
                .detach_and_log_err(cx);
        }
    }

    fn offer_removal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_and(remove_modal::open_dialog, window, cx);
    }

    fn create_pull_request(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_and(create_pull_request, window, cx);
    }

    /// The next step is about the same session, and not about the one of the tab in front.
    fn close_and(
        &mut self,
        next: fn(&Entity<Workspace>, &mut Window, &mut App),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.emit(DismissEvent);
        let owner = self.owner.clone();
        // The dialog closes in the first round, and gives the focus back.
        window.defer(cx, move |window, cx| {
            window.defer(cx, move |window, cx| {
                if let Some(owner) = owner.upgrade() {
                    next(&owner, window, cx);
                }
            });
        });
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn render_message(
        &self,
        label: &'static str,
        editor: &Entity<Editor>,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let metrics = Metrics::get(cx);
        v_flex()
            .w_full()
            .gap(metrics.dialog_label_gap.rems())
            .child(Label::new(label).size(LabelSize::Small))
            .child(
                field_shape(h_flex(), editor.focus_handle(cx).is_focused(window), cx)
                    .w_full()
                    .min_h(metrics.control_height.rems())
                    .px(metrics.control_inset.rems())
                    .child(div().flex_1().min_w_0().child(editor.clone())),
            )
    }

    fn render_methods(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let methods = [
            (Method::Merge, "Merge"),
            (Method::Squash, "Squash"),
            (Method::Apply, "Apply Without Commit"),
        ];
        let selected = methods
            .iter()
            .position(|(method, _)| *method == self.method)
            .unwrap_or_default();
        ToggleButtonGroup::single_row(
            "bring-back-method",
            methods.map(|(method, label)| {
                ToggleButtonSimple::new(
                    label,
                    cx.listener(move |this, _, window, cx| this.select_method(method, window, cx)),
                )
            }),
        )
        .selected_index(selected)
        .tab_index(&mut 0)
    }

    fn sentences(&self) -> Vec<(String, Color)> {
        let part = &self.session.part;
        if let Some(done) = &self.done {
            return vec![(done.to_string(), Color::Default)];
        }
        let mut sentences = Vec::new();
        match &self.check {
            None => sentences.push(("Looking at the checkout…".to_string(), Color::Muted)),
            Some(Err(error)) => sentences.push((error.to_string(), Color::Error)),
            Some(Ok(check)) => {
                let target = match &check.branch {
                    Some(branch) => format!("“{branch}” in {}", part.source_path.display()),
                    None => part.source_path.display().to_string(),
                };
                let files = match check.files.len() {
                    1 => "1 changed file goes".to_string(),
                    count => format!("{count} changed files go"),
                };
                sentences.push((
                    format!("{files} from “{}” into {target}.", part.branch),
                    Color::Muted,
                ));
                for obstacle in &check.obstacles {
                    let color = if matches!(obstacle, Obstacle::NothingToBring) {
                        Color::Muted
                    } else {
                        Color::Warning
                    };
                    sentences.push((obstacle.to_string(), color));
                    sentences.extend(
                        obstacle
                            .files()
                            .iter()
                            .map(|file| (format!("    {file}"), Color::Muted)),
                    );
                    if self.session.record.took_changes
                        && matches!(obstacle, Obstacle::ChangedInBoth(_))
                    {
                        sentences.push((
                            "The session began with a copy of these changes, so they are in both \
                             places."
                                .to_string(),
                            Color::Muted,
                        ));
                    }
                }
            }
        }
        if self.session.record.repositories.len() > 1 {
            sentences.push((
                format!(
                    "This is about {}. The session has {} repositories. Select the next one in \
                     the Git panel and open this dialog again.",
                    folder_name(&part.source_path),
                    self.session.record.repositories.len()
                ),
                Color::Muted,
            ));
        }
        sentences
    }
}

fn default_message(session: &OpenSession, method: Method) -> String {
    match method {
        Method::Merge => format!("Merge branch '{}'", session.part.branch),
        Method::Squash => session.record.title.clone(),
        Method::Apply => String::new(),
    }
}

fn ensure_checkout(source_path: &Path) -> anyhow::Result<()> {
    ensure!(
        source_path.is_dir(),
        "The folder {} that the session came from is gone.",
        source_path.display()
    );
    Ok(())
}

/// The files of a checkout with changes that are only in an editor, relative to the checkout.
fn unsaved_files(checkout: &Path, window: &Window, cx: &App) -> Vec<String> {
    let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten() else {
        return Vec::new();
    };
    let mut files = multi_workspace
        .read(cx)
        .workspaces()
        .flat_map(|workspace| workspace.read(cx).project().read(cx).opened_buffers(cx))
        .filter_map(|buffer| {
            let buffer = buffer.read(cx);
            if !buffer.is_dirty() {
                return None;
            }
            let path: PathBuf = project::File::from_dyn(buffer.file())?
                .worktree
                .read(cx)
                .absolutize(buffer.file()?.path());
            let relative = path.strip_prefix(checkout).ok()?;
            Some(relative.to_string_lossy().replace('\\', "/"))
        })
        .collect::<Vec<_>>();
    files.sort();
    files.dedup();
    files
}

impl EventEmitter<DismissEvent> for BringBackModal {}

impl Focusable for BringBackModal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for BringBackModal {}

impl Render for BringBackModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_done = self.done.is_some();
        let metrics = Metrics::get(cx);
        let mut form = v_flex()
            .w_full()
            .flex_none()
            .px(metrics.dialog_inset_x.rems())
            .pb(metrics.dialog_inset_y.rems())
            .gap_3();
        if !is_done {
            form = form.child(self.render_methods(cx));
            if self.method != Method::Apply {
                form = form.child(self.render_message(
                    "Commit Message",
                    &self.message_editor,
                    window,
                    cx,
                ));
            }
        }
        form = form.child(
            v_flex()
                .w_full()
                .gap(metrics.dialog_row_gap.rems())
                .children(
                    self.sentences()
                        .into_iter()
                        .map(|(text, color)| Label::new(text).size(LabelSize::Small).color(color)),
                )
                .children(
                    self.error
                        .clone()
                        .map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
                ),
        );
        if !is_done && self.has_uncommitted_work() {
            form = form
                .child(self.render_message(
                    "Commit Message for the Session's Work",
                    &self.work_message_editor,
                    window,
                    cx,
                ))
                .child(
                    h_flex().child(
                        Button::new("commit-session-work", "Commit Session Work")
                            .for_dialog()
                            .style(ButtonStyle::Outlined)
                            .tab_index(0_isize)
                            .disabled(self.is_busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.commit_work(window, cx);
                            })),
                    ),
                );
        }

        let primary_label = if is_done {
            "Remove Worktree…"
        } else {
            match self.method {
                Method::Merge => "Merge",
                Method::Squash => "Squash",
                Method::Apply => "Apply",
            }
        };
        v_flex()
            .id("bring-session-back")
            .key_context("FeatherSession")
            .w(rems(WIDTH_REMS))
            .max_w(modal_max_width(window))
            .max_h(modal_max_height(window))
            .elevation_3(cx)
            .overflow_hidden()
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|_, _: &menu::SelectNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &menu::SelectPrevious, window, cx| window.focus_prev(cx)))
            .child(
                Modal::new("bring-session-back-modal", Some(self.scroll_handle.clone()))
                    .header(
                        ModalHeader::new()
                            .headline("Bring Changes Back")
                            .description(self.session.record.title.clone())
                            .show_dismiss_button(true),
                    )
                    .child(form)
                    .footer(
                        ModalFooter::new()
                            .start_slot(
                                Button::new("session-pull-request", "Create Pull Request…")
                                    .for_dialog()
                                    .tab_index(0_isize)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.create_pull_request(window, cx);
                                    })),
                            )
                            .end_slot(
                                h_flex()
                                    .gap(metrics.dialog_button_gap.rems())
                                    .child(
                                        Button::new(
                                            "bring-back-cancel",
                                            if is_done { "Keep Worktree" } else { "Cancel" },
                                        )
                                        .for_dialog()
                                        .tab_index(0_isize)
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.cancel(&menu::Cancel, window, cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        Button::new("bring-back-start", primary_label)
                                            .for_dialog()
                                            .style(ButtonStyle::Filled)
                                            .tab_index(0_isize)
                                            .loading(self.is_busy)
                                            .disabled(!is_done && !self.can_start())
                                            .key_binding(KeyBinding::for_action(&menu::Confirm, cx))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.confirm(&menu::Confirm, window, cx);
                                            })),
                                    ),
                            ),
                    ),
            )
    }
}
