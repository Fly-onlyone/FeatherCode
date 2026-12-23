//! The filters above the log: text, branch, author, date and path. What is set shows as chips.

use crate::feather_fields_modal::{FieldsModal, ModalField, open_after_menu};
use anyhow::Result;
use editor::{Editor, EditorEvent};
use git::{
    feather_log::{LogAuthor, LogDate, LogDates, LogFilter},
    feather_operations::short_reference,
    repository::RepoPath,
};
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, SharedString, Subscription, Task,
    WeakEntity, Window, actions,
};
use project::git_store::Repository;
use std::time::Duration;
use ui::{ContextMenu, Metrics, PopoverMenu, ToolWindowHeader, Tooltip, prelude::*};
use workspace::Workspace;
use zed_actions::search::ToggleCaseSensitive;

actions!(
    git_graph,
    [
        /// Reads the text of the log filter as a regular expression.
        ToggleRegex
    ]
);

const TYPING_DELAY: Duration = Duration::from_millis(400);
const MOST_AUTHORS_IN_MENU: usize = 15;
const MOST_BRANCHES_IN_MENU: usize = 30;

pub(crate) struct LogFilterChanged;

pub(crate) struct LogFilterBar {
    filter: LogFilter,
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
    text_editor: Entity<Editor>,
    apply_text: Task<()>,
    _subscription: Subscription,
}

impl EventEmitter<LogFilterChanged> for LogFilterBar {}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Condition {
    Text,
    Reference(String),
    Author,
    Dates,
    Path,
    FirstParent,
    NoMerges,
}

