use std::{path::Path, sync::Arc};

use editor::{Editor, SelectionEffects, scroll::Autoscroll};
use file_icons::FileIcons;
use gpui::{Anchor, Entity, Focusable as _, Subscription, TaskExt as _, WeakEntity};
use project::{Project, ProjectPath, WorktreeId};
use ui::{ContextMenu, Metrics, PopoverMenu, PopoverMenuHandle, Tooltip, prelude::*};
use util::{ResultExt as _, rel_path::RelPath};
use workspace::{
    HideStatusItem, StatusItemView, Workspace,
    item::{HighlightedText, ItemEvent, ItemHandle},
};

/// A popup lists no more entries than this, so that opening one stays quick.
const POPUP_LIMIT: usize = 300;

/// The status bar item that shows where the cursor is: the project, the folders and the
/// file of the active item, then the symbols around the cursor.
pub struct NavigationBar {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    /// The popup that the keyboard opens: the folder of the file.
    folder_popup: PopoverMenuHandle<ContextMenu>,
    active_item: Option<Box<dyn ItemHandle>>,
    _active_item_events: Option<Subscription>,
    _project_events: Subscription,
}

struct NavigationSegment {
    label: HighlightedText,
    kind: SegmentKind,
}

#[derive(Clone, Debug, PartialEq)]
enum SegmentKind {
    /// The worktree's root, or a folder or file inside it.
    Entry {
        path: Arc<RelPath>,
        is_file: bool,
    },
    Symbol,
}

/// `relative_path` is `None` when no file is open. An empty path means that the worktree's
/// root is itself the open file.
fn navigation_segments(
    worktree_name: SharedString,
    relative_path: Option<&RelPath>,
    symbols: Vec<HighlightedText>,
) -> Vec<NavigationSegment> {
    let file_depth = relative_path.map(|path| path.components().count());
    let mut paths = relative_path
        .unwrap_or(RelPath::empty())
        .ancestors()
        .collect::<Vec<_>>();
    paths.reverse();

    let entries = paths
        .into_iter()
        .enumerate()
        .map(|(depth, path)| NavigationSegment {
            label: HighlightedText {
                text: path
                    .file_name()
                    .map_or_else(|| worktree_name.clone(), SharedString::from),
                highlights: Vec::new(),
            },
            kind: SegmentKind::Entry {
                path: path.into_arc(),
                is_file: file_depth == Some(depth),
            },
        });
    let symbols = symbols.into_iter().map(|label| NavigationSegment {
        label,
        kind: SegmentKind::Symbol,
    });
    entries.chain(symbols).collect()
}

impl NavigationBar {
    pub fn new(workspace: &Workspace, cx: &mut Context<Self>) -> Self {
        let project = workspace.project().clone();
        let project_events = cx.subscribe(&project, |_, _, event, cx| {
            if matches!(
                event,
                project::Event::WorktreeAdded(_)
                    | project::Event::WorktreeRemoved(_)
                    | project::Event::WorktreeOrderChanged
            ) {
                cx.notify();
            }
        });
        Self {
            project,
            workspace: workspace.weak_handle(),
            folder_popup: Default::default(),
            active_item: None,
            _active_item_events: None,
            _project_events: project_events,
        }
    }

    fn reveal_in_project_panel(&mut self, project_path: &ProjectPath, cx: &mut Context<Self>) {
        self.project.update(cx, |project, cx| {
            let entry_id = project
                .entry_for_path(project_path, cx)
                .map(|entry| entry.id);
            if let Some(entry_id) = entry_id {
                cx.emit(project::Event::RevealInProjectPanel(entry_id));
            }
        });
    }

