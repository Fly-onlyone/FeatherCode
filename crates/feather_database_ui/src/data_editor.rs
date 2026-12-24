//! A result as a tab of the editor area: a table with the whole height, or the result of a console
//! with "In-Editor Results" below the console.

use crate::{
    database_settings::DatabaseSettings,
    result_view::{ResultOrigin, ResultView},
    session::Session,
    store::{DatabaseStore, SourceId},
};
use gpui::{
    AnyElement, App, Context, Entity, EntityId, EventEmitter, FocusHandle, Focusable, Render,
    SharedString, Subscription, Window,
};
use settings::Settings as _;
use ui::{Metrics, prelude::*};
use workspace::{
    Pane, SplitDirection, Workspace,
    item::{Item, ItemEvent, TabContentParams},
};

pub struct DataEditor {
    view: Entity<ResultView>,
    /// Changes or a transaction that closing the tab would lose.
    holds_work: bool,
    _subscriptions: Vec<Subscription>,
}

pub struct DataEditorChanged;

impl DataEditor {
    fn new(view: Entity<ResultView>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.observe(&view, |this: &mut Self, view, cx| {
                let view = view.read(cx);
                this.holds_work = view.has_changes() || view.open_transaction(cx).is_some();
                cx.emit(DataEditorChanged);
                cx.notify();
            }),
            cx.on_release(|this: &mut Self, cx| {
                // The connection of a table ends with its tab. That of a console goes on.
                let view = this.view.read(cx);
                if matches!(view.origin(), ResultOrigin::Table { .. }) {
                    let session = view.session().clone();
                    session.update(cx, |session, _| session.cancel());
                }
            }),
        ];
        Self {
            view,
            holds_work: false,
            _subscriptions: subscriptions,
        }
    }

    #[cfg(test)]
    pub fn view(&self) -> &Entity<ResultView> {
        &self.view
    }
}

impl EventEmitter<DataEditorChanged> for DataEditor {}

impl Focusable for DataEditor {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.view.focus_handle(cx)
    }
}

impl Render for DataEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(cx.theme().colors().editor_background)
            // Escape in a tool window goes to the editor, and the keymap has that for the whole
            // window. A table is in the editor area: there the key stays with it, and does not
            // bring a text tab to the front.
            .on_action(|_: &editor::actions::ToggleFocus, _, _| {})
            .child(self.view.clone())
    }
}

impl Item for DataEditor {
    type Event = DataEditorChanged;

    fn tab_content_text(&self, _: usize, cx: &App) -> SharedString {
        self.view.read(cx).title()
    }

    fn tab_content(&self, params: TabContentParams, _: &Window, cx: &App) -> AnyElement {
        let view = self.view.read(cx);
        let title = view.title();
        let label = if view.has_changes() {
            Label::new(format!("{title} *")).color(Color::Modified)
        } else {
            Label::new(title).color(params.text_color())
        };
        label
            .single_line()
            .size(Metrics::get(cx).bar_label_size())
            .into_any_element()
    }

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Table))
    }

    fn tab_tooltip_text(&self, cx: &App) -> Option<SharedString> {
        Some(self.view.read(cx).description(cx))
    }

    fn to_item_events(_: &Self::Event, emit: &mut dyn FnMut(ItemEvent)) {
        emit(ItemEvent::UpdateTab)
    }

    fn closes_at_tab_limit(&self) -> bool {
        !self.holds_work
    }
}

/// A table to show.
pub struct TableRequest {
    pub source: SourceId,
    pub schema: String,
    pub name: String,
    /// A table of SQLite, which has row ids unless it has a key.
    pub has_row_ids: bool,
    /// What the WHERE field gets.
    pub filter: Option<String>,
}

/// Shows a table in the tab that it has, or in a new one.
pub fn open_table(
    workspace: &mut Workspace,
    store: &Entity<DatabaseStore>,
    request: TableRequest,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Entity<ResultView> {
    let open = workspace.items_of_type::<DataEditor>(cx).find(|tab| {
        tab.read(cx)
            .view
            .read(cx)
            .shows_table(&request.source, &request.schema, &request.name, cx)
    });
    if let Some(tab) = open {
        let view = tab.read(cx).view.clone();
        workspace.activate_item(&tab, true, true, window, cx);
        if let Some(filter) = request.filter {
            view.update(cx, |view, cx| view.set_where(filter, window, cx));
        }
        return view;
    }
    let title: SharedString = request.name.clone().into();
    let session = Session::new(store, request.source, None, title.clone(), cx);
    let row_limit = DatabaseSettings::get_global(cx).row_limit;
    let view = ResultView::new(
        ResultOrigin::Table {
            schema: Some(request.schema),
            name: request.name,
            has_row_ids: request.has_row_ids,
            with_row_id: false,
        },
        title,
        session,
        store.clone(),
        row_limit,
        window,
        cx,
    );
    view.update(cx, |view, cx| match request.filter {
        Some(filter) => view.set_where(filter, window, cx),
        None => view.reload(window, cx),
    });
    let pane = workspace.active_pane().clone();
    add_tab(workspace, store, view.clone(), pane, true, window, cx);
    view
}

fn add_tab(
    workspace: &mut Workspace,
    store: &Entity<DatabaseStore>,
    view: Entity<ResultView>,
    pane: Entity<Pane>,
    takes_focus: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let weak_view = view.downgrade();
    let tab = cx.new(|cx| DataEditor::new(view, cx));
    let id: EntityId = tab.entity_id();
    store.update(cx, |store, _| store.add_editor(id, weak_view));
    workspace.add_item(
        pane,
        Box::new(tab),
        None,
        takes_focus,
        takes_focus,
        window,
        cx,
    );
}

/// Shows a result of a console below it. The first result of a run takes the place of those of
/// the run before, apart from those with changes.
pub fn show_in_editor(
    workspace: &mut Workspace,
    store: &Entity<DatabaseStore>,
    view: Entity<ResultView>,
    console_pane: Option<Entity<Pane>>,
    replaces: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let console = view.read(cx).console();
    let earlier: Vec<Entity<DataEditor>> = workspace
        .items_of_type::<DataEditor>(cx)
        .filter(|tab| tab.read(cx).view.read(cx).console() == console)
        .collect();
    let focused = window.focused(cx);
    let pane = earlier.iter().rev().find_map(|tab| workspace.pane_for(tab));
    let pane = match pane {
        Some(pane) => pane,
        None => {
            let origin = console_pane.unwrap_or_else(|| workspace.active_pane().clone());
            workspace.split_pane(origin, SplitDirection::Down, window, cx)
        }
    };
    add_tab(workspace, store, view, pane, false, window, cx);
    if replaces {
        for tab in earlier {
            if tab.read(cx).view.read(cx).has_changes() {
                continue;
            }
            if let Some(pane) = workspace.pane_for(&tab) {
                pane.update(cx, |pane, cx| {
                    pane.remove_item(tab.entity_id(), false, false, window, cx)
                });
            }
        }
    }
    // A new pane takes the focus, which stays where the user types.
    if let Some(focused) = focused {
        window.focus(&focused, cx);
    }
}
