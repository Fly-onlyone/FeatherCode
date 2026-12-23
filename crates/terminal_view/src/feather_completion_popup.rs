//! Feather: the popup with what can follow on the command line of a terminal. It follows what is
//! typed at the prompt of a shell that Feather started with its marks. It types into the shell and
//! never sends Enter.

use crate::{
    SendKeystroke, TerminalView,
    feather_command_line::{difference, written},
    feather_command_suggestions::{
        Branches, Request, SuggestionCache, SuggestionKind, Suggestions, suggestions,
    },
    viewport_line_for_point,
};
use gpui::{
    Anchor, AnyElement, App, Context, Keystroke, ScrollStrategy, Task, UniformListScrollHandle,
    Window, actions, anchored, deferred, point, uniform_list,
};
use settings::{Settings as _, update_settings_file};
use std::{
    ops::Range,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use terminal::{CommandLine, Point, terminal_settings::TerminalSettings};
use ui::{HighlightedLabel, KeyBinding, Tooltip, popup_shape, prelude::*};
use util::ResultExt as _;

actions!(
    terminal,
    [
        /// Shows what can follow on the command line.
        ShowCompletions,
        /// Inserts the chosen suggestion. Without one the shell gets the Enter key.
        ConfirmCompletion,
        /// Inserts the chosen suggestion, or the first one.
        InsertCompletion,
        /// Closes the list of suggestions and keeps what is typed.
        HideCompletions,
        /// Chooses the next suggestion.
        SelectNextCompletion,
        /// Chooses the previous suggestion.
        SelectPreviousCompletion,
        /// Turns the completion of commands in the terminal on or off.
        ToggleCommandCompletion,
    ]
);

const MOST_ROWS: usize = 8;
/// The shell shows a typed letter sooner than this, or shows something else in its place.
const LONGEST_ECHO: Duration = Duration::from_millis(500);

struct Shown {
    line: CommandLine,
    found: Suggestions,
    selected: Option<usize>,
    /// Where the word starts.
    place: Point,
}

#[derive(Default)]
pub(crate) struct CommandCompletion {
    cache: Arc<SuggestionCache>,
    shown: Option<Shown>,
    /// Letters were typed, so the list follows the line.
    follows: bool,
    is_asked_for: bool,
    /// The line for which the list was looked up last.
    looked_at: Option<String>,
    /// What the line will be when the shell has shown the last letters.
    expected: Option<(String, Instant)>,
    /// The start of the word for which the list was closed.
    hidden_word: Option<usize>,
    /// The pastes of the shell when the list started to follow the line.
    pastes: u64,
    search: Option<Task<()>>,
    scroll_handle: UniformListScrollHandle,
}

impl CommandCompletion {
    pub(crate) fn is_shown(&self) -> bool {
        self.shown.is_some()
    }
}

fn is_inside(folder: &Path, parent: &Path) -> bool {
    let mut parts = folder.components();
    parent.components().all(|expected| {
        parts.next().is_some_and(|part| {
            part.as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&expected.as_os_str().to_string_lossy())
        })
    })
}

impl TerminalView {
    fn can_complete(&self, cx: &App) -> bool {
        let terminal = self.terminal.read(cx);
        !self.read_only
            && terminal.shell_session().is_some()
            && !terminal.vi_mode_enabled()
            && TerminalSettings::get_global(cx).completion
    }

    fn pastes(&self, cx: &App) -> u64 {
        self.terminal
            .read(cx)
            .shell_session()
            .map_or(0, |session| session.pastes())
    }

    /// Pasted text reaches the line without passing the popup, so what it expects and what it shows
    /// say nothing about the line anymore.
    fn was_pasted_into(&self, cx: &App) -> bool {
        self.pastes(cx) != self.completion.pastes
    }

