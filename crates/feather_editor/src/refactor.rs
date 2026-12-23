//! Refactor This, the extractions, Inline and Generate, all from the actions that the language
//! server offers for the selection. Feather has no refactorings of its own.

use std::{cell::RefCell, rc::Rc};

use anyhow::Result;
use editor::{Editor, actions::Rename};
use gpui::{
    Action as _, App, AppContext as _, Context, Entity, Focusable as _, Task, TaskExt as _, Window,
};
use language::{Buffer, Point};
use project::CodeAction;
use ui::{ContextMenu, prelude::*};

use crate::{
    notice,
    popup::{Choice, ChoicePopup},
};

/// How many refactorings the submenu of the right-click menu lists.
const MENU_ENTRIES: usize = 20;

const NO_SERVER: &str = "No language server offers refactorings for this file";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refactoring {
    Variable,
    Method,
    Constant,
    Parameter,
    Inline,
    Generate,
}

/// The groups of Refactor This, in their order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Extract,
    Inline,
    Move,
    Rewrite,
    Other,
}

impl Group {
    fn name(self) -> &'static str {
        match self {
            Self::Extract => "Extract",
            Self::Inline => "Inline",
            Self::Move => "Move",
            Self::Rewrite => "Rewrite",
            Self::Other => "Refactor",
        }
    }
}

fn kind_of(action: &CodeAction) -> String {
    action
        .lsp_action
        .action_kind()
        .map(|kind| kind.as_str().to_string())
        .unwrap_or_default()
}

fn group_of(kind: &str, title: &str) -> Option<Group> {
    if !kind.starts_with("refactor") {
        return None;
    }
    let title = title.to_lowercase();
    Some(
        if kind.starts_with("refactor.extract")
            || title.starts_with("extract")
            || title.starts_with("introduce")
        {
            Group::Extract
        } else if kind.starts_with("refactor.inline") || title.starts_with("inline") {
            Group::Inline
        } else if kind.starts_with("refactor.move") || title.starts_with("move") {
            Group::Move
        } else if kind.starts_with("refactor.rewrite") {
            Group::Rewrite
        } else {
            Group::Other
        },
    )
}

impl Refactoring {
    /// What an action of this kind and title is, going by what servers call their refactorings.
    pub(crate) fn matches(self, kind: &str, title: &str) -> bool {
        let lower = title.to_lowercase();
        if self == Self::Generate {
            return kind.starts_with("source.generate")
                || kind.starts_with("source.overrideMethods")
                || lower.starts_with("generate")
                || lower.starts_with("implement")
                || lower.starts_with("override");
        }
        match group_of(kind, title) {
            Some(Group::Inline) => self == Self::Inline,
            Some(Group::Extract) => {
                let method = kind.ends_with(".function")
                    || kind.ends_with(".method")
                    || lower.contains("function")
                    || lower.contains("method");
                // TypeScript calls a local variable "constant in enclosing scope".
                let variable = !method
                    && (kind.ends_with(".variable")
                        || lower.contains("variable")
                        || lower.contains("enclosing scope"));
                let parameter = !method && !variable && lower.contains("parameter");
                let constant = !method
                    && !variable
                    && !parameter
                    && (kind.ends_with(".constant")
                        || lower.contains("constant")
                        || lower.contains("into static"));
                match self {
                    Self::Method => method,
                    Self::Variable => variable,
                    Self::Parameter => parameter,
                    Self::Constant => constant,
                    Self::Inline | Self::Generate => false,
                }
            }
            _ => false,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Variable => "Extract Variable",
            Self::Method => "Extract Method",
            Self::Constant => "Extract Constant",
            Self::Parameter => "Extract Parameter",
            Self::Inline => "Inline",
            Self::Generate => "Generate",
        }
    }

    fn nothing_offered(self) -> String {
        match self {
            Self::Generate => "The language server offers nothing to generate here".to_string(),
            Self::Inline => "The language server offers nothing to inline here".to_string(),
            _ => format!(
                "The language server offers no {} here. Select the code first.",
                self.name()
            ),
        }
    }
}

type Offered = Task<Result<Vec<CodeAction>>>;

/// The actions for the newest selection, when it is within one file.
fn offered_at_selection(
    editor: &mut Editor,
    cx: &mut Context<Editor>,
) -> Option<(Entity<Buffer>, Offered)> {
    let project = editor.project()?.clone();
    let display_snapshot = editor.display_snapshot(cx);
    let selection = editor.selections.newest::<Point>(&display_snapshot);
    let multi_buffer = editor.buffer().read(cx);
    let (buffer, start) = multi_buffer.text_anchor_for_position(selection.start, cx)?;
    let (end_buffer, end) = multi_buffer.text_anchor_for_position(selection.end, cx)?;
    if buffer != end_buffer || !has_language_server(&project, &buffer, cx) {
        return None;
    }
    let actions = project.update(cx, |project, cx| {
        project.code_actions(&buffer, start..end, None, cx)
    });
    let offered = cx.background_spawn(async move { Ok(actions.await?.unwrap_or_default()) });
    Some((buffer, offered))
}

