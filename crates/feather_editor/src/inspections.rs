//! The counts of problems of the file in front, at the right end of its tab bar, and how much of
//! them the file shows. The tab bar is outside the text, moves with its split and takes no line.

use std::{collections::HashMap, time::Duration};

use editor::{Addon, Direction, Editor};
use gpui::{
    Anchor, AnyElement, App, AppContext as _, Context, Entity, Focusable as _, Global,
    Subscription, Task, WeakEntity, Window,
};
use language::{Buffer, BufferEvent, BufferSnapshot, Point};
use markdown_preview::markdown_preview_view::view_mode_buttons;
use project::{
    Project, ProjectPath,
    lsp_store::FEATHER_LARGE_FILE_BYTES,
    project_settings::{DiagnosticSeverity, GoToDiagnosticSeverity, GoToDiagnosticSeverityFilter},
};
use ui::{ButtonLike, ContextMenu, PopoverMenu, PopoverMenuHandle, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::Pane;

/// The diagnostics of a server arrive in bursts.
const COUNT_DELAY: Duration = Duration::from_millis(100);

/// The actions that show the problems of a file, the first that exists. They are built from their
/// names, so that this crate needs neither crate.
const PROBLEMS_ACTIONS: [&str; 2] = [
    "feather_problems::ShowCurrentFile",
    "diagnostics::DeployCurrentFile",
];

/// How much of the problems of a file is shown, in the words of JetBrains. A language server does
/// not tell its syntax errors from the others, so the levels go by severity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum HighlightLevel {
    None,
    Syntax,
    Essential,
    #[default]
    All,
}

impl HighlightLevel {
    const EVERY: [Self; 4] = [Self::None, Self::Syntax, Self::Essential, Self::All];

    fn name(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Syntax => "Syntax",
            Self::Essential => "Essential",
            Self::All => "All Problems",
        }
    }

    /// What the editor is told. `None` follows the setting.
    fn limit(self) -> Option<DiagnosticSeverity> {
        match self {
            Self::None => Some(DiagnosticSeverity::Off),
            Self::Syntax => Some(DiagnosticSeverity::Error),
            Self::Essential => Some(DiagnosticSeverity::Warning),
            Self::All => None,
        }
    }
}

/// The level chosen for each file, until Feather closes.
#[derive(Default)]
struct HighlightLevels(HashMap<ProjectPath, HighlightLevel>);

impl Global for HighlightLevels {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub errors: usize,
    pub warnings: usize,
    pub weak_warnings: usize,
}

impl Counts {
    fn shown_at(self, level: HighlightLevel) -> Self {
        match level {
            HighlightLevel::None => Self::default(),
            HighlightLevel::Syntax => Self {
                errors: self.errors,
                ..Self::default()
            },
            HighlightLevel::Essential => Self {
                weak_warnings: 0,
                ..self
            },
            HighlightLevel::All => self,
        }
    }
}

fn count(snapshot: &BufferSnapshot) -> Counts {
    let mut counts = Counts::default();
    for entry in snapshot.diagnostics_in_range::<usize, Point>(0..snapshot.len(), false) {
        // The other entries of a group are notes about the first one.
        if !entry.diagnostic.is_primary {
            continue;
        }
        match entry.diagnostic.severity {
            lsp::DiagnosticSeverity::ERROR => counts.errors += 1,
            lsp::DiagnosticSeverity::WARNING => counts.warnings += 1,
            _ => counts.weak_warnings += 1,
        }
    }
    counts
}

struct Inspections(Entity<InspectionWidget>);

impl Addon for Inspections {
    fn to_any(&self) -> &dyn std::any::Any {
        self
    }
}

