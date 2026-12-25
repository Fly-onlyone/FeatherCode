//! The dialog that shows what was found and asks what to take over.

use std::sync::Arc;

use fs::Fs;
use gpui::{
    ClickEvent, DismissEvent, EventEmitter, FocusHandle, Focusable, MouseDownEvent, ScrollHandle,
    Task, WeakEntity, point,
};
use notifications::status_toast::StatusToast;
use settings::{BaseKeymap, Settings as _, UiDensity};
use ui::{
    Checkbox, KeyBinding, ListItem, ListItemSpacing, Metrics, Modal, ModalFooter, ModalHeader,
    ToggleState, prelude::*,
};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

use crate::{
    Choices, JetbrainsImportState, Places, Preview, discovery, discovery::Ide, import, load_preview,
};

const WIDTH_REMS: f32 = 40.;
const SCROLL_STEP: Pixels = px(160.);

#[derive(Clone, Copy, PartialEq)]
enum Row {
    Ide(usize),
    Keymap,
    Look,
}

pub(crate) struct ImportModal {
    focus_handle: FocusHandle,
    pub(crate) cancel_focus_handle: FocusHandle,
    pub(crate) import_focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    fs: Arc<dyn Fs>,
    places: Places,
    /// `None` while the folder is read.
    ides: Option<Vec<Ide>>,
    selected_ide: usize,
    focused_row: usize,
    import_keymap: bool,
    import_look: bool,
    preview: Option<Arc<Preview>>,
    /// Why the folder could not be read.
    error: Option<SharedString>,
    importing: bool,
    ide_scroll_handle: ScrollHandle,
    details_scroll_handle: ScrollHandle,
    body_scroll_handle: ScrollHandle,
    _loading: Task<()>,
}

impl ImportModal {
    pub fn new(
        fs: Arc<dyn Fs>,
        places: Places,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let loading = cx.spawn({
            let fs = fs.clone();
            let root = places.jetbrains.clone();
            async move |this, cx| {
                let found = match root {
                    Some(root) => discovery::find_ides(fs.as_ref(), &root).await,
                    None => Ok(Vec::new()),
                };
                this.update(cx, |this, cx| {
                    match found {
                        Ok(ides) => {
                            this.ides = Some(ides);
                            this.select_ide(0, cx);
                        }
                        Err(error) => {
                            this.ides = Some(Vec::new());
                            this.error = Some(format!("{error:#}").into());
                        }
                    }
                    cx.notify();
                })
                .log_err();
            }
        });

        Self {
            focus_handle: cx.focus_handle(),
            cancel_focus_handle: cx.focus_handle(),
            import_focus_handle: cx.focus_handle(),
            workspace,
            fs,
            places,
            ides: None,
            selected_ide: 0,
            focused_row: 0,
            import_keymap: true,
            import_look: true,
            preview: None,
            error: None,
            importing: false,
            ide_scroll_handle: ScrollHandle::new(),
            details_scroll_handle: ScrollHandle::new(),
            body_scroll_handle: ScrollHandle::new(),
            _loading: loading,
        }
    }

    fn select_ide(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(ide) = self.ides.as_ref().and_then(|ides| ides.get(index)) else {
            return;
        };
        let ide = ide.clone();
        self.selected_ide = index;
        self.import_keymap = true;
        self.import_look = true;
        self.preview = None;
        self.details_scroll_handle.set_offset(point(px(0.), px(0.)));
        let fs = self.fs.clone();
        let places = self.places.clone();
        // Replacing the task drops a preview of another IDE that is still loading.
        self._loading = cx.spawn(async move |this, cx| {
            let preview = load_preview(fs.as_ref(), &places, &ide).await;
            this.update(cx, |this, cx| {
                this.preview = Some(Arc::new(preview));
                cx.notify();
            })
            .log_err();
        });
        cx.notify();
    }