    /// Letters go to the shell, which will show them.
    pub(crate) fn note_typed_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if !self.can_complete(cx) {
            return;
        }
        if self.was_pasted_into(cx) {
            self.close_completions(cx);
            self.completion.pastes = self.pastes(cx);
        }
        let now = cx.background_executor().now();
        // Without a letter before this one nobody looked at the line yet.
        let before = match self.completion.expected.take() {
            Some((line, _)) => Some(line),
            None => self.completion.looked_at.clone().or_else(|| {
                let line = self.terminal.read(cx).command_line()?;
                Some(line.text)
            }),
        };
        let completion = &mut self.completion;
        completion.follows = true;
        completion.expected = before.map(|line| (line + text, now));
    }

    /// Another key went to the shell. Only the one that removes a letter keeps the list.
    pub(crate) fn note_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        if !self.completion.follows {
            return;
        }
        if keystroke.key == "backspace" && !keystroke.modifiers.modified() {
            let now = cx.background_executor().now();
            let line = match self.completion.expected.take() {
                Some((line, _)) => Some(line),
                None => self.completion.looked_at.clone(),
            };
            self.completion.expected = line.map(|mut line| {
                line.pop();
                (line, now)
            });
        } else {
            self.close_completions(cx);
        }
    }

    pub(crate) fn close_completions(&mut self, cx: &mut Context<Self>) {
        let CommandCompletion {
            cache,
            shown,
            scroll_handle,
            ..
        } = std::mem::take(&mut self.completion);
        self.completion.cache = cache;
        self.completion.scroll_handle = scroll_handle;
        if shown.is_some() {
            cx.notify();
        }
    }

    /// The shell wrote something, perhaps the last letter.
    pub(crate) fn refresh_completions(&mut self, cx: &mut Context<Self>) {
        if !self.completion.follows && !self.completion.is_asked_for {
            return;
        }
        // Enter is meant for the line after a paste, so no list comes by itself.
        if self.was_pasted_into(cx) {
            self.close_completions(cx);
            return;
        }
        let line = self
            .can_complete(cx)
            .then(|| self.terminal.read(cx).command_line())
            .flatten();
        let Some(line) = line else {
            self.close_completions(cx);
            return;
        };
        let completion = &mut self.completion;
        if completion
            .expected
            .as_ref()
            .is_some_and(|(expected, _)| *expected == line.text)
        {
            completion.expected = None;
        }
        if completion.is_asked_for || completion.looked_at.as_ref() != Some(&line.text) {
            self.look_up(line, cx);
        }
    }

    fn look_up(&mut self, line: CommandLine, cx: &mut Context<Self>) {
        let terminal = self.terminal.read(cx);
        let Some(session) = terminal.shell_session() else {
            return;
        };
        let is_asked_for = self.completion.is_asked_for;
        let request = Request {
            line: line.text.clone(),
            shell: session.shell(),
            root: session.root().map(Path::to_path_buf),
            folder: session.folder().map(Path::to_path_buf),
            home: Some(util::paths::home_dir().clone()),
            search_path: session.search_path(),
            history: session.history(),
            branches: self.branches_in(session.folder(), cx),
            is_asked_for,
        };
        self.completion.is_asked_for = false;
        self.completion.follows = true;
        self.completion.looked_at = Some(line.text.clone());
        let cache = self.completion.cache.clone();
        let found = cx.background_spawn(async move { suggestions(request, &cache) });
        self.completion.search = Some(cx.spawn(async move |this, cx| {
            let found = found.await;
            // The terminal was closed when this fails.
            this.update(cx, |this, cx| this.show(line, found, is_asked_for, cx))
                .ok();
        }));
    }

    /// The branches that Feather holds for the repository of a folder.
    fn branches_in(&self, folder: Option<&Path>, cx: &App) -> Branches {
        let branches = folder
            .zip(self.project.upgrade())
            .and_then(|(folder, project)| {
                project
                    .read(cx)
                    .repositories(cx)
                    .values()
                    .map(|repository| repository.read(cx))
                    .filter(|repository| is_inside(folder, &repository.work_directory_abs_path))
                    .max_by_key(|repository| repository.work_directory_abs_path.as_os_str().len())
                    .map(|repository| repository.branch_list.clone())
            });
        match branches {
            Some(branches) => Box::new(move || {
                let (remote, local): (Vec<_>, Vec<_>) =
                    branches.iter().partition(|branch| branch.is_remote());
                local
                    .into_iter()
                    .chain(remote)
                    .map(|branch| branch.name().to_string())
                    .filter(|name| !name.ends_with("/HEAD"))
                    .collect()
            }),
            None => Box::new(Vec::new),
        }
    }

    fn show(
        &mut self,
        line: CommandLine,
        found: Option<Suggestions>,
        is_asked_for: bool,
        cx: &mut Context<Self>,
    ) {
        let completion = &mut self.completion;
        if is_asked_for {
            completion.hidden_word = None;
        }
        completion.shown = found
            .filter(|found| completion.hidden_word != Some(found.current.start))
            .map(|found| {
                // Enter runs a line that is complete, and one without a new word. A whole line of
                // earlier is only taken when it is chosen.
                let is_offered = is_asked_for
                    || !found.current.text.is_empty()
                        && !found.is_complete
                        && found
                            .list
                            .first()
                            .is_some_and(|first| first.kind != SuggestionKind::History);
                completion
                    .scroll_handle
                    .scroll_to_item(0, ScrollStrategy::Top);
                Shown {
                    selected: is_offered.then_some(0),
                    place: line.place_of(found.current.start),
                    line,
                    found,
                }
            });
        if completion.shown.is_some() {
            completion.hidden_word = None;
        }
        cx.notify();
    }

    /// Whether the list belongs to what stands on the line now. Somebody who types fast presses
    /// Enter for the line and not for a list that is about to change.
    fn completions_are_current(&self, cx: &App) -> bool {
        let now = cx.background_executor().now();
        let is_shown_by_shell = self
            .completion
            .expected
            .as_ref()
            .is_none_or(|(_, typed_at)| now.duration_since(*typed_at) > LONGEST_ECHO);
        is_shown_by_shell
            && !self.was_pasted_into(cx)
            && self.completion.shown.as_ref().is_some_and(|shown| {
                self.terminal
                    .read(cx)
                    .command_line()
                    .is_some_and(|line| line.text == shown.line.text)
            })
    }

    fn insert_suggestion(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(shown) = self.completion.shown.take() else {
            return;
        };
        cx.notify();
        let Some(suggestion) = shown.found.list.get(index) else {
            return;
        };
        let line = shown.line.text.as_str();
        let (removed, text, cells_back) = if suggestion.kind == SuggestionKind::History {
            let (removed, text) = difference(line.trim_start(), &suggestion.value);
            (removed, text, 0)
        } else {
            let Some(shell) = self.terminal.read(cx).shell_session() else {
                return;
            };
            let current = &shown.found.current;
            let word = written(
                &suggestion.value,
                current,
                shown.found.is_command,
                shown.line.next,
                shell.shell(),
            );
            let typed = line.get(current.start..).unwrap_or_default();
            let (removed, text) = difference(typed, &word.text);
            (removed, text, word.cells_back)
        };
        // A line break would run the line.
        if text.contains(char::is_control) {
            return;
        }
        let option_as_meta = TerminalSettings::get_global(cx).option_as_meta;
        self.terminal.update(cx, |terminal, _| {
            let mut input = "\x7f".repeat(removed);
            input.push_str(&text);
            terminal.input(input.into_bytes());
            let left = Keystroke {
                key: "left".to_string(),
                ..Keystroke::default()
            };
            for _ in 0..cells_back {
                terminal.try_keystroke(&left, option_as_meta);
            }
        });
        self.completion.expected = None;
        self.completion.follows = true;
    }

    fn key_for_shell(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.close_completions(cx);
        self.send_keystroke(&SendKeystroke(key.to_string()), window, cx);
    }

    pub(crate) fn show_completions(
        &mut self,
        _: &ShowCompletions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.can_complete(cx) && self.terminal.read(cx).command_line().is_some() {
            self.completion.pastes = self.pastes(cx);
            self.completion.is_asked_for = true;
            self.refresh_completions(cx);
        } else {
            self.key_for_shell("ctrl-space", window, cx);
        }
    }

    pub(crate) fn confirm_completion(
        &mut self,
        _: &ConfirmCompletion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = self
            .completion
            .shown
            .as_ref()
            .and_then(|shown| shown.selected);
        match selected.filter(|_| self.completions_are_current(cx)) {
            Some(index) => self.insert_suggestion(index, cx),
            None => self.key_for_shell("enter", window, cx),
        }
    }

    pub(crate) fn insert_completion(
        &mut self,
        _: &InsertCompletion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.completions_are_current(cx) {
            let selected = self
                .completion
                .shown
                .as_ref()
                .and_then(|shown| shown.selected);
            self.insert_suggestion(selected.unwrap_or(0), cx);
        } else {
            self.key_for_shell("tab", window, cx);
        }
    }

    pub(crate) fn hide_completions(
        &mut self,
        _: &HideCompletions,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(shown) = self.completion.shown.take() {
            self.completion.hidden_word = Some(shown.found.current.start);
            cx.notify();
        }
    }

    pub(crate) fn select_next_completion(
        &mut self,
        _: &SelectNextCompletion,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_completion(|selected, count| match selected {
            Some(index) if index + 1 < count => index + 1,
            _ => 0,
        });
        cx.notify();
    }

    pub(crate) fn select_previous_completion(
        &mut self,
        _: &SelectPreviousCompletion,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_completion(|selected, count| match selected {
            Some(index) if index > 0 => index - 1,
            _ => count.saturating_sub(1),
        });
        cx.notify();
    }

    fn select_completion(&mut self, choose: impl FnOnce(Option<usize>, usize) -> usize) {
        if let Some(shown) = &mut self.completion.shown {
            let index = choose(shown.selected, shown.found.list.len());
            shown.selected = Some(index);
            self.completion
                .scroll_handle
                .scroll_to_item(index, ScrollStrategy::Nearest);
        }
    }

    pub(crate) fn toggle_command_completion(
        &mut self,
        _: &ToggleCommandCompletion,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.project.upgrade() else {
            return;
        };
        let is_on = TerminalSettings::get_global(cx).completion;
        let fs = project.read(cx).fs().clone();
        update_settings_file(fs, cx, move |settings, _| {
            settings.terminal.get_or_insert_default().completion = Some(!is_on);
        });
    }

    pub(crate) fn render_completions(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let shown = self.completion.shown.as_ref()?;
        if !self.focus_handle.is_focused(window) {
            return None;
        }
        let content = self.terminal.read(cx).last_content();
        let bounds = content.terminal_bounds;
        let line = viewport_line_for_point(shown.place, content.display_offset)?;
        let origin = bounds.bounds.origin;
        let top = origin.y + bounds.line_height * line as f32 - self.scroll_top;
        let bottom = top + bounds.line_height;
        let left = origin.x + bounds.cell_width * shown.place.column as f32;

        let row_height = window.rem_size() * 1.5;
        let count = shown.found.list.len();
        let list_height = row_height * count.min(MOST_ROWS) as f32;
        let padding = px(4.);
        let height = list_height + row_height + padding * 3.;
        let fits_below = bottom + height <= window.viewport_size().height;
        let (position, anchor) = if fits_below || top < height {
            (point(left - px(8.), bottom), Anchor::TopLeft)
        } else {
            (point(left - px(8.), top), Anchor::BottomLeft)
        };

        let list = uniform_list(
            "terminal-completions",
            count,
            cx.processor(move |this, range: Range<usize>, _, cx| {
                range
                    .filter_map(|index| this.render_suggestion(index, row_height, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .h(list_height)
        .track_scroll(&self.completion.scroll_handle);
        let insert_key = if shown.selected.is_some() {
            KeyBinding::for_action_in(&ConfirmCompletion, &self.focus_handle, cx)
        } else {
            KeyBinding::for_action_in(&InsertCompletion, &self.focus_handle, cx)
        };
        let colors = cx.theme().colors();
        let popup = popup_shape(v_flex())
            .id("terminal-completion-popup")
            .occlude()
            .w(rems(28.))
            .overflow_hidden()
            .bg(colors.elevated_surface_background)
            .border_1()
            .border_color(colors.border_variant)
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_completions(cx)))
            .child(div().p(padding).child(list))
            .child(
                h_flex()
                    .h(row_height)
                    .px_2()
                    .gap_1()
                    .justify_between()
                    .border_t_1()
                    .border_color(colors.border_variant)
                    .child(
                        h_flex().gap_1().child(insert_key).child(
                            Label::new("Insert")
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                    )
                    .child(
                        IconButton::new("terminal-completion-settings", IconName::Settings)
                            .icon_size(IconSize::Small)
                            .icon_color(Color::Muted)
                            .aria_label("Command Completion Settings")
                            .tooltip(Tooltip::text("Command Completion Settings"))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(
                                    Box::new(zed_actions::OpenSettingsAt {
                                        path: "terminal.completion".to_string(),
                                        target: None,
                                    }),
                                    cx,
                                );
                            }),
                    ),
            );
        Some(
            deferred(
                anchored()
                    .position(position)
                    .anchor(anchor)
                    .snap_to_window_with_margin(px(8.))
                    .child(popup),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn render_suggestion(
        &self,
        index: usize,
        row_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let shown = self.completion.shown.as_ref()?;
        let suggestion = shown.found.list.get(index)?;
        let icon = match suggestion.kind {
            SuggestionKind::Command => IconName::Terminal,
            SuggestionKind::Subcommand => IconName::ChevronRight,
            SuggestionKind::Option => IconName::Dash,
            SuggestionKind::Folder => IconName::Folder,
            SuggestionKind::File => IconName::File,
            SuggestionKind::Branch => IconName::GitBranch,
            SuggestionKind::History => IconName::HistoryRerun,
        };
        let typed = match suggestion.kind {
            SuggestionKind::History => shown.line.text.trim_start(),
            // The list shows the names of files without their folder.
            SuggestionKind::File | SuggestionKind::Folder => shown
                .found
                .current
                .text
                .rsplit(['/', '\\', '='])
                .next()
                .unwrap_or_default(),
            _ => shown.found.current.text.as_str(),
        };
        let typed_length = typed.chars().count();
        let end = suggestion
            .label
            .char_indices()
            .nth(typed_length)
            .map_or(suggestion.label.len(), |(end, _)| end);
        let is_selected = shown.selected == Some(index);
        let colors = cx.theme().colors();
        Some(
            h_flex()
                .id(("terminal-completion", index))
                .h(row_height)
                .w_full()
                .px_1()
                .gap_2()
                .rounded_sm()
                .when(is_selected, |row| row.bg(colors.element_selected))
                .when(!is_selected, |row| {
                    row.hover(|style| style.bg(colors.element_hover))
                })
                .child(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                .child(
                    HighlightedLabel::from_ranges(suggestion.label.clone(), vec![0..end])
                        .single_line()
                        .truncate(),
                )
                .when(!suggestion.detail.is_empty(), |row| {
                    row.child(
                        Label::new(suggestion.detail.clone())
                            .color(Color::Muted)
                            .single_line()
                            .truncate(),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.completions_are_current(cx) {
                        this.insert_suggestion(index, cx);
                    }
                }))
                .into_any_element(),
        )
    }

    /// The entry of the menus that turns the completion off and on.
    pub(crate) fn completion_entry(
        menu: ui::ContextMenu,
        view: gpui::WeakEntity<Self>,
        cx: &App,
    ) -> ui::ContextMenu {
        menu.toggleable_entry(
            "Command Completion",
            TerminalSettings::get_global(cx).completion,
            IconPosition::Start,
            None,
            move |window, cx| {
                view.update(cx, |view, cx| {
                    view.toggle_command_completion(&ToggleCommandCompletion, window, cx)
                })
                .log_err();
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Entity, TestAppContext, VisualTestContext};
    use settings::SettingsStore;
    use terminal::{CommandShell, Terminal};

    const PROMPT: &str = "\x1b]133;D;aid=test\x07\x1b]133;A;aid=test\x07$ \x1b]133;B;aid=test\x07";

    async fn open(
        cx: &mut TestAppContext,
    ) -> (
        Entity<TerminalView>,
        Entity<Terminal>,
        &mut VisualTestContext,
    ) {
        let (project, _, window) = crate::tests::init_test_with_window(cx).await;
        let (_, terminal, view) =
            crate::tests::add_display_only_terminal(&project, window, true, false, cx);
        cx.update(|cx| {
            // In the order in which the program loads them.
            for keymap in [
                settings::DEFAULT_KEYMAP_PATH,
                "keymaps/feather/default.json",
                "keymaps/linux/jetbrains.json",
                "keymaps/feather/jetbrains.json",
            ] {
                cx.bind_keys(
                    settings::KeymapFile::load_asset_allow_partial_failure(keymap, cx).unwrap(),
                );
            }
        });
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        terminal.update(cx, |terminal, _| {
            terminal.simulate_shell(CommandShell::PowerShell)
        });
        output(&terminal, PROMPT, cx);
        (view, terminal, cx)
    }

    fn output(terminal: &Entity<Terminal>, output: &str, cx: &mut VisualTestContext) {
        terminal.update(cx, |terminal, cx| terminal.write_shell_output(output, cx));
        cx.run_until_parked();
    }

    /// Types letters, which the shell shows.
    fn type_letters(terminal: &Entity<Terminal>, letters: &str, cx: &mut VisualTestContext) {
        cx.simulate_input(letters);
        output(terminal, letters, cx);
    }

    fn shown(view: &Entity<TerminalView>, cx: &mut VisualTestContext) -> Vec<String> {
        view.read_with(cx, |view, _| {
            view.completion
                .shown
                .iter()
                .flat_map(|shown| &shown.found.list)
                .map(|suggestion| suggestion.value.clone())
                .collect()
        })
    }

    fn sent(terminal: &Entity<Terminal>, cx: &mut VisualTestContext) -> String {
        terminal.update(cx, |terminal, _| {
            String::from_utf8(terminal.take_input_log().concat()).unwrap()
        })
    }

    #[gpui::test]
    async fn test_a_suggestion_is_chosen_and_inserted(cx: &mut TestAppContext) {
        let (view, terminal, cx) = open(cx).await;
        type_letters(&terminal, "git st", cx);
        assert_eq!(shown(&view, cx), ["stash", "status"]);
        assert_eq!(sent(&terminal, cx), "git st");

        // The arrows stay in the list and go round.
        cx.simulate_keystrokes("down down up");
        assert_eq!(sent(&terminal, cx), "");
        cx.simulate_keystrokes("enter");
        assert_eq!(sent(&terminal, cx), "atus", "the line is not run");
        output(&terminal, "atus", cx);
        assert_eq!(shown(&view, cx), Vec::<String>::new());
        cx.simulate_keystrokes("enter");
        assert_eq!(sent(&terminal, cx), "\r");
    }

    #[gpui::test]
    async fn test_escape_keeps_the_text(cx: &mut TestAppContext) {
        let (view, terminal, cx) = open(cx).await;
        type_letters(&terminal, "git s", cx);
        assert!(!shown(&view, cx).is_empty());
        sent(&terminal, cx);
        cx.simulate_keystrokes("escape");
        assert!(shown(&view, cx).is_empty());
        assert_eq!(sent(&terminal, cx), "", "the shell would delete the line");
        // The list stays away for this word, and comes back when it is asked for.
        type_letters(&terminal, "t", cx);
        assert!(shown(&view, cx).is_empty());
        cx.simulate_keystrokes("ctrl-space");
        cx.run_until_parked();
        assert_eq!(shown(&view, cx), ["stash", "status"]);
        cx.simulate_keystrokes("tab");
        assert_eq!(sent(&terminal, cx), "tash", "the `t` was typed");
        output(&terminal, "ash", cx);
        type_letters(&terminal, " po", cx);
        assert_eq!(shown(&view, cx), ["pop"], "the next word has a list again");
        cx.simulate_keystrokes("escape escape");
        assert_eq!(
            sent(&terminal, cx),
            " po\x1b",
            "the second one is for the shell"
        );
    }

    #[gpui::test]
    async fn test_enter_runs_what_is_complete_or_typed_fast(cx: &mut TestAppContext) {
        let (view, terminal, cx) = open(cx).await;
        // `t` is a name of its own, so the longer ones are only offered.
        type_letters(&terminal, "cargo t", cx);
        assert!(shown(&view, cx).contains(&"test".to_string()));
        cx.simulate_keystrokes("enter");
        assert_eq!(sent(&terminal, cx), "cargo t\r");
        output(
            &terminal,
            &format!("\r\n\x1b]133;C;aid=test\x07out\r\n{PROMPT}"),
            cx,
        );
        assert!(shown(&view, cx).is_empty());

        type_letters(&terminal, "git sta", cx);
        assert_eq!(shown(&view, cx), ["stash", "status"]);
        // The shell has not shown the last letters yet, and the list still belongs to the old ones.
        cx.simulate_input("sh");
        cx.simulate_keystrokes("enter");
        assert_eq!(sent(&terminal, cx), "git stash\r");
        assert!(shown(&view, cx).is_empty());
    }

    #[gpui::test]
    async fn test_enter_runs_what_was_pasted_or_sent(cx: &mut TestAppContext) {
        let (view, terminal, cx) = open(cx).await;
        type_letters(&terminal, "git st", cx);
        assert_eq!(shown(&view, cx), ["stash", "status"]);
        sent(&terminal, cx);
        // The shell has not shown the pasted text yet, and the list still belongs to the old line.
        terminal.update(cx, |terminal, _| terminal.paste("ash drop"));
        cx.simulate_keystrokes("enter");
        assert_eq!(sent(&terminal, cx), "ash drop\r");
        output(
            &terminal,
            &format!("ash drop\r\n\x1b]133;C;aid=test\x07{PROMPT}"),
            cx,
        );

        type_letters(&terminal, "git st", cx);
        assert_eq!(shown(&view, cx), ["stash", "status"]);
        sent(&terminal, cx);
        terminal.update(cx, |terminal, _| terminal.paste("ash"));
        output(&terminal, "ash", cx);
        assert!(shown(&view, cx).is_empty(), "no list comes after a paste");

        type_letters(&terminal, " po", cx);
        assert_eq!(shown(&view, cx), ["pop"], "typing brings it back");
        sent(&terminal, cx);
        cx.update(|window, cx| {
            window.dispatch_action(Box::new(crate::SendText("p".into())), cx);
        });
        cx.run_until_parked();
        assert!(shown(&view, cx).is_empty());
        cx.simulate_keystrokes("enter");
        assert_eq!(sent(&terminal, cx), "p\r");
    }

    #[gpui::test]
    async fn test_no_list_without_a_prompt(cx: &mut TestAppContext) {
        let (view, terminal, cx) = open(cx).await;
        output(&terminal, "python\r\n\x1b]133;C;aid=test\x07>>> ", cx);
        type_letters(&terminal, "git st", cx);
        assert!(shown(&view, cx).is_empty(), "a program reads the letters");
        sent(&terminal, cx);
        for keys in ["ctrl-space", "up", "enter", "tab", "escape"] {
            cx.simulate_keystrokes(keys);
        }
        assert_eq!(sent(&terminal, cx), "\0\x1b[A\r\t\x1b");

        output(&terminal, &format!("\r\n{PROMPT}"), cx);
        cx.update(|_, cx| {
            cx.update_global(|store: &mut SettingsStore, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.terminal.get_or_insert_default().completion = Some(false);
                });
            });
        });
        type_letters(&terminal, "git st", cx);
        assert!(shown(&view, cx).is_empty(), "it is turned off");
    }

    #[gpui::test]
    async fn test_a_word_is_written_anew_when_its_letters_differ(cx: &mut TestAppContext) {
        let (view, terminal, cx) = open(cx).await;
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir(folder.path().join("My Files")).unwrap();
        let path = folder.path().to_string_lossy().replace('\\', "/");
        output(
            &terminal,
            &format!("\r\n\x1b]133;A;cwd={path};aid=test\x07$ \x1b]133;B;aid=test\x07"),
            cx,
        );
        type_letters(&terminal, "cd my", cx);
        assert_eq!(shown(&view, cx), ["My Files\\"]);
        sent(&terminal, cx);
        cx.simulate_keystrokes("enter");
        assert_eq!(
            sent(&terminal, cx),
            "\x7f\x7f'My Files\\'\x1b[D",
            "the cursor stands before the quote"
        );
    }
}