impl LogFilterBar {
    pub(crate) fn new(
        filter: LogFilter,
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Message or hash", window, cx);
            editor.set_text(filter.text.clone(), window, cx);
            editor
        });
        let subscription = cx.subscribe(&text_editor, |this, _, event, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.apply_text = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(TYPING_DELAY).await;
                    this.update(cx, |this, cx| this.apply_text(cx)).ok();
                });
            }
        });
        Self {
            filter,
            repository,
            workspace,
            text_editor,
            apply_text: Task::ready(()),
            _subscription: subscription,
        }
    }

    pub(crate) fn filter(&self) -> &LogFilter {
        &self.filter
    }

    pub(crate) fn update_filter(
        &mut self,
        change: impl FnOnce(&mut LogFilter),
        cx: &mut Context<Self>,
    ) {
        let mut filter = self.filter.clone();
        change(&mut filter);
        if filter != self.filter {
            self.filter = filter;
            cx.emit(LogFilterChanged);
            cx.notify();
        }
    }

    pub(crate) fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_text(window, cx);
        self.update_filter(|filter| *filter = LogFilter::default(), cx);
    }

    fn clear_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.text_editor
            .update(cx, |editor, cx| editor.set_text("", window, cx));
        self.apply_text(cx);
    }

    fn apply_text(&mut self, cx: &mut Context<Self>) {
        // Whatever is still waiting for the end of the typing is older than this.
        self.apply_text = Task::ready(());
        let text = self.text_editor.read(cx).text(cx).trim().to_string();
        self.update_filter(|filter| filter.text = text, cx);
    }

    fn toggle_case_sensitive(
        &mut self,
        _: &ToggleCaseSensitive,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_filter(
            |filter| filter.text_is_case_sensitive = !filter.text_is_case_sensitive,
            cx,
        );
    }

    fn toggle_regex(&mut self, _: &ToggleRegex, _: &mut Window, cx: &mut Context<Self>) {
        self.update_filter(|filter| filter.text_is_regex = !filter.text_is_regex, cx);
    }

    fn remove(&mut self, condition: &Condition, window: &mut Window, cx: &mut Context<Self>) {
        match condition {
            Condition::Text => self.clear_text(window, cx),
            Condition::Reference(reference) => self.update_filter(
                |filter| filter.references.retain(|kept| kept != reference),
                cx,
            ),
            Condition::Author => self.update_filter(|filter| filter.author = None, cx),
            Condition::Dates => self.update_filter(|filter| filter.dates = None, cx),
            Condition::Path => self.update_filter(|filter| filter.path = None, cx),
            Condition::FirstParent => self.update_filter(|filter| filter.first_parent = false, cx),
            Condition::NoMerges => self.update_filter(|filter| filter.no_merges = false, cx),
        }
    }

    fn conditions(&self) -> Vec<(Condition, String)> {
        let mut conditions = Vec::new();
        if !self.filter.text.is_empty() {
            conditions.push((Condition::Text, format!("Text: {}", self.filter.text)));
        }
        for reference in &self.filter.references {
            conditions.push((
                Condition::Reference(reference.clone()),
                format!("Branch: {}", short_reference(reference)),
            ));
        }
        if let Some(author) = &self.filter.author {
            conditions.push((
                Condition::Author,
                match author {
                    LogAuthor::Me => "Author: me".to_string(),
                    LogAuthor::Matching(author) => format!("Author: {author}"),
                },
            ));
        }
        if let Some(dates) = self.filter.dates {
            conditions.push((Condition::Dates, describe_dates(dates)));
        }
        if let Some(path) = &self.filter.path {
            conditions.push((Condition::Path, format!("Path: {path}")));
        }
        if self.filter.first_parent {
            conditions.push((Condition::FirstParent, "First parent".to_string()));
        }
        if self.filter.no_merges {
            conditions.push((Condition::NoMerges, "No merges".to_string()));
        }
        conditions
    }

    /// Changes the filter from an entry of a menu.
    fn change<Change>(
        this: &Entity<Self>,
        change: Change,
    ) -> impl Fn(&mut Window, &mut App) + 'static + use<Change>
    where
        Change: Fn(&mut LogFilter) + 'static,
    {
        let this = this.clone();
        move |_, cx| {
            this.update(cx, |this, cx| this.update_filter(&change, cx));
        }
    }

    fn branch_menu(this: Entity<Self>, window: &mut Window, cx: &mut App) -> Entity<ContextMenu> {
        let (branches, chosen) = {
            let this = this.read(cx);
            let mut branches = this
                .repository
                .read(cx)
                .branch_list
                .iter()
                .filter(|branch| !branch.is_remote())
                .cloned()
                .collect::<Vec<_>>();
            branches.sort_by_key(|branch| (!branch.is_head, branch.name().to_lowercase()));
            (branches, this.filter.references.clone())
        };
        ContextMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu.toggleable_entry(
                "All Branches",
                chosen.is_empty(),
                IconPosition::Start,
                None,
                Self::change(&this, |filter| filter.references.clear()),
            );
            menu = menu.separator();
            let left_out = branches.len().saturating_sub(MOST_BRANCHES_IN_MENU);
            for branch in branches.into_iter().take(MOST_BRANCHES_IN_MENU) {
                let reference = branch.ref_name.to_string();
                menu = menu.toggleable_entry(
                    branch.name().to_string(),
                    chosen.contains(&reference),
                    IconPosition::Start,
                    None,
                    Self::change(&this, move |filter| {
                        if filter.references.contains(&reference) {
                            filter.references.retain(|kept| *kept != reference);
                        } else {
                            filter.references.push(reference.clone());
                        }
                    }),
                );
            }
            if left_out > 0 {
                menu = menu.label(format!("{left_out} more in the list at the left"));
            }
            menu
        })
    }

    fn author_menu(this: Entity<Self>, window: &mut Window, cx: &mut App) -> Entity<ContextMenu> {
        let (authors, chosen) = {
            let this = this.read(cx);
            (
                this.repository.read(cx).known_authors(),
                this.filter.author.clone(),
            )
        };
        ContextMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu
                .toggleable_entry(
                    "Everybody",
                    chosen.is_none(),
                    IconPosition::Start,
                    None,
                    Self::change(&this, |filter| filter.author = None),
                )
                .toggleable_entry(
                    "Me",
                    chosen == Some(LogAuthor::Me),
                    IconPosition::Start,
                    None,
                    Self::change(&this, |filter| filter.author = Some(LogAuthor::Me)),
                )
                .entry("Other Author…", None, {
                    let this = this.clone();
                    move |window, cx| {
                        this.update(cx, |this, cx| this.ask_for_author(window, cx));
                    }
                })
                .separator();
            for author in authors.into_iter().take(MOST_AUTHORS_IN_MENU) {
                let condition = LogAuthor::Matching(author.to_string());
                menu = menu.toggleable_entry(
                    author,
                    chosen.as_ref() == Some(&condition),
                    IconPosition::Start,
                    None,
                    Self::change(&this, move |filter| {
                        filter.author = Some(condition.clone());
                    }),
                );
            }
            menu
        })
    }

    fn date_menu(this: Entity<Self>, window: &mut Window, cx: &mut App) -> Entity<ContextMenu> {
        let chosen = this.read(cx).filter.dates;
        ContextMenu::build(window, cx, move |mut menu, _, _| {
            for (label, dates) in [
                ("Any Time", None),
                ("Last 24 Hours", Some(LogDates::LastDays(1))),
                ("Last 7 Days", Some(LogDates::LastDays(7))),
                ("Last 30 Days", Some(LogDates::LastDays(30))),
                ("Last Year", Some(LogDates::LastDays(365))),
            ] {
                menu = menu.toggleable_entry(
                    label,
                    chosen == dates,
                    IconPosition::Start,
                    None,
                    Self::change(&this, move |filter| filter.dates = dates),
                );
            }
            menu.separator()
                .entry("Choose Dates…", None, move |window, cx| {
                    this.update(cx, |this, cx| this.ask_for_dates(window, cx));
                })
        })
    }

    fn path_menu(this: Entity<Self>, window: &mut Window, cx: &mut App) -> Entity<ContextMenu> {
        let (current_file, has_path) = {
            let this = this.read(cx);
            (this.current_file(cx), this.filter.path.is_some())
        };
        ContextMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu.toggleable_entry(
                "All Files",
                !has_path,
                IconPosition::Start,
                None,
                Self::change(&this, |filter| filter.path = None),
            );
            if let Some(path) = current_file {
                menu = menu.entry(
                    format!("Current File: {path}"),
                    None,
                    Self::change(&this, move |filter| filter.path = Some(path.clone())),
                );
            }
            menu.entry("Choose a File or Folder…", None, move |window, cx| {
                this.update(cx, |this, cx| this.ask_for_path(window, cx));
            })
        })
    }

    /// The file of the active editor, when it belongs to the repository.
    fn current_file(&self, cx: &App) -> Option<String> {
        let project_path = self
            .workspace
            .upgrade()?
            .read(cx)
            .active_item(cx)?
            .project_path(cx)?;
        let path = self
            .repository
            .read(cx)
            .project_path_to_repo_path(&project_path, cx)?;
        Some(path.as_unix_str().to_string()).filter(|path| !path.is_empty())
    }

    fn ask_for_author(&self, window: &mut Window, cx: &mut Context<Self>) {
        let author = match &self.filter.author {
            Some(LogAuthor::Matching(author)) => author.clone(),
            _ => String::new(),
        };
        self.show_form(
            "Commits of an Author",
            vec![ModalField {
                label: "A part of the name or the email address",
                placeholder: "Name or email",
                initial_text: author,
            }],
            |texts, filter| {
                filter.author = texts
                    .first()
                    .filter(|author| !author.is_empty())
                    .map(|author| LogAuthor::Matching(author.clone()));
                Ok(())
            },
            window,
            cx,
        );
    }

    fn ask_for_dates(&self, window: &mut Window, cx: &mut Context<Self>) {
        let (from, to) = match self.filter.dates {
            Some(LogDates::Between { from, to }) => (from, to),
            _ => (None, None),
        };
        let text = |date: Option<LogDate>| date.map(|date| date.to_string()).unwrap_or_default();
        self.show_form(
            "Commits between Two Dates",
            vec![
                ModalField {
                    label: "From (empty: from the beginning)",
                    placeholder: "2026-01-31",
                    initial_text: text(from),
                },
                ModalField {
                    label: "To (empty: until now)",
                    placeholder: "2026-12-31",
                    initial_text: text(to),
                },
            ],
            |texts, filter| {
                filter.dates = parse_dates(texts)?;
                Ok(())
            },
            window,
            cx,
        );
    }

    fn ask_for_path(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_form(
            "Commits That Changed a File or Folder",
            vec![ModalField {
                label: "Path from the folder of the repository",
                placeholder: "src/main.rs",
                initial_text: self.filter.path.clone().unwrap_or_default(),
            }],
            |texts, filter| {
                filter.path = parse_path(texts.first().map_or("", String::as_str))?;
                Ok(())
            },
            window,
            cx,
        );
    }

    fn show_form(
        &self,
        title: &'static str,
        fields: Vec<ModalField>,
        apply: impl Fn(&[String], &mut LogFilter) -> Result<()> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.weak_entity();
        open_after_menu(
            self.workspace.clone(),
            move |workspace, window, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    FieldsModal::new(
                        title,
                        fields,
                        vec!["Filter"],
                        move |texts, _, _, cx| {
                            this.update(cx, |this, cx| {
                                let mut filter = this.filter.clone();
                                apply(texts, &mut filter)?;
                                this.update_filter(|old_filter| *old_filter = filter, cx);
                                anyhow::Ok(())
                            })?
                        },
                        window,
                        cx,
                    )
                });
            },
            window,
            cx,
        );
    }

    fn render_menu_button(
        id: &'static str,
        label: &'static str,
        is_set: bool,
        build: fn(Entity<Self>, &mut Window, &mut App) -> Entity<ContextMenu>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let this = cx.entity();
        PopoverMenu::new(id)
            .trigger(
                Button::new(SharedString::from(format!("{id}-button")), label)
                    .label_size(LabelSize::Small)
                    .color(if is_set { Color::Accent } else { Color::Muted })
                    .tab_index(0isize)
                    .end_icon(
                        Icon::new(IconName::ChevronDown)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
            .menu(move |window, cx| Some(build(this.clone(), window, cx)))
    }
}

impl Focusable for LogFilterBar {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.text_editor.focus_handle(cx)
    }
}