fn has_language_server(
    project: &Entity<project::Project>,
    buffer: &Entity<Buffer>,
    cx: &App,
) -> bool {
    let buffer_id = buffer.read(cx).remote_id();
    let project = project.read(cx);
    !project.is_local()
        || project
            .lsp_store()
            .read(cx)
            .language_server_ids_for_opened_buffer(buffer_id)
            .is_some_and(|servers| !servers.is_empty())
}

fn apply(
    editor: &mut Editor,
    buffer: Entity<Buffer>,
    action: CodeAction,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    if editor.read_only(cx) {
        return;
    }
    let applied = editor.feather_apply_code_action(buffer, action, window, cx);
    cx.spawn_in(window, async move |editor, cx| {
        if let Err(error) = applied.await {
            editor.update_in(cx, |editor, window, cx| {
                notice(editor, format!("The change failed: {error:#}"), window, cx)
            })?;
        }
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
}

/// Opens a list of choices over the window of the editor.
fn choose(
    editor: &Editor,
    placeholder: &'static str,
    choices: Vec<Choice>,
    on_confirm: impl Fn(usize, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let Some(workspace) = editor.workspace().map(|workspace| workspace.downgrade()) else {
        return;
    };
    // Deferred because the workspace may not be updated while one of its items is.
    window.defer(cx, move |window, cx| {
        if let Err(error) = workspace.update(cx, |workspace, cx| {
            ChoicePopup::toggle(workspace, placeholder, choices, on_confirm, window, cx)
        }) {
            log::debug!("the window closed before its list opened: {error:#}");
        }
    });
}

/// Runs the one refactoring of this kind, or asks which one when the server offers several.
pub(crate) fn refactor(
    editor: &mut Editor,
    refactoring: Refactoring,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    if editor.read_only(cx) {
        return;
    }
    let Some((buffer, offered)) = offered_at_selection(editor, cx) else {
        notice(editor, NO_SERVER, window, cx);
        return;
    };
    cx.spawn_in(window, async move |editor, cx| {
        let offered = offered.await;
        editor.update_in(cx, |editor, window, cx| {
            let mut actions = match offered {
                Ok(actions) => actions,
                Err(error) => {
                    let message = format!("The language server did not answer: {error:#}");
                    notice(editor, message, window, cx);
                    return;
                }
            };
            actions
                .retain(|action| refactoring.matches(&kind_of(action), action.lsp_action.title()));
            match actions.len() {
                0 => notice(editor, refactoring.nothing_offered(), window, cx),
                1 => {
                    if let Some(action) = actions.pop() {
                        apply(editor, buffer, action, window, cx);
                    }
                }
                _ => {
                    let choices = actions
                        .iter()
                        .map(|action| Choice {
                            label: action.lsp_action.title().to_string().into(),
                            detail: "".into(),
                        })
                        .collect();
                    let target = cx.entity().downgrade();
                    let placeholder = refactoring.name();
                    choose(
                        editor,
                        placeholder,
                        choices,
                        move |index, window, cx| {
                            let Some(action) = actions.get(index).cloned() else {
                                return;
                            };
                            let buffer = buffer.clone();
                            if let Err(error) = target
                                .update(cx, |editor, cx| apply(editor, buffer, action, window, cx))
                            {
                                log::debug!("the editor closed: {error:#}");
                            }
                        },
                        window,
                        cx,
                    );
                }
            }
        })
    })
    .detach_and_log_err(cx);
}

#[derive(Clone)]
enum ThisEntry {
    Rename,
    Apply(CodeAction),
}

/// Rename, then what the server offers by kind.
pub(crate) fn refactor_this(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    if editor.read_only(cx) {
        return;
    }
    let Some((buffer, offered)) = offered_at_selection(editor, cx) else {
        notice(editor, NO_SERVER, window, cx);
        return;
    };
    cx.spawn_in(window, async move |editor, cx| {
        let offered = offered.await;
        editor.update_in(cx, |editor, window, cx| {
            let actions = match offered {
                Ok(actions) => actions,
                Err(error) => {
                    let message = format!("The language server did not answer: {error:#}");
                    notice(editor, message, window, cx);
                    return;
                }
            };
            let mut grouped = actions
                .into_iter()
                .filter_map(|action| {
                    let group = group_of(&kind_of(&action), action.lsp_action.title())?;
                    Some((group, action))
                })
                .collect::<Vec<_>>();
            grouped.sort_by_key(|(group, _)| *group);

            let mut entries = vec![ThisEntry::Rename];
            let mut choices = vec![Choice {
                label: "Rename\u{2026}".into(),
                detail: "".into(),
            }];
            for (group, action) in grouped {
                choices.push(Choice {
                    label: action.lsp_action.title().to_string().into(),
                    detail: group.name().into(),
                });
                entries.push(ThisEntry::Apply(action));
            }
            let target = cx.entity().downgrade();
            choose(
                editor,
                "Refactor This",
                choices,
                move |index, window, cx| {
                    let Some(entry) = entries.get(index).cloned() else {
                        return;
                    };
                    let buffer = buffer.clone();
                    if let Err(error) = target.update(cx, |editor, cx| match entry {
                        ThisEntry::Rename => {
                            window.focus(&editor.focus_handle(cx), cx);
                            window.dispatch_action(Rename.boxed_clone(), cx);
                        }
                        ThisEntry::Apply(action) => apply(editor, buffer, action, window, cx),
                    }) {
                        log::debug!("the editor closed: {error:#}");
                    }
                },
                window,
                cx,
            );
        })
    })
    .detach_and_log_err(cx);
}

/// The refactorings for the right-click menu. The server is asked when the menu opens, and its
/// answer is usually there when the pointer reaches the submenu.
#[derive(Clone)]
pub(crate) struct Refactorings {
    buffer: Option<Entity<Buffer>>,
    offered: Rc<RefCell<Option<Vec<CodeAction>>>>,
    editor: gpui::WeakEntity<Editor>,
}

impl Refactorings {
    pub(crate) fn at_caret(editor: &mut Editor, cx: &mut Context<Editor>) -> Self {
        let offered = Rc::new(RefCell::new(None));
        let request = (!editor.read_only(cx))
            .then(|| offered_at_selection(editor, cx))
            .flatten();
        let buffer = request.map(|(buffer, request)| {
            let offered = offered.clone();
            cx.spawn(async move |_, _| {
                let actions = request.await?;
                offered.replace(Some(
                    actions
                        .into_iter()
                        .filter(|action| {
                            group_of(&kind_of(action), action.lsp_action.title()).is_some()
                        })
                        .take(MENU_ENTRIES)
                        .collect(),
                ));
                anyhow::Ok(())
            })
            .detach_and_log_err(cx);
            buffer
        });
        Self {
            buffer,
            offered,
            editor: cx.entity().downgrade(),
        }
    }

    pub(crate) fn fill(&self, menu: ContextMenu) -> ContextMenu {
        let mut menu = menu.action("Refactor This\u{2026}", Box::new(crate::RefactorThis));
        let Some(buffer) = self.buffer.clone() else {
            return menu;
        };
        let offered = self.offered.borrow();
        let Some(offered) = offered.as_ref() else {
            return menu.label("Looking for refactorings\u{2026}");
        };
        if !offered.is_empty() {
            menu = menu.separator();
        }
        for action in offered {
            let title = action.lsp_action.title().to_string();
            let action = action.clone();
            let buffer = buffer.clone();
            let editor = self.editor.clone();
            menu = menu.entry(title, None, move |window, cx| {
                let action = action.clone();
                let buffer = buffer.clone();
                if let Err(error) =
                    editor.update(cx, |editor, cx| apply(editor, buffer, action, window, cx))
                {
                    log::debug!("the editor closed: {error:#}");
                }
            });
        }
        menu
    }
}

#[cfg(test)]
mod tests {
    use super::Refactoring;

    #[test]
    fn test_actions_are_told_apart_by_kind_and_title() {
        let kinds = |kind: &str, title: &str| {
            [
                Refactoring::Variable,
                Refactoring::Method,
                Refactoring::Constant,
                Refactoring::Parameter,
                Refactoring::Inline,
                Refactoring::Generate,
            ]
            .into_iter()
            .filter(|refactoring| refactoring.matches(kind, title))
            .collect::<Vec<_>>()
        };
        for (kind, title, expected) in [
            (
                "refactor.extract",
                "Extract into variable",
                vec![Refactoring::Variable],
            ),
            (
                "refactor.extract",
                "Extract into function",
                vec![Refactoring::Method],
            ),
            (
                "refactor.extract",
                "Extract into constant",
                vec![Refactoring::Constant],
            ),
            (
                "refactor.extract.constant",
                "Extract to constant in enclosing scope",
                vec![Refactoring::Variable],
            ),
            (
                "refactor.extract.constant",
                "Extract to constant in module scope",
                vec![Refactoring::Constant],
            ),
            (
                "refactor.extract.function",
                "Extract to method in class",
                vec![Refactoring::Method],
            ),
            (
                "refactor.inline",
                "Inline variable",
                vec![Refactoring::Inline],
            ),
            ("", "Generate `new`", vec![Refactoring::Generate]),
            (
                "source.generate.accessors",
                "Getters and Setters",
                vec![Refactoring::Generate],
            ),
            ("quickfix", "Extract into variable", Vec::new()),
            ("source.organizeImports", "Organize Imports", Vec::new()),
        ] {
            assert_eq!(kinds(kind, title), expected, "{kind} {title}");
        }
    }
}