    fn rows(&self) -> Vec<Row> {
        let count = self.ides.as_ref().map_or(0, Vec::len);
        if count == 0 {
            return Vec::new();
        }
        (0..count)
            .map(Row::Ide)
            .chain([Row::Keymap, Row::Look])
            .collect()
    }

    fn choices(&self) -> Choices {
        let preview = self.preview.as_deref();
        Choices {
            keymap: self.import_keymap && preview.is_some_and(|preview| preview.keymap.is_ok()),
            look: self.import_look && preview.is_some_and(Preview::has_look),
        }
    }

    fn can_import(&self) -> bool {
        let choices = self.choices();
        !self.importing && (choices.keymap || choices.look)
    }

    fn activate(&mut self, row: Row, cx: &mut Context<Self>) {
        if self.importing {
            return;
        }
        match row {
            Row::Ide(index) => {
                if index != self.selected_ide {
                    self.select_ide(index, cx);
                }
            }
            Row::Keymap => self.import_keymap = !self.import_keymap,
            Row::Look => self.import_look = !self.import_look,
        }
        cx.notify();
    }

    /// The button that has the focus, which the rows then do not have.
    fn is_on_button(&self, window: &Window) -> bool {
        self.cancel_focus_handle.is_focused(window) || self.import_focus_handle.is_focused(window)
    }

    /// Goes through the rows, then Cancel, then Import while it can be chosen.
    fn move_focus(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.rows();
        let buttons = std::iter::once(&self.cancel_focus_handle)
            .chain(self.can_import().then_some(&self.import_focus_handle))
            .cloned()
            .collect::<Vec<_>>();
        let count = rows.len() + buttons.len();
        let current = buttons
            .iter()
            .position(|button| button.is_focused(window))
            .map_or(self.focused_row, |index| rows.len() + index);
        let step = if forward { 1 } else { count - 1 };
        let next = (current + step) % count;
        match next
            .checked_sub(rows.len())
            .and_then(|index| buttons.get(index))
        {
            Some(button) => window.focus(button, cx),
            None => {
                window.focus(&self.focus_handle, cx);
                self.focused_row = next;
                if let Some(Row::Ide(index)) = rows.get(next) {
                    self.ide_scroll_handle.scroll_to_item(*index);
                }
            }
        }
        cx.notify();
    }

    fn select_next(&mut self, _: &menu::SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        self.move_focus(true, window, cx);
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_focus(false, window, cx);
    }

    fn scroll_by(&mut self, distance: Pixels, cx: &mut Context<Self>) {
        let offset = self.details_scroll_handle.offset();
        // The offset falls as the content moves up.
        let lowest = px(0.) - self.details_scroll_handle.max_offset().y;
        let y = (offset.y + distance).clamp(lowest.min(px(0.)), px(0.));
        self.details_scroll_handle.set_offset(point(offset.x, y));
        cx.notify();
    }

    fn page_up(&mut self, _: &menu::SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.scroll_by(SCROLL_STEP, cx);
    }