impl Render for LogFilterBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_focused = self.text_editor.focus_handle(cx).is_focused(window);
        let conditions = self.conditions();
        let metrics = Metrics::get(cx);
        v_flex()
            .key_context("GitLogFilters")
            .w_full()
            .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| this.apply_text(cx)))
            .on_action(cx.listener(Self::toggle_case_sensitive))
            .on_action(cx.listener(Self::toggle_regex))
            .child(
                h_flex()
                    .w_full()
                    .px(metrics.panel_toolbar_inset_x.rems())
                    .py(metrics.panel_toolbar_inset_y.rems())
                    .gap(metrics.dialog_label_gap.rems())
                    .flex_wrap()
                    .child(
                        h_flex()
                            .min_h(metrics.control_height.rems())
                            .w(rems(18.))
                            .px(metrics.control_inset.rems())
                            .gap_1p5()
                            .map(|this| ui::field_shape(this, is_focused, cx))
                            .child(
                                Icon::new(IconName::MagnifyingGlass)
                                    .size(IconSize::Small)
                                    .color(Color::Muted),
                            )
                            .child(div().flex_1().min_w_0().child(self.text_editor.clone()))
                            .child(
                                ToolWindowHeader::button(
                                    "log-case-sensitive",
                                    IconName::CaseSensitive,
                                )
                                .toggle_state(self.filter.text_is_case_sensitive)
                                .tab_index(0isize)
                                .aria_label("Match case")
                                .tooltip(Tooltip::for_action_title(
                                    "Match Case",
                                    &ToggleCaseSensitive,
                                ))
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.toggle_case_sensitive(
                                            &ToggleCaseSensitive,
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                ToolWindowHeader::button("log-regex", IconName::Regex)
                                    .toggle_state(self.filter.text_is_regex)
                                    .tab_index(0isize)
                                    .aria_label("Regular expression")
                                    .tooltip(Tooltip::for_action_title(
                                        "Regular Expression",
                                        &ToggleRegex,
                                    ))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_regex(&ToggleRegex, window, cx);
                                    })),
                            ),
                    )
                    .child(Self::render_menu_button(
                        "log-branch",
                        "Branch",
                        !self.filter.references.is_empty(),
                        Self::branch_menu,
                        cx,
                    ))
                    .child(Self::render_menu_button(
                        "log-author",
                        "Author",
                        self.filter.author.is_some(),
                        Self::author_menu,
                        cx,
                    ))
                    .child(Self::render_menu_button(
                        "log-date",
                        "Date",
                        self.filter.dates.is_some(),
                        Self::date_menu,
                        cx,
                    ))
                    .child(Self::render_menu_button(
                        "log-path",
                        "Path",
                        self.filter.path.is_some(),
                        Self::path_menu,
                        cx,
                    )),
            )
            .when(!conditions.is_empty(), |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .px(metrics.panel_toolbar_inset_x.rems())
                        .pb(metrics.panel_toolbar_inset_y.rems())
                        .gap(metrics.dialog_label_gap.rems())
                        .flex_wrap()
                        .children(conditions.into_iter().enumerate().map(
                            |(index, (condition, label))| {
                                Button::new(("log-condition", index), label.clone())
                                    .label_size(LabelSize::Small)
                                    .style(ButtonStyle::Tinted(ui::TintColor::Accent))
                                    .truncate(true)
                                    .tab_index(0isize)
                                    .aria_label(format!("Remove the filter {label}"))
                                    .end_icon(Icon::new(IconName::Close).size(IconSize::XSmall))
                                    .tooltip(Tooltip::text("Remove This Filter"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.remove(&condition, window, cx);
                                    }))
                            },
                        ))
                        .child(
                            Button::new("clear-log-filters", "Clear All")
                                .label_size(LabelSize::Small)
                                .color(Color::Muted)
                                .tab_index(0isize)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.clear(window, cx);
                                })),
                        ),
                )
            })
    }
}

