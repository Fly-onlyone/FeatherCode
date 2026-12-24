//! The bar above a `.sql` file: its data source and schema, the buttons that run it, and its
//! transaction.

use crate::{
    CancelStatement, Execute, ExplainAnalyse, ExplainPlan, QueryHistory, ViewParameters,
    console::{Console, attach, console_of},
    store::{Level, SourceId},
};
use editor::Editor;
use feather_database::{TransactionMode, TransactionState, analyze_refusal};
use gpui::{
    Action, Anchor, App, Context, Entity, EventEmitter, Render, Subscription, WeakEntity, Window,
};
use ui::{ContextMenu, Divider, PopoverMenu, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{ToolbarItemEvent, ToolbarItemLocation, ToolbarItemView, item::ItemHandle};

#[derive(Default)]
pub struct ConsoleToolbar {
    console: Option<WeakEntity<Console>>,
    editor: Option<WeakEntity<Editor>>,
    subscriptions: Vec<Subscription>,
}

impl ConsoleToolbar {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn is_shown(&self) -> bool {
        self.console.is_some()
    }

    /// Draws again when the console, its session or the data sources change.
    fn watch(&mut self, console: &Entity<Console>, cx: &mut Context<Self>) {
        self.subscriptions = vec![cx.observe(console, |this, console, cx| {
            this.watch(&console, cx);
            cx.notify();
        })];
        let console = console.read(cx);
        let session = console.session().cloned();
        let store = console.store();
        if let Some(session) = session {
            self.subscriptions
                .push(cx.observe(&session, |_, _, cx| cx.notify()));
        }
        if let Some(store) = store {
            self.subscriptions
                .push(cx.observe(&store, |_, _, cx| cx.notify()));
        }
    }

    fn sources_menu(
        console: &WeakEntity<Console>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>> {
        let console = console.upgrade()?;
        let store = console.read(cx).store()?;
        let current = console
            .read(cx)
            .session()
            .map(|session| session.read(cx).source.clone());
        let sources: Vec<(SourceId, SharedString)> = store
            .read(cx)
            .sources()
            .filter(|source| source.engine().is_some())
            .map(|source| (source.id.clone(), source.name()))
            .collect();
        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
            if sources.is_empty() {
                return menu.label("The project has no data source that Feather can use.");
            }
            for (id, name) in sources {
                let console = console.downgrade();
                let is_current = current.as_ref() == Some(&id);
                menu = menu.toggleable_entry(
                    name,
                    is_current,
                    IconPosition::Start,
                    None,
                    move |window, cx| {
                        console
                            .update(cx, |console, cx| {
                                console.set_target(id.clone(), None, window, cx)
                            })
                            .log_err();
                    },
                );
            }
            menu
        }))
    }

    /// The schemas that were read already. Opening the menu is no reason to connect.
    fn schemas_menu(
        console: &WeakEntity<Console>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>> {
        let console = console.upgrade()?;
        let store = console.read(cx).store()?;
        let session = console.read(cx).session()?.clone();
        let source = session.read(cx).source.clone();
        let current = session.read(cx).schema.clone();
        let names: Option<Vec<String>> = store
            .read(cx)
            .source(&source)?
            .cache
            .snapshot()
            .schemas
            .as_ref()
            .map(|schemas| schemas.iter().map(|schema| schema.name.clone()).collect());
        Some(ContextMenu::build(window, cx, move |menu, _, _| {
            let choose = |schema: Option<String>| {
                let console = console.downgrade();
                let source = source.clone();
                move |window: &mut Window, cx: &mut App| {
                    console
                        .update(cx, |console, cx| {
                            console.set_target(source.clone(), schema.clone(), window, cx)
                        })
                        .log_err();
                }
            };
            let mut menu = menu.toggleable_entry(
                "Default of the data source",
                current.is_none(),
                IconPosition::Start,
                None,
                choose(None),
            );
            match names {
                Some(names) => {
                    for name in names {
                        menu = menu.toggleable_entry(
                            name.clone(),
                            current.as_ref() == Some(&name),
                            IconPosition::Start,
                            None,
                            choose(Some(name)),
                        );
                    }
                }
                None => {
                    let store = store.clone();
                    let source = source.clone();
                    menu = menu.separator().entry(
                        "Connect and Read the Schemas",
                        None,
                        move |window, cx| {
                            store.update(cx, |store, cx| {
                                store.load(&source, Level::Schemas, window, cx)
                            });
                        },
                    );
                }
            }
            menu
        }))
    }

    fn modes_menu(
        console: &WeakEntity<Console>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>> {
        let console = console.upgrade()?;
        let current = console.read(cx).session()?.read(cx).mode();
        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
            for mode in [TransactionMode::Automatic, TransactionMode::Manual] {
                let console = console.downgrade();
                menu = menu.toggleable_entry(
                    mode_name(mode),
                    mode == current,
                    IconPosition::Start,
                    None,
                    move |window, cx| {
                        console
                            .update(cx, |console, cx| console.set_mode(mode, window, cx))
                            .log_err();
                    },
                );
            }
            menu
        }))
    }
}