pub(crate) struct InspectionWidget {
    editor: WeakEntity<Editor>,
    buffer: Entity<Buffer>,
    project: Entity<Project>,
    counts: Counts,
    analyzing: bool,
    has_server: bool,
    column_mode: bool,
    menu: PopoverMenuHandle<ContextMenu>,
    count_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// Gives the editor of a file its widget.
pub(crate) fn attach(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    if !editor.mode().is_full() {
        return;
    }
    let Some(project) = editor.project().cloned() else {
        return;
    };
    let Some(buffer) = editor.buffer().read(cx).as_singleton() else {
        return;
    };
    if buffer.read(cx).file().is_none() {
        return;
    }
    let level = project_path(&buffer, cx)
        .and_then(|path| {
            cx.try_global::<HighlightLevels>()
                .and_then(|levels| levels.0.get(&path).copied())
        })
        .unwrap_or_default();
    if level != HighlightLevel::default() {
        editor.set_feather_highlight_limit(level.limit(), window, cx);
    }
    let editor_entity = cx.entity();
    let widget = cx.new(|cx| InspectionWidget::new(editor_entity, buffer, project, window, cx));
    editor.register_addon(Inspections(widget));
}

fn project_path(buffer: &Entity<Buffer>, cx: &App) -> Option<ProjectPath> {
    buffer.read(cx).file().map(|file| ProjectPath {
        worktree_id: file.worktree_id(cx),
        path: file.path().clone(),
    })
}

#[cfg(test)]
pub(crate) fn counts_in(editor: &Editor, cx: &App) -> Option<Counts> {
    editor
        .addon::<Inspections>()
        .map(|inspections| inspections.0.read(cx).counts)
}

#[cfg(test)]
pub(crate) fn choose_level(editor: &Editor, level: HighlightLevel, cx: &mut App) {
    if let Some(widget) = editor
        .addon::<Inspections>()
        .map(|inspections| inspections.0.clone())
    {
        widget.update(cx, |widget, cx| widget.set_level(level, cx));
    }
}

/// What the pane of this editor shows at the right end of its tabs.
pub(crate) fn tab_bar_end(pane: &Pane, _: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let editor = pane.active_item()?.downcast::<Editor>()?;
    let widget = editor
        .read(cx)
        .addon::<Inspections>()
        .map(|inspections| inspections.0.clone());
    let views = view_mode_buttons(&editor, cx);
    if widget.is_none() && views.is_none() {
        return None;
    }
    Some(
        h_flex()
            .gap(DynamicSpacing::Base04.rems(cx))
            .children(widget)
            .children(views)
            .into_any_element(),
    )
}

impl InspectionWidget {
    fn new(
        editor: Entity<Editor>,
        buffer: Entity<Buffer>,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let lsp_store = project.read(cx).lsp_store();
        let subscriptions = vec![
            cx.subscribe(&buffer, |this, _, event, cx| {
                if matches!(event, BufferEvent::DiagnosticsUpdated) {
                    this.recount(cx);
                }
            }),
            cx.subscribe(&project, |this, _, event, cx| {
                if matches!(
                    event,
                    project::Event::DiskBasedDiagnosticsStarted { .. }
                        | project::Event::DiskBasedDiagnosticsFinished { .. }
                        | project::Event::LanguageServerAdded(..)
                        | project::Event::LanguageServerRemoved(_)
                        | project::Event::LanguageServerBufferRegistered { .. }
                ) {
                    this.refresh_status(cx);
                }
            }),
            // Progress of a server only notifies the store.
            cx.observe(&lsp_store, |this, _, cx| this.refresh_status(cx)),
            cx.observe(&editor, |this, editor, cx| {
                let column_mode = editor.read(cx).feather_column_mode();
                if this.column_mode != column_mode {
                    this.column_mode = column_mode;
                    cx.notify();
                }
            }),
            // Another view of the same file may have chosen a level.
            cx.observe_global_in::<HighlightLevels>(window, |this, window, cx| {
                this.apply_level(window, cx)
            }),
        ];
        let mut this = Self {
            editor: editor.downgrade(),
            buffer,
            project,
            counts: Counts::default(),
            analyzing: false,
            has_server: false,
            column_mode: false,
            menu: PopoverMenuHandle::default(),
            count_task: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.recount(cx);
        this.refresh_status(cx);
        this
    }

    fn level(&self, cx: &App) -> HighlightLevel {
        project_path(&self.buffer, cx)
            .and_then(|path| {
                cx.try_global::<HighlightLevels>()
                    .and_then(|levels| levels.0.get(&path).copied())
            })
            .unwrap_or_default()
    }

    fn set_level(&mut self, level: HighlightLevel, cx: &mut Context<Self>) {
        let Some(path) = project_path(&self.buffer, cx) else {
            return;
        };
        cx.default_global::<HighlightLevels>().0.insert(path, level);
    }

    fn apply_level(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let limit = self.level(cx).limit();
        self.editor
            .update(cx, |editor, cx| {
                if editor.feather_highlight_limit() != limit {
                    editor.set_feather_highlight_limit(limit, window, cx);
                }
            })
            .log_err();
        cx.notify();
    }

    /// Counts away from the main thread: a file can have thousands of problems.
    fn recount(&mut self, cx: &mut Context<Self>) {
        self.count_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COUNT_DELAY).await;
            let Ok(snapshot) = this.read_with(cx, |this, cx| this.buffer.read(cx).snapshot())
            else {
                return;
            };
            let counts = cx.background_spawn(async move { count(&snapshot) }).await;
            this.update(cx, |this, cx| {
                if this.counts != counts {
                    this.counts = counts;
                    cx.notify();
                }
            })
            .log_err();
        });
    }

    fn refresh_status(&mut self, cx: &mut Context<Self>) {
        let buffer_id = self.buffer.read(cx).remote_id();
        let lsp_store = self.project.read(cx).lsp_store();
        let lsp_store = lsp_store.read(cx);
        let servers = lsp_store.language_server_ids_for_opened_buffer(buffer_id);
        let has_server = servers.is_some_and(|servers| !servers.is_empty());
        let analyzing = servers.is_some_and(|servers| {
            lsp_store.language_server_statuses().any(|(id, status)| {
                servers.contains(&id)
                    && (status.has_pending_diagnostic_updates || !status.pending_work.is_empty())
            })
        });
        if (self.has_server, self.analyzing) != (has_server, analyzing) {
            self.has_server = has_server;
            self.analyzing = analyzing;
            cx.notify();
        }
    }

    fn open_problems(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.upgrade() else {
            return;
        };
        // Both actions work on the file that has the focus.
        window.focus(&editor.focus_handle(cx), cx);
        let action = PROBLEMS_ACTIONS
            .iter()
            .find_map(|name| cx.build_action(name, None).ok());
        match action {
            Some(action) => window.dispatch_action(action, cx),
            None => log::error!("there is no window of problems to open"),
        }
    }

    fn go_to_problem(&mut self, direction: Direction, window: &mut Window, cx: &mut Context<Self>) {
        let lowest = match self.level(cx) {
            HighlightLevel::None => return,
            HighlightLevel::Syntax => GoToDiagnosticSeverity::Error,
            HighlightLevel::Essential => GoToDiagnosticSeverity::Warning,
            HighlightLevel::All => GoToDiagnosticSeverity::Hint,
        };
        self.editor
            .update(cx, |editor, cx| {
                window.focus(&editor.focus_handle(cx), cx);
                editor.go_to_diagnostic_at_cursor(
                    direction,
                    GoToDiagnosticSeverityFilter::Range {
                        min: lowest,
                        max: GoToDiagnosticSeverity::Error,
                    },
                    window,
                    cx,
                );
            })
            .log_err();
    }

    fn render_state(&self, level: HighlightLevel, cx: &mut Context<Self>) -> (AnyElement, String) {
        let counts = self.counts.shown_at(level);
        let size = ui::Metrics::get(cx).bar_label_size();
        let icon =
            |name: IconName, color: Color| Icon::new(name).size(IconSize::Small).color(color);
        let counted = |name: IconName, color: Color, count: usize| {
            h_flex()
                .gap_0p5()
                .child(icon(name, color))
                .child(Label::new(count.to_string()).size(size))
        };
        if level == HighlightLevel::None {
            return (
                icon(IconName::EyeOff, Color::Muted).into_any_element(),
                "Highlighting is off for this file".to_string(),
            );
        }
        if self.buffer.read(cx).len() > FEATHER_LARGE_FILE_BYTES && !self.has_server {
            return (
                icon(IconName::EyeOff, Color::Muted).into_any_element(),
                "The file is too large to be checked".to_string(),
            );
        }

        let mut parts = Vec::new();
        for (count, one, several) in [
            (counts.errors, "error", "errors"),
            (counts.warnings, "warning", "warnings"),
            (counts.weak_warnings, "weak warning", "weak warnings"),
        ] {
            if count > 0 {
                parts.push(format!(
                    "{count} {}",
                    if count == 1 { one } else { several }
                ));
            }
        }
        let description = match (self.analyzing, parts.is_empty()) {
            (true, true) => "Analyzing".to_string(),
            (true, false) => format!("Analyzing, {} found so far", parts.join(", ")),
            (false, false) => parts.join(", "),
            (false, true) if self.has_server => "No problems found".to_string(),
            (false, true) => "No language server checks this file".to_string(),
        };
        let content = h_flex()
            .gap_1()
            .when(counts.errors > 0, |this| {
                this.child(counted(IconName::XCircle, Color::Error, counts.errors))
            })
            .when(counts.warnings > 0, |this| {
                this.child(counted(IconName::Warning, Color::Warning, counts.warnings))
            })
            .when(counts.weak_warnings > 0, |this| {
                this.child(counted(IconName::Info, Color::Muted, counts.weak_warnings))
            })
            .when(self.analyzing, |this| {
                this.child(icon(IconName::LoadCircle, Color::Muted))
                    .when(counts == Counts::default(), |this| {
                        this.child(Label::new("Analyzing").size(size).color(Color::Muted))
                    })
            })
            .when(!self.analyzing && counts == Counts::default(), |this| {
                this.child(if self.has_server {
                    icon(IconName::Check, Color::Success)
                } else {
                    icon(IconName::Dash, Color::Muted)
                })
            });
        (content.into_any_element(), description)
    }
}