    /// Opens the popup of the folder that holds the file of the active tab.
    pub(crate) fn open_folder_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.folder_popup.show(window, cx);
    }

    fn render_segment(
        &self,
        index: usize,
        segment: NavigationSegment,
        worktree_id: WorktreeId,
        revealable: bool,
        opens_by_key: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let NavigationSegment { label, kind } = segment;
        match kind {
            SegmentKind::Entry { path, is_file } => {
                let icon = is_file
                    .then(|| FileIcons::get_icon(Path::new(label.text.as_str()), cx))
                    .flatten()
                    .map(|icon_path| {
                        Icon::from_path(icon_path)
                            .size(IconSize::Small)
                            .color(Color::Muted)
                    });
                let button = Button::new(("navigation-bar-segment", index), label.text)
                    .label_size(Metrics::get(cx).bar_label_size())
                    .color(Color::Muted)
                    .start_icon(icon)
                    .tab_index(0isize)
                    .disabled(!revealable);
                let project = self.project.clone();
                let workspace = self.workspace.clone();
                let editor = self.active_editor(cx);
                let reveal = cx.weak_entity();
                PopoverMenu::new(("navigation-bar-popup", index))
                    .when(opens_by_key, |this| {
                        this.with_handle(self.folder_popup.clone())
                    })
                    .trigger_with_tooltip(
                        button,
                        Tooltip::text(if is_file { "Members" } else { "Files" }),
                    )
                    .anchor(Anchor::BottomLeft)
                    .attach(Anchor::TopLeft)
                    .menu(move |window, cx| {
                        let project = project.clone();
                        let workspace = workspace.clone();
                        let editor = editor.clone();
                        let reveal = reveal.clone();
                        let path = path.clone();
                        Some(ContextMenu::build(window, cx, move |menu, _, cx| {
                            let project_path = ProjectPath {
                                worktree_id,
                                path: path.clone(),
                            };
                            let menu = menu
                                .entry("Reveal in Project Panel", None, move |_, cx| {
                                    reveal
                                        .update(cx, |this, cx| {
                                            this.reveal_in_project_panel(&project_path, cx)
                                        })
                                        .log_err();
                                })
                                .separator();
                            match (is_file, editor) {
                                (true, Some(editor)) => members_menu(menu, &editor, cx),
                                (true, None) => menu,
                                (false, _) => {
                                    folder_menu(menu, &project, &workspace, worktree_id, &path, cx)
                                }
                            }
                        }))
                    })
                    .into_any_element()
            }
            SegmentKind::Symbol => {
                let editor = self.active_editor(cx);
                let button = Button::new(
                    ("navigation-bar-symbol", index),
                    label.text.replace('\n', " "),
                )
                .label_size(Metrics::get(cx).bar_label_size())
                .color(Color::Muted)
                .tab_index(0isize)
                .disabled(editor.is_none());
                PopoverMenu::new(("navigation-bar-members", index))
                    .trigger_with_tooltip(button, Tooltip::text("Members"))
                    .anchor(Anchor::BottomLeft)
                    .attach(Anchor::TopLeft)
                    .menu(move |window, cx| {
                        let editor = editor.clone()?;
                        Some(ContextMenu::build(window, cx, move |menu, _, cx| {
                            members_menu(menu, &editor, cx)
                        }))
                    })
                    .into_any_element()
            }
        }
    }

    fn active_editor(&self, cx: &App) -> Option<Entity<Editor>> {
        self.active_item
            .as_ref()
            .and_then(|item| item.act_as::<Editor>(cx))
    }
}

/// The files and folders of a folder, folders first. A folder opens as a popup of its own.
fn folder_menu(
    mut menu: ContextMenu,
    project: &Entity<Project>,
    workspace: &WeakEntity<Workspace>,
    worktree_id: WorktreeId,
    folder: &RelPath,
    cx: &App,
) -> ContextMenu {
    let Some(worktree) = project.read(cx).worktree_for_id(worktree_id, cx) else {
        return menu;
    };
    let mut entries: Vec<_> = worktree
        .read(cx)
        .child_entries(folder)
        .filter(|entry| !entry.is_ignored)
        .filter_map(|entry| {
            let name = entry.path.file_name()?.to_string();
            Some((entry.is_dir(), name, entry.path.clone()))
        })
        .collect();
    entries.sort_by_key(|(is_dir, name, _)| (!is_dir, name.to_lowercase()));
    for (is_dir, name, path) in entries.into_iter().take(POPUP_LIMIT) {
        let workspace = workspace.clone();
        if is_dir {
            let project = project.clone();
            menu = menu.submenu(name, move |menu, _, cx| {
                folder_menu(menu, &project, &workspace, worktree_id, &path, cx)
            });
        } else {
            menu = menu.entry(name, None, move |window, cx| {
                let project_path = ProjectPath {
                    worktree_id,
                    path: path.clone(),
                };
                workspace
                    .update(cx, |workspace, cx| {
                        workspace
                            .open_path(project_path, None, true, window, cx)
                            .detach_and_log_err(cx);
                    })
                    .log_err();
            });
        }
    }
    menu
}

