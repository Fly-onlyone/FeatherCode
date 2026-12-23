use std::{path::Path, sync::Arc};

use file_icons::FileIcons;
use gpui::{Entity, StyledText, Subscription};
use project::{Project, ProjectPath, WorktreeId};
use ui::{Metrics, Tooltip, prelude::*};
use util::{ResultExt as _, rel_path::RelPath};
use workspace::{
    HideStatusItem, StatusItemView, Workspace,
    item::{HighlightedText, ItemEvent, ItemHandle},
};

/// The status bar item that shows where the cursor is: the project, the folders and the
/// file of the active item, then the symbols around the cursor.
pub struct NavigationBar {
    project: Entity<Project>,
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

    fn render_segment(
        &self,
        index: usize,
        segment: NavigationSegment,
        worktree_id: WorktreeId,
        revealable: bool,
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
                let project_path = ProjectPath { worktree_id, path };
                Button::new(("navigation-bar-segment", index), label.text)
                    .label_size(Metrics::get(cx).bar_label_size())
                    .color(Color::Muted)
                    .start_icon(icon)
                    .tab_index(0isize)
                    .disabled(!revealable)
                    .tooltip(Tooltip::text("Reveal in Project Panel"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.reveal_in_project_panel(&project_path, cx)
                    }))
                    .into_any_element()
            }
            SegmentKind::Symbol => div()
                .px_1()
                .text_size(Metrics::get(cx).bar_text.rems())
                .text_color(Color::Muted.color(cx))
                .child(
                    // Replacing a newline with a space keeps the highlight ranges valid.
                    StyledText::new(label.text.replace('\n', " "))
                        .with_highlights(label.highlights),
                )
                .into_any_element(),
        }
    }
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
                    .child(self.render_segment(index, segment, worktree_id, revealable, cx))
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