impl Render for InspectionWidget {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let level = self.level(cx);
        let (state, description) = self.render_state(level, cx);
        let has_problems = self.counts.shown_at(level) != Counts::default();
        let this = cx.entity().downgrade();
        h_flex()
            .id("inspections")
            .debug_selector(|| "inspections".into())
            .flex_none()
            .gap_0p5()
            .when(self.column_mode, |element| {
                element.child(
                    Label::new("Column")
                        .size(ui::Metrics::get(cx).bar_label_size())
                        .color(Color::Muted),
                )
            })
            .child(
                ButtonLike::new("inspection_state")
                    .child(state)
                    .aria_label(description.clone())
                    .tooltip(Tooltip::text(description))
                    .on_click(cx.listener(|this, _, window, cx| this.open_problems(window, cx))),
            )
            .when(has_problems, |element| {
                element
                    .child(
                        IconButton::new("previous_problem", IconName::ChevronUp)
                            .icon_size(IconSize::XSmall)
                            .aria_label("Previous Highlighted Error")
                            .tooltip(Tooltip::text("Previous Highlighted Error"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.go_to_problem(Direction::Prev, window, cx)
                            })),
                    )
                    .child(
                        IconButton::new("next_problem", IconName::ChevronDown)
                            .icon_size(IconSize::XSmall)
                            .aria_label("Next Highlighted Error")
                            .tooltip(Tooltip::text("Next Highlighted Error"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.go_to_problem(Direction::Next, window, cx)
                            })),
                    )
            })
            .child(
                PopoverMenu::new("inspection_menu")
                    .trigger_with_tooltip(
                        IconButton::new("inspection_level", IconName::Ellipsis)
                            .icon_size(IconSize::Small)
                            .aria_label("Highlighting Level"),
                        Tooltip::text("Highlighting Level"),
                    )
                    .anchor(Anchor::TopRight)
                    .with_handle(self.menu.clone())
                    .menu(move |window, cx| {
                        let this = this.clone();
                        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                            menu = menu.header("Highlight:");
                            for choice in HighlightLevel::EVERY {
                                let this = this.clone();
                                menu = menu.toggleable_entry(
                                    choice.name(),
                                    choice == level,
                                    IconPosition::Start,
                                    None,
                                    move |_, cx| {
                                        this.update(cx, |this, cx| this.set_level(choice, cx))
                                            .log_err();
                                    },
                                );
                            }
                            menu
                        }))
                    }),
            )
    }
}