/// The symbols of the file in the editor, indented by their depth.
fn members_menu(mut menu: ContextMenu, editor: &Entity<Editor>, cx: &App) -> ContextMenu {
    let outline = editor.read(cx).buffer().read(cx).snapshot(cx).outline(None);
    let items = outline.map(|outline| outline.items).unwrap_or_default();
    if items.is_empty() {
        return menu.label("No members");
    }
    for item in items.into_iter().take(POPUP_LIMIT) {
        let label = format!("{}{}", "    ".repeat(item.depth), item.text);
        let editor = editor.clone();
        let start = item.selection_range.start;
        menu = menu.entry(label, None, move |window, cx| {
            editor.update(cx, |editor, cx| {
                editor.change_selections(
                    SelectionEffects::scroll(Autoscroll::center()).unfold(),
                    window,
                    cx,
                    |selections| selections.select_anchor_ranges([start..start]),
                );
                window.focus(&editor.focus_handle(cx), cx);
            });
        });
    }
    menu
}

impl Render for NavigationBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let project = self.project.read(cx);
        let project_path = self
            .active_item
            .as_ref()
            .and_then(|item| item.project_path(cx));
        let worktree = match &project_path {
            Some(project_path) => project.worktree_for_id(project_path.worktree_id, cx),
            None => project.visible_worktrees(cx).next(),
        };
        let Some(worktree) = worktree else {
            return div();
        };

        // An editor's first breadcrumb is the file's path, which the bar builds itself.
        let symbols = project_path
            .as_ref()
            .and(self.active_item.as_ref())
            .and_then(|item| item.breadcrumbs(cx))
            .map(|(breadcrumbs, _)| breadcrumbs.into_iter().skip(1).collect::<Vec<_>>())
            .unwrap_or_default();

        let worktree = worktree.read(cx);
        let worktree_id = worktree.id();
        let revealable = worktree.is_visible();
        let segments = navigation_segments(
            SharedString::from(worktree.root_name_str()),
            project_path
                .as_ref()
                .map(|project_path| project_path.path.as_ref()),
            symbols,
        );

        // The last folder before the file, which is the root when the file lies in it.
        let folder_index = segments
            .iter()
            .rposition(|segment| matches!(segment.kind, SegmentKind::Entry { is_file: false, .. }))
            .unwrap_or(0);

        h_flex()
            .min_w_0()
            .overflow_x_hidden()
            .whitespace_nowrap()
            .children(segments.into_iter().enumerate().map(|(index, segment)| {
                h_flex()
                    .flex_shrink_0()
                    .when(index > 0, |this| {
                        this.child(
                            Icon::new(IconName::ChevronRight)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                    })
                    .child(self.render_segment(
                        index,
                        segment,
                        worktree_id,
                        revealable,
                        index == folder_index,
                        cx,
                    ))
            }))
    }
}

impl StatusItemView for NavigationBar {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_item = active_pane_item.map(|item| item.boxed_clone());
        self._active_item_events = active_pane_item.map(|item| {
            let this = cx.entity().downgrade();
            item.subscribe_to_item_events(
                window,
                cx,
                Box::new(move |event, _, cx| {
                    if let ItemEvent::UpdateBreadcrumbs = event {
                        this.update(cx, |_, cx| cx.notify()).log_err();
                    }
                }),
            )
        });
        cx.notify();
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::{cell::RefCell, rc::Rc};
    use util::path;

