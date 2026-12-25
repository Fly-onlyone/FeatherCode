//! Asks how a result is written into a file, and where.

use feather_database::{CsvOptions, CsvQuoting, ExportFormat};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Render, WeakEntity,
    Window,
};
use menu::{Cancel, Confirm};
use std::path::PathBuf;
use ui::{ContextMenu, DropdownMenu, DropdownStyle, Metrics, SwitchField, ToggleState, prelude::*};
use ui_input::InputField;
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

type OnExport = Box<dyn FnOnce(ExportFormat, PathBuf, &mut Window, &mut App)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatKind {
    Csv,
    Tsv,
    Json,
    Inserts,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Separator {
    Comma,
    Semicolon,
    Tab,
    Pipe,
}

pub struct ExportDialog {
    label: SharedString,
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    kind: FormatKind,
    separator: Separator,
    has_header: bool,
    quotes_all: bool,
    null_text: Entity<InputField>,
    /// With the table that the statements name.
    inserts: ExportFormat,
    on_export: Option<OnExport>,
    error: Option<SharedString>,
}

impl FormatKind {
    const ALL: [Self; 4] = [Self::Csv, Self::Tsv, Self::Json, Self::Inserts];

    fn name(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::Tsv => "Tab-separated, as mysql and COPY write it",
            Self::Json => "JSON",
            Self::Inserts => "SQL INSERT statements",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Json => "json",
            Self::Inserts => "sql",
        }
    }
}

impl Separator {
    const ALL: [Self; 4] = [Self::Comma, Self::Semicolon, Self::Tab, Self::Pipe];

    fn name(self) -> &'static str {
        match self {
            Self::Comma => "Comma",
            Self::Semicolon => "Semicolon",
            Self::Tab => "Tab",
            Self::Pipe => "Vertical bar",
        }
    }

    fn character(self) -> char {
        match self {
            Self::Comma => ',',
            Self::Semicolon => ';',
            Self::Tab => '\t',
            Self::Pipe => '|',
        }
    }
}

impl ExportDialog {
    pub fn open(
        workspace: &mut Workspace,
        label: SharedString,
        inserts: ExportFormat,
        on_export: impl FnOnce(ExportFormat, PathBuf, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let workspace_handle = workspace.weak_handle();
        workspace.toggle_modal(window, cx, |window, cx| Self {
            label,
            focus_handle: cx.focus_handle(),
            workspace: workspace_handle,
            kind: FormatKind::Csv,
            separator: Separator::Comma,
            has_header: true,
            quotes_all: false,
            null_text: cx.new(|cx| {
                InputField::new(window, cx, "Nothing")
                    .label("Text for NULL")
                    .tab_index(0)
            }),
            inserts,
            on_export: Some(Box::new(on_export)),
            error: None,
        });
    }

    fn format(&self, cx: &App) -> ExportFormat {
        match self.kind {
            FormatKind::Csv => ExportFormat::Csv(CsvOptions {
                separator: self.separator.character(),
                quoting: if self.quotes_all {
                    CsvQuoting::Always
                } else {
                    CsvQuoting::WhenNeeded
                },
                has_header: self.has_header,
                null_text: self.null_text.read(cx).text(cx),
            }),
            FormatKind::Tsv => ExportFormat::Tsv {
                has_header: self.has_header,
            },
            FormatKind::Json => ExportFormat::Json,
            FormatKind::Inserts => self.inserts.clone(),
        }
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let directory = self
            .workspace
            .read_with(cx, |workspace, cx| {
                workspace
                    .project()
                    .read(cx)
                    .visible_worktrees(cx)
                    .next()
                    .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
            })
            .log_err()
            .flatten()
            .unwrap_or_else(|| util::paths::home_dir().clone());
        let name = format!("{}.{}", file_name(&self.label), self.kind.extension());
        let path = cx.prompt_for_new_path(&directory, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            let result = path.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(Ok(Some(path))) => {
                    let format = this.format(cx);
                    if let Some(on_export) = this.on_export.take() {
                        on_export(format, path, window, cx);
                    }
                    cx.emit(DismissEvent);
                }
                Ok(Err(error)) => {
                    this.error = Some(format!("The file dialog did not open: {error:#}").into());
                    cx.notify();
                }
                // Nothing was chosen, so the dialog stays.
                Ok(Ok(None)) | Err(_) => {}
            })
            .log_err();
        })
        .detach();
    }

    fn render_choice(
        &self,
        id: &'static str,
        label: &'static str,
        choices: Vec<(&'static str, bool)>,
        choose: fn(&mut Self, usize),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let current = choices
            .iter()
            .find(|(_, is_chosen)| *is_chosen)
            .map_or("", |(name, _)| *name);
        let dialog = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for (index, (name, is_chosen)) in choices.into_iter().enumerate() {
                let dialog = dialog.clone();
                menu = menu.toggleable_entry(
                    name,
                    is_chosen,
                    IconPosition::Start,
                    None,
                    move |_, cx| {
                        dialog
                            .update(cx, |this, cx| {
                                choose(this, index);
                                cx.notify();
                            })
                            .log_err();
                    },
                );
            }
            menu
        });
        v_flex()
            .gap(Metrics::get(cx).dialog_label_gap.rems())
            .child(Label::new(label).size(LabelSize::Small))
            .child(
                DropdownMenu::new(id, current, menu)
                    .style(DropdownStyle::Outlined)
                    .aria_label(label)
                    .tab_index(0),
            )
    }
}