fn describe_dates(dates: LogDates) -> String {
    match dates {
        LogDates::LastDays(1) => "Date: last 24 hours".into(),
        LogDates::LastDays(days) => format!("Date: last {days} days"),
        LogDates::Between {
            from: Some(from),
            to: Some(to),
        } => format!("Date: {from} to {to}"),
        LogDates::Between {
            from: Some(from),
            to: None,
        } => format!("Date: from {from}"),
        LogDates::Between { from: None, to } => match to {
            Some(to) => format!("Date: to {to}"),
            None => "Date: any".into(),
        },
    }
}

fn parse_dates(texts: &[String]) -> Result<Option<LogDates>> {
    let parse = |index: usize| -> Result<Option<LogDate>> {
        match texts.get(index) {
            Some(text) if !text.is_empty() => Ok(Some(text.parse()?)),
            _ => Ok(None),
        }
    };
    let (from, to) = (parse(0)?, parse(1)?);
    if let (Some(from), Some(to)) = (from, to) {
        anyhow::ensure!(from <= to, "The first date is after the second one");
    }
    Ok((from.is_some() || to.is_some()).then_some(LogDates::Between { from, to }))
}

fn parse_path(text: &str) -> Result<Option<String>> {
    let path = text.replace('\\', "/");
    let path = path.trim_start_matches("./").trim_matches('/');
    if path.is_empty() || path == "." {
        return Ok(None);
    }
    let path = RepoPath::new(path)
        .map_err(|_| anyhow::anyhow!("Enter a path inside the repository, such as src/main.rs"))?;
    Ok(Some(path.as_unix_str().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dates_of_the_form() {
        let texts = |from: &str, to: &str| [from.to_string(), to.to_string()];
        assert_eq!(parse_dates(&texts("", "")).unwrap(), None);
        let dates = parse_dates(&texts("2026-01-31", "2026-02-28"))
            .unwrap()
            .unwrap();
        assert_eq!(describe_dates(dates), "Date: 2026-01-31 to 2026-02-28");
        let dates = parse_dates(&texts("", "2026-02-28")).unwrap().unwrap();
        assert_eq!(describe_dates(dates), "Date: to 2026-02-28");

        assert!(parse_dates(&texts("2026-02-30", "")).is_err());
        assert!(parse_dates(&texts("yesterday", "")).is_err());
        assert!(parse_dates(&texts("2026-03-01", "2026-02-28")).is_err());
    }

    #[test]
    fn test_path_of_the_form() {
        assert_eq!(parse_path("").unwrap(), None);
        assert_eq!(
            parse_path(r".\src\ä b.rs").unwrap().as_deref(),
            Some("src/ä b.rs")
        );
        assert_eq!(parse_path("src/").unwrap().as_deref(), Some("src"));
        assert!(parse_path("../elsewhere").is_err());
    }
}