    fn entry(path: &str, is_file: bool) -> SegmentKind {
        SegmentKind::Entry {
            path: RelPath::from_unix_str(path).unwrap().into_arc(),
            is_file,
        }
    }

    fn symbol(text: &str) -> HighlightedText {
        HighlightedText {
            text: SharedString::from(text),
            highlights: Vec::new(),
        }
    }

    fn summarize(segments: Vec<NavigationSegment>) -> Vec<(String, SegmentKind)> {
        segments
            .into_iter()
            .map(|segment| (segment.label.text.to_string(), segment.kind))
            .collect()
    }

    fn nested_file_entries() -> Vec<(String, SegmentKind)> {
        vec![
            ("feather".to_string(), entry("", false)),
            ("crates".to_string(), entry("crates", false)),
            ("workspace".to_string(), entry("crates/workspace", false)),
            ("src".to_string(), entry("crates/workspace/src", false)),
            (
                "dock.rs".to_string(),
                entry("crates/workspace/src/dock.rs", true),
            ),
        ]
    }

    #[gpui::test]
    fn test_segments_of_a_nested_file(_cx: &mut TestAppContext) {
        let path = RelPath::from_unix_str("crates/workspace/src/dock.rs").unwrap();

        let segments = navigation_segments("feather".into(), Some(path), Vec::new());

        assert_eq!(summarize(segments), nested_file_entries());
    }

    #[gpui::test]
    fn test_segments_of_a_nested_file_with_symbols(_cx: &mut TestAppContext) {
        let path = RelPath::from_unix_str("crates/workspace/src/dock.rs").unwrap();

        let segments = navigation_segments(
            "feather".into(),
            Some(path),
            vec![symbol("impl Dock"), symbol("fn panels")],
        );

        let mut expected = nested_file_entries();
        expected.push(("impl Dock".to_string(), SegmentKind::Symbol));
        expected.push(("fn panels".to_string(), SegmentKind::Symbol));
        assert_eq!(summarize(segments), expected);
    }

    #[gpui::test]
    fn test_segments_without_a_folder_below_the_root(_cx: &mut TestAppContext) {
        let no_file = navigation_segments("feather".into(), None, Vec::new());
        assert_eq!(
            summarize(no_file),
            vec![("feather".to_string(), entry("", false))]
        );

        let file_as_root = navigation_segments("notes.md".into(), Some(RelPath::empty()), vec![]);
        assert_eq!(
            summarize(file_as_root),
            vec![("notes.md".to_string(), entry("", true))]
        );
    }

    #[gpui::test]
    async fn test_reveal_asks_the_project_panel_for_the_entry(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let fs = fs::FakeFs::new(cx.executor());
        fs.insert_file(path!("/notes.md"), Vec::new()).await;
        let project = Project::test(fs, [Path::new(path!("/notes.md"))], cx).await;
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        let navigation_bar = workspace.update(cx, |workspace, cx| {
            cx.new(|cx| NavigationBar::new(workspace, cx))
        });
        let revealed = Rc::new(RefCell::new(Vec::new()));
        let _subscription = cx.update(|_, cx| {
            let revealed = revealed.clone();
            cx.subscribe(&project, move |_, event, _| {
                if let project::Event::RevealInProjectPanel(entry_id) = event {
                    revealed.borrow_mut().push(*entry_id);
                }
            })
        });
        let (project_path, entry_id) = project.read_with(cx, |project, cx| {
            let worktree = project.visible_worktrees(cx).next().unwrap();
            let worktree = worktree.read(cx);
            let project_path = ProjectPath {
                worktree_id: worktree.id(),
                path: RelPath::empty().into_arc(),
            };
            (project_path, worktree.root_entry().unwrap().id)
        });

        navigation_bar.update(cx, |navigation_bar, cx| {
            navigation_bar.reveal_in_project_panel(&project_path, cx)
        });

        assert_eq!(*revealed.borrow(), vec![entry_id]);
    }
}