    fn page_down(&mut self, _: &menu::SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        self.scroll_by(px(0.) - SCROLL_STEP, cx);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        // Enter on a button presses that button and nothing else.
        if self.is_on_button(window) {
            cx.propagate();
            return;
        }
        if let Some(row) = self.rows().get(self.focused_row).copied() {
            self.activate(row, cx);
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn start_import(&mut self, _: &menu::SecondaryConfirm, _: &mut Window, cx: &mut Context<Self>) {
        if !self.can_import() {
            return;
        }
        let Some(preview) = self.preview.clone() else {
            return;
        };
        self.importing = true;
        let choices = self.choices();
        let fs = self.fs.clone();
        let places = self.places.clone();
        let workspace = self.workspace.clone();
        // Detached, so that closing the dialog does not stop an import halfway.
        cx.spawn(async move |this, cx| {
            let result = import(fs, &places, &preview, choices, cx).await;
            let succeeded = result.is_ok();
            let message = match result {
                Ok(()) => "The JetBrains settings were imported.".to_string(),
                Err(error) => {
                    log::error!("JetBrains import failed: {error:#}");
                    format!("The import failed: {error:#}")
                }
            };
            workspace
                .update(cx, |workspace, cx| {
                    let toast = StatusToast::new(message, cx, |toast, _| {
                        let (icon, color) = if succeeded {
                            (IconName::Check, Color::Success)
                        } else {
                            (IconName::Close, Color::Error)
                        };
                        toast
                            .icon(Icon::new(icon).size(IconSize::Small).color(color))
                            .dismiss_button(true)
                    });
                    workspace.toggle_status_toast(toast, cx);
                })
                .log_err();
            this.update(cx, |this, cx| {
                this.importing = false;
                if succeeded {
                    cx.set_global(JetbrainsImportState { imported: true });
                    cx.emit(DismissEvent);
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
        cx.notify();
    }

    fn render_ide(
        &self,
        index: usize,
        ide: &Ide,
        focused_row: Option<usize>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let choice = |choice: &Result<Option<String>, String>| match choice {
            Ok(Some(name)) => name.clone(),
            Ok(None) => "default".to_string(),
            Err(_) => "unreadable".to_string(),
        };
        let detail = format!(
            "Keymap: {} · Color scheme: {}",
            choice(&ide.keymap),
            choice(&ide.color_scheme)
        );
        ListItem::new(("jetbrains-ide", index))
            .aria_label(ide.name.clone())
            .rounded()
            .spacing(ListItemSpacing::Sparse)
            .toggle_state(index == self.selected_ide)
            .focused(focused_row == Some(index))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .overflow_hidden()
                    .child(Label::new(ide.name.clone()).single_line())
                    .child(
                        Label::new(detail)
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    ),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.focused_row = index;
                this.activate(Row::Ide(index), cx);
            }))
    }

    fn render_choice(
        &self,
        row: Row,
        position: usize,
        label: &'static str,
        focused_row: Option<usize>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let chosen = match row {
            Row::Look => self.import_look,
            _ => self.import_keymap,
        };
        let available = self.preview_allows(row);
        let state = if available && chosen {
            ToggleState::Selected
        } else {
            ToggleState::Unselected
        };
        ListItem::new(("jetbrains-choice", position))
            .aria_label(label)
            .rounded()
            .spacing(ListItemSpacing::Sparse)
            .focused(focused_row == Some(position))
            .disabled(!available)
            .start_slot(Checkbox::new(("jetbrains-check", position), state).disabled(!available))
            .child(Label::new(label))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.focused_row = position;
                this.activate(row, cx);
            }))
    }

    fn preview_allows(&self, row: Row) -> bool {
        self.preview.as_deref().is_some_and(|preview| match row {
            Row::Look => preview.has_look(),
            _ => preview.keymap.is_ok(),
        })
    }

    /// What will happen, one line each.
    fn details(&self, cx: &App) -> Vec<(SharedString, Color)> {
        let mut lines: Vec<(SharedString, Color)> = Vec::new();
        let mut line = |text: String, color: Color| lines.push((text.into(), color));
        let Some(preview) = self.preview.as_deref() else {
            line("Reading the settings…".to_string(), Color::Muted);
            return lines;
        };

        match &preview.keymap {
            Err(error) => line(format!("Keymap: {error}"), Color::Warning),
            Ok(keymap) => {
                let plan = &keymap.plan;
                line(
                    keymap_summary(
                        &plan.keymap_name,
                        plan.taken_over,
                        plan.removed,
                        plan.without_counterpart.len(),
                    ),
                    Color::Default,
                );
                if *BaseKeymap::get_global(cx) != BaseKeymap::JetBrains {
                    line(
                        "The base keymap is set to JetBrains.".to_string(),
                        Color::Muted,
                    );
                }
                line(
                    "The entries in your keymap.json stay. Where one uses the same keys in the \
                    same context, the imported shortcut wins."
                        .to_string(),
                    Color::Muted,
                );
                if let Some(parent) = &plan.missing_parent {
                    line(
                        format!(
                            "It builds on the keymap “{parent}”, which is built into the IDE: \
                            only your own changes are taken over."
                        ),
                        Color::Warning,
                    );
                }
                for (heading, entries) in [
                    ("Your entries on the same keys", &keymap.same_keys),
                    ("Not taken over", &plan.left_out),
                    ("No counterpart", &plan.without_counterpart),
                ] {
                    if entries.is_empty() {
                        continue;
                    }
                    line(format!("{heading}:"), Color::Default);
                    for entry in entries {
                        line(format!("    {entry}"), Color::Muted);
                    }
                }
            }
        }

        match &preview.colors {
            Err(error) => line(format!("Colors: {error}"), Color::Warning),
            Ok(theme) => {
                let mode = if theme.appearance.is_light() {
                    "light"
                } else {
                    "dark"
                };
                line(
                    format!(
                        "Colors: the theme “{}” is added and selected for {mode} mode.",
                        theme.name
                    ),
                    Color::Default,
                );
                line(
                    format!(
                        "The scheme stores {} of its own. The rest comes from {}.",
                        match theme.own_entries {
                            1 => "1 color or text style".to_string(),
                            count => format!("{count} colors and text styles"),
                        },
                        theme.base_name
                    ),
                    Color::Muted,
                );
            }
        }
        match &preview.density {
            Err(error) => line(format!("UI density: {error}"), Color::Warning),
            Ok(UiDensity::Compact) => line("UI density: Compact.".to_string(), Color::Default),
            Ok(_) => line("UI density: Default.".to_string(), Color::Default),
        }
        lines
    }
}

/// One plain sentence for each number that says something.
fn keymap_summary(
    name: &str,
    taken_over: usize,
    removed: usize,
    without_counterpart: usize,
) -> String {
    let mut summary = match taken_over {
        0 => format!("Keymap “{name}”: no shortcut is taken over."),
        1 => format!("Keymap “{name}”: 1 shortcut is taken over."),
        count => format!("Keymap “{name}”: {count} shortcuts are taken over."),
    };
    match removed {
        0 => {}
        1 => summary.push_str(" 1 shortcut is removed."),
        count => summary.push_str(&format!(" {count} shortcuts are removed.")),
    }
    match without_counterpart {
        0 => {}
        1 => summary.push_str(" 1 action has no counterpart."),
        count => summary.push_str(&format!(" {count} actions have no counterpart.")),
    }
    summary
}

impl EventEmitter<DismissEvent> for ImportModal {}

impl Focusable for ImportModal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for ImportModal {}

impl Render for ImportModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ides = self.ides.clone().unwrap_or_default();
        let status = if let Some(error) = &self.error {
            Some((error.clone(), Color::Error))
        } else if self.ides.is_none() {
            Some(("Looking for JetBrains IDEs…".into(), Color::Muted))
        } else if ides.is_empty() {
            let folder = self
                .places
                .jetbrains
                .as_ref()
                .map_or_else(String::new, |folder| format!(" in {}", folder.display()));
            Some((
                format!("No JetBrains IDE settings were found{folder}.").into(),
                Color::Muted,
            ))
        } else {
            None
        };