fn mode_name(mode: TransactionMode) -> &'static str {
    match mode {
        TransactionMode::Automatic => "Commit: Automatic",
        TransactionMode::Manual => "Commit: By Hand",
    }
}

impl EventEmitter<ToolbarItemEvent> for ConsoleToolbar {}

impl ToolbarItemView for ConsoleToolbar {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> ToolbarItemLocation {
        let editor = active_pane_item.and_then(|item| item.act_as::<Editor>(cx));
        // A new editor is shown before `observe_new` runs, and nothing asks for the place of the
        // bar again afterwards.
        if let Some(editor) = &editor {
            editor.update(cx, attach);
        }
        let console = editor
            .as_ref()
            .and_then(|editor| console_of(editor.read(cx)));
        self.editor = editor.map(|editor| editor.downgrade());
        self.console = console.as_ref().map(Entity::downgrade);
        cx.notify();
        match console {
            Some(console) => {
                self.watch(&console, cx);
                ToolbarItemLocation::Secondary
            }
            None => {
                self.subscriptions.clear();
                ToolbarItemLocation::Hidden
            }
        }
    }
}

impl Render for ConsoleToolbar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(weak_console) = self.console.clone() else {
            return h_flex();
        };
        let Some(console) = weak_console.upgrade() else {
            return h_flex();
        };
        let session = console.read(cx).session().cloned();
        let (source, schema, mode, transaction, is_busy) = match &session {
            Some(session) => {
                let session = session.read(cx);
                let name = console
                    .read(cx)
                    .store()
                    .and_then(|store| Some(store.read(cx).source(&session.source)?.name()));
                (
                    name,
                    session.schema.clone(),
                    session.mode(),
                    session.transaction(),
                    session.is_busy(),
                )
            }
            None => (
                None,
                None,
                TransactionMode::Automatic,
                TransactionState::None,
                false,
            ),
        };
        let is_bound = session.is_some();
        let editor = self.editor.clone();
        let is_in_editor = console.read(cx).shows_results_in_editor(cx);
        // The actions of the console work on the active tab, so the editor gets the focus first.
        let console_button = |id: &'static str,
                              icon: IconName,
                              label: &'static str,
                              action: Box<dyn Action>,
                              is_enabled: bool| {
            let tooltip_action = action.boxed_clone();
            let editor = editor.clone();
            IconButton::new(id, icon)
                .icon_size(IconSize::Small)
                .aria_label(label)
                .tab_index(0isize)
                .disabled(!is_enabled)
                .tooltip(move |_, cx| Tooltip::for_action(label, &*tooltip_action, cx))
                .on_click(move |_, window, cx| {
                    if let Some(editor) = editor.as_ref().and_then(WeakEntity::upgrade) {
                        let focus_handle = gpui::Focusable::focus_handle(&editor, cx);
                        window.focus(&focus_handle, cx);
                        window.dispatch_action(action.boxed_clone(), cx);
                    }
                })
        };
        let explain = console_button(
            "explain-statement",
            IconName::ListTree,
            "Explain Plan",
            Box::new(ExplainPlan),
            !is_busy,
        );
        let history = console_button(
            "query-history",
            IconName::HistoryRerun,
            "Query History",
            Box::new(QueryHistory),
            true,
        );
        // The server that answered knows better than the data source which engine it is.
        let refusal = session.as_ref().and_then(|session| {
            let session = session.read(cx);
            let (engine, version) = match session.server() {
                Some(server) => (server.engine, Some(server.version_number)),
                None => (
                    console.read(cx).store()?.read(cx).engine(&session.source)?,
                    None,
                ),
            };
            analyze_refusal(engine, version)
        });
        let analyse = match refusal {
            Some(reason) => IconButton::new("analyse-statement", IconName::Flame)
                .icon_size(IconSize::Small)
                .aria_label("Explain Analyse")
                .disabled(true)
                .tooltip(Tooltip::text(reason)),
            None => console_button(
                "analyse-statement",
                IconName::Flame,
                "Explain Analyse",
                Box::new(ExplainAnalyse),
                !is_busy,
            ),
        };
        let parameters = {
            let editor = self.editor.clone();
            Button::new("view-parameters", "Parameters")
                .label_size(LabelSize::Small)
                .tab_index(0isize)
                .disabled(is_busy)
                .tooltip(|_, cx| Tooltip::for_action("View Parameters", &ViewParameters, cx))
                .on_click(move |_, window, cx| {
                    // The action looks for the console in the active tab.
                    if let Some(editor) = editor.as_ref().and_then(WeakEntity::upgrade) {
                        let focus_handle = gpui::Focusable::focus_handle(&editor, cx);
                        window.focus(&focus_handle, cx);
                        window.dispatch_action(Box::new(ViewParameters), cx);
                    }
                })
        };
        let in_editor = {
            let console = weak_console.clone();
            IconButton::new("in-editor-results", IconName::Split)
                .icon_size(IconSize::Small)
                .toggle_state(is_in_editor)
                .aria_label("In-Editor Results")
                .tab_index(0isize)
                .tooltip(Tooltip::text("In-Editor Results"))
                .on_click(move |_, _, cx| {
                    console
                        .update(cx, |console, cx| console.toggle_results_in_editor(cx))
                        .log_err();
                })
        };
        let sources_menu = {
            let console = weak_console.clone();
            PopoverMenu::new("console-sources")
                .trigger_with_tooltip(
                    Button::new(
                        "console-source",
                        source.unwrap_or_else(|| "Choose a Data Source".into()),
                    )
                    .style(ButtonStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .end_icon(
                        Icon::new(IconName::ChevronDown)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .tab_index(0isize)
                    .disabled(is_busy),
                    Tooltip::text("The data source of this file"),
                )
                .anchor(Anchor::TopLeft)
                .menu(move |window, cx| Self::sources_menu(&console, window, cx))
        };
        h_flex()
            .w_full()
            .gap_1()
            .flex_wrap()
            .child(sources_menu)
            .when(is_bound, |this| {
                let schemas = weak_console.clone();
                let modes = weak_console.clone();
                this.child(
                    PopoverMenu::new("console-schemas")
                        .trigger_with_tooltip(
                            Button::new(
                                "console-schema",
                                schema.map_or_else(|| "Default Schema".into(), SharedString::from),
                            )
                            .style(ButtonStyle::Outlined)
                            .label_size(LabelSize::Small)
                            .end_icon(
                                Icon::new(IconName::ChevronDown)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .tab_index(0isize)
                            .disabled(is_busy),
                            Tooltip::text("Where names without a schema are looked up"),
                        )
                        .anchor(Anchor::TopLeft)
                        .menu(move |window, cx| Self::schemas_menu(&schemas, window, cx)),
                )
                .child(Divider::vertical())
                .child(
                    IconButton::new("run-statement", IconName::PlayFilled)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Success)
                        .aria_label("Run")
                        .tab_index(0isize)
                        .disabled(is_busy)
                        .tooltip(|_, cx| {
                            Tooltip::for_action(
                                "Run the Statement at the Cursor, or the Selection",
                                &Execute,
                                cx,
                            )
                        })
                        .on_click(move |_, window, cx| {
                            // The action looks for the console in the active tab.
                            if let Some(editor) = editor.as_ref().and_then(WeakEntity::upgrade) {
                                let focus_handle = gpui::Focusable::focus_handle(&editor, cx);
                                window.focus(&focus_handle, cx);
                                window.dispatch_action(Box::new(Execute), cx);
                            }
                        }),
                )
                .child(
                    IconButton::new("cancel-statement", IconName::Stop)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Error)
                        .aria_label("Cancel")
                        .tab_index(0isize)
                        .disabled(!is_busy)
                        .tooltip(|_, cx| {
                            Tooltip::for_action("Cancel the Statement", &CancelStatement, cx)
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            let session = this
                                .console
                                .as_ref()
                                .and_then(WeakEntity::upgrade)
                                .and_then(|console| console.read(cx).session().cloned());
                            if let Some(session) = session {
                                session.update(cx, |session, _| session.cancel());
                            }
                        })),
                )
                .child(explain)
                .child(analyse)
                .child(history)
                .child(parameters)
                .child(in_editor)
                .child(Divider::vertical())
                .child(
                    PopoverMenu::new("console-modes")
                        .trigger_with_tooltip(
                            Button::new("console-mode", mode_name(mode))
                                .style(ButtonStyle::Outlined)
                                .label_size(LabelSize::Small)
                                .end_icon(
                                    Icon::new(IconName::ChevronDown)
                                        .size(IconSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .tab_index(0isize)
                                .disabled(is_busy),
                            Tooltip::text("Who commits the changes of the statements"),
                        )
                        .anchor(Anchor::TopLeft)
                        .menu(move |window, cx| Self::modes_menu(&modes, window, cx)),
                )
            })
            .when(transaction != TransactionState::None, |this| {
                let commit = weak_console.clone();
                let roll_back = weak_console.clone();
                let has_failed = transaction == TransactionState::Failed;
                this.child(
                    Label::new(if has_failed {
                        "Transaction failed"
                    } else {
                        "Transaction open"
                    })
                    .size(LabelSize::Small)
                    .color(if has_failed {
                        Color::Error
                    } else {
                        Color::Warning
                    }),
                )
                .child(
                    Button::new("commit-transaction", "Commit")
                        .label_size(LabelSize::Small)
                        .tab_index(0isize)
                        .disabled(is_busy || has_failed)
                        .on_click(move |_, window, cx| {
                            commit
                                .update(cx, |console, cx| console.end_transaction(true, window, cx))
                                .log_err();
                        }),
                )
                .child(
                    Button::new("roll-back-transaction", "Roll Back")
                        .label_size(LabelSize::Small)
                        .tab_index(0isize)
                        .disabled(is_busy)
                        .on_click(move |_, window, cx| {
                            roll_back
                                .update(cx, |console, cx| {
                                    console.end_transaction(false, window, cx)
                                })
                                .log_err();
                        }),
                )
            })
    }
}