/// A name that Windows takes for a file.
fn file_name(label: &str) -> String {
    let name: String = label
        .chars()
        .map(|character| {
            if character.is_control() || r#"<>:"/\|?*"#.contains(character) {
                '_'
            } else {
                character
            }
        })
        .collect();
    let name = name.trim_matches([' ', '.']);
    if name.is_empty() {
        "result".to_string()
    } else {
        name.to_string()
    }
}

impl EventEmitter<DismissEvent> for ExportDialog {}
impl ModalView for ExportDialog {}

impl Focusable for ExportDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ExportDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let formats = FormatKind::ALL
            .iter()
            .map(|kind| (kind.name(), *kind == self.kind))
            .collect();
        let format = self.render_choice(
            "export-format",
            "Format",
            formats,
            |this, index| {
                if let Some(kind) = FormatKind::ALL.get(index) {
                    this.kind = *kind;
                }
            },
            window,
            cx,
        );
        let separators = Separator::ALL
            .iter()
            .map(|separator| (separator.name(), *separator == self.separator))
            .collect();
        let separator = self.render_choice(
            "export-separator",
            "Separator",
            separators,
            |this, index| {
                if let Some(separator) = Separator::ALL.get(index) {
                    this.separator = *separator;
                }
            },
            window,
            cx,
        );
        let is_csv = self.kind == FormatKind::Csv;
        let metrics = Metrics::get(cx);
        v_flex()
            .key_context("DatabaseExportDialog")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(|_: &menu::SelectNext, window, cx| window.focus_next(cx))
            .on_action(|_: &menu::SelectPrevious, window, cx| window.focus_prev(cx))
            .elevation_3(cx)
            .w(rems(30.))
            .max_w(modal_max_width(window))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap_3()
            .child(Headline::new(format!("Export {}", self.label)).size(HeadlineSize::XSmall))
            .child(
                Label::new("All rows are read again and written, also those behind the limit.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(format)
            .when(is_csv, |this| this.child(separator))
            .when(
                matches!(self.kind, FormatKind::Csv | FormatKind::Tsv),
                |this| {
                    this.child(
                        SwitchField::new(
                            "export-header",
                            Some("Column names in the first line"),
                            None,
                            self.has_header,
                            cx.listener(|this, state: &ToggleState, _, cx| {
                                this.has_header = *state == ToggleState::Selected;
                                cx.notify();
                            }),
                        )
                        .tab_index(0),
                    )
                },
            )
            .when(is_csv, |this| {
                this.child(
                    SwitchField::new(
                        "export-quotes",
                        Some("Quotes around every value"),
                        None,
                        self.quotes_all,
                        cx.listener(|this, state: &ToggleState, _, cx| {
                            this.quotes_all = *state == ToggleState::Selected;
                            cx.notify();
                        }),
                    )
                    .tab_index(0),
                )
                .child(self.null_text.clone())
            })
            .children(
                self.error
                    .clone()
                    .map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap(metrics.dialog_button_gap.rems())
                    .child(
                        Button::new("cancel-export-dialog", "Cancel")
                            .for_dialog()
                            .tab_index(0isize)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("choose-export-file", "Choose File…")
                            .for_dialog()
                            .style(ButtonStyle::Filled)
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm(&Confirm, window, cx)
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_name_has_only_characters_that_windows_takes() {
        assert_eq!(file_name("console.sql: 1"), "console.sql_ 1");
        assert_eq!(file_name("a/b\\c"), "a_b_c");
        assert_eq!(file_name(" . "), "result");
    }
}