        let mut ide_list = v_flex()
            .id("jetbrains-import-ides")
            .w_full()
            .flex_none()
            .gap_0p5()
            .max_h(rems_from_px(160_f32))
            .overflow_y_scroll()
            .track_scroll(&self.ide_scroll_handle);
        let focused_row = (!self.is_on_button(window)).then_some(self.focused_row);
        for (index, ide) in ides.iter().enumerate() {
            ide_list = ide_list.child(self.render_ide(index, ide, focused_row, cx));
        }
        let metrics = Metrics::get(cx);
        // In a small window the details shrink, so that everything else stays visible.
        let mut list = v_flex()
            .w_full()
            .min_h_0()
            .px(metrics.dialog_inset_x.rems())
            .pb(metrics.dialog_inset_y.rems())
            .gap_0p5()
            .child(ide_list);
        if !ides.is_empty() {
            let details = self.details(cx);
            list = list
                .child(self.render_choice(
                    Row::Keymap,
                    ides.len(),
                    "Import the keymap",
                    focused_row,
                    cx,
                ))
                .child(self.render_choice(
                    Row::Look,
                    ides.len() + 1,
                    "Import the editor colors and the UI density",
                    focused_row,
                    cx,
                ))
                .child(
                    v_flex()
                        .id("jetbrains-import-details")
                        .w_full()
                        .pt_2()
                        .max_h(rems_from_px(240_f32))
                        .overflow_y_scroll()
                        .track_scroll(&self.details_scroll_handle)
                        .children(details.into_iter().map(|(text, color)| {
                            Label::new(text).size(LabelSize::Small).color(color)
                        })),
                );
        }
        if let Some((text, color)) = status {
            list = list.child(Label::new(text).color(color));
        }

        let focus_handle = self.focus_handle.clone();
        v_flex()
            .id("jetbrains-import")
            .key_context("JetbrainsImport")
            .w(rems(WIDTH_REMS))
            .max_w(modal_max_width(window))
            .max_h(modal_max_height(window))
            .elevation_3(cx)
            .overflow_hidden()
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::page_up))
            .on_action(cx.listener(Self::page_down))
            .on_action(cx.listener(Self::start_import))
            .on_any_mouse_down(cx.listener(move |_, _: &MouseDownEvent, window, cx| {
                focus_handle.focus(window, cx);
            }))
            .child(
                Modal::new(
                    "jetbrains-import-modal",
                    Some(self.body_scroll_handle.clone()),
                )
                .header(
                    ModalHeader::new()
                        .headline("Import JetBrains Settings")
                        .description(
                            "Takes over the keymap, the editor colors and the UI density of an \
                                IDE on this computer. Nothing changes until you choose Import.",
                        )
                        .show_dismiss_button(true),
                )
                .child(list)
                .footer(
                    ModalFooter::new().end_slot(
                        h_flex()
                            .gap(metrics.dialog_button_gap.rems())
                            .child(
                                Button::new("jetbrains-cancel", "Cancel")
                                    .for_dialog()
                                    .track_focus(&self.cancel_focus_handle)
                                    .tab_index(0isize)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.cancel(&menu::Cancel, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("jetbrains-import-start", "Import")
                                    .for_dialog()
                                    .track_focus(&self.import_focus_handle)
                                    .tab_index(0isize)
                                    .style(ButtonStyle::Filled)
                                    .loading(self.importing)
                                    .disabled(!self.can_import())
                                    .key_binding(KeyBinding::for_action(
                                        &menu::SecondaryConfirm,
                                        cx,
                                    ))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.start_import(&menu::SecondaryConfirm, window, cx);
                                    })),
                            ),
                    ),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_the_summary_of_a_keymap_counts_in_plain_words() {
        assert_eq!(
            keymap_summary("Mine", 2, 0, 0),
            "Keymap “Mine”: 2 shortcuts are taken over."
        );
        assert_eq!(
            keymap_summary("Mine", 1, 1, 1),
            "Keymap “Mine”: 1 shortcut is taken over. 1 shortcut is removed. 1 action has no \
             counterpart."
        );
        assert_eq!(
            keymap_summary("Mine", 0, 2, 3),
            "Keymap “Mine”: no shortcut is taken over. 2 shortcuts are removed. 3 actions have \
             no counterpart."
        );
    }
}
