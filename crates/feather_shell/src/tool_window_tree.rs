//! What the TODO and Bookmarks tool windows share: a list of files that open and close, with
//! their rows and the selection, and the parts around it.

use std::{collections::HashSet, hash::Hash, path::Path};

use editor::Editor;
use file_icons::FileIcons;
use gpui::{App, Entity, ScrollStrategy, SharedString, UniformListScrollHandle, actions};
use project::{Project, ProjectPath};
use ui::{ListItem, ListItemSpacing, Metrics, field_shape, prelude::*};

actions!(
    feather_tool_window,
    [
        /// Shows the selected row in the editor and keeps the focus in the tool window.
        PreviewSelectedEntry,
        /// Moves the focus to the filter field of the tool window.
        FocusFilter,
    ]
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Row {
    file: usize,
    item: Option<usize>,
}

pub struct FileTree<K> {
    files: Vec<(K, Vec<usize>)>,
    rows: Vec<Row>,
    selected: Option<usize>,
    collapsed: HashSet<K>,
    pub scroll_handle: UniformListScrollHandle,
}

impl<K: Clone + Eq + Hash> Default for FileTree<K> {
    fn default() -> Self {
        Self {
            files: Vec::new(),
            rows: Vec::new(),
            selected: None,
            collapsed: HashSet::new(),
            scroll_handle: UniformListScrollHandle::new(),
        }
    }
}

impl<K: Clone + Eq + Hash> FileTree<K> {
    /// Each file comes with the indices of its items that are to be shown. The selected row stays
    /// selected for as long as it is shown.
    pub fn set_files(&mut self, files: Vec<(K, Vec<usize>)>) {
        let selected = self.selected_row().map(|(key, item)| (key.clone(), item));
        self.files = files;
        self.rebuild(selected);
    }

    fn rebuild(&mut self, selected: Option<(K, Option<usize>)>) {
        self.rows.clear();
        for (file, (key, items)) in self.files.iter().enumerate() {
            self.rows.push(Row { file, item: None });
            if !self.collapsed.contains(key) {
                self.rows.extend(items.iter().map(|item| Row {
                    file,
                    item: Some(*item),
                }));
            }
        }

        let previous = self.selected;
        self.selected = selected.and_then(|(key, item)| {
            self.position(&key, item)
                .or_else(|| self.position(&key, None))
                .or_else(|| previous.map(|index| index.min(self.rows.len().saturating_sub(1))))
        });
        if self.rows.is_empty() {
            self.selected = None;
        }
    }

    fn position(&self, key: &K, item: Option<usize>) -> Option<usize> {
        self.rows.iter().position(|row| {
            row.item == item && self.files.get(row.file).is_some_and(|file| &file.0 == key)
        })
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The file of a row and, for a row below a file, which of its items it shows.
    pub fn row(&self, index: usize) -> Option<(&K, Option<usize>)> {
        let row = self.rows.get(index)?;
        let (key, _) = self.files.get(row.file)?;
        Some((key, row.item))
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub fn selected_row(&self) -> Option<(&K, Option<usize>)> {
        self.row(self.selected?)
    }

    pub fn select(&mut self, index: usize) {
        if index < self.rows.len() {
            self.selected = Some(index);
            self.scroll_handle
                .scroll_to_item(index, ScrollStrategy::Nearest);
        }
    }

    pub fn select_next(&mut self) {
        let next = match self.selected {
            Some(index) if index + 1 < self.rows.len() => index + 1,
            _ => 0,
        };
        self.select(next);
    }

    pub fn select_previous(&mut self) {
        let previous = match self.selected {
            Some(index) if index > 0 => index - 1,
            _ => self.rows.len().saturating_sub(1),
        };
        self.select(previous);
    }

    pub fn select_first(&mut self) {
        self.select(0);
    }

    pub fn select_last(&mut self) {
        self.select(self.rows.len().saturating_sub(1));
    }

    pub fn is_expanded(&self, key: &K) -> bool {
        !self.collapsed.contains(key)
    }

    pub fn toggle(&mut self, key: &K) {
        let selected = self.selected_row().map(|(key, item)| (key.clone(), item));
        if !self.collapsed.remove(key) {
            self.collapsed.insert(key.clone());
        }
        self.rebuild(selected);
    }

    /// Opens the selected file, or moves into it when it is open already.
    pub fn expand_selected(&mut self) {
        let Some((key, None)) = self.selected_row() else {
            return;
        };
        let key = key.clone();
        if self.is_expanded(&key) {
            self.select_next();
        } else {
            self.toggle(&key);
        }
    }

    /// Closes the selected file, or moves to the file of the selected row.
    pub fn collapse_selected(&mut self) {
        let Some((key, item)) = self.selected_row() else {
            return;
        };
        let key = key.clone();
        if item.is_some() {
            if let Some(index) = self.position(&key, None) {
                self.select(index);
            }
        } else if self.is_expanded(&key) {
            self.toggle(&key);
        }
    }
}

/// The name of a file and the folder it is in, as a tool window shows them.
pub fn file_label(project: &Project, path: &ProjectPath, cx: &App) -> (SharedString, SharedString) {
    let path_style = project.path_style(cx);
    let parent = path
        .path
        .parent()
        .map(|parent| parent.display(path_style).into_owned())
        .unwrap_or_default();
    let Some(worktree) = project.worktree_for_id(path.worktree_id, cx) else {
        let name = path.path.file_name().unwrap_or_default().to_string();
        return (name.into(), parent.into());
    };
    let worktree = worktree.read(cx);
    let name = path
        .path
        .file_name()
        .unwrap_or_else(|| worktree.root_name_str())
        .to_string();
    let directory = if !worktree.is_visible() {
        worktree
            .absolutize(&path.path)
            .parent()
            .map(|directory| directory.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else if !path.path.is_empty() && project.visible_worktrees(cx).count() > 1 {
        let root = worktree.root_name_str();
        if parent.is_empty() {
            root.to_string()
        } else {
            format!("{root}{}{parent}", path_style.primary_separator())
        }
    } else {
        parent
    };
    (name.into(), directory.into())
}

/// Puts a row of a tree at its depth, with the indent of a JetBrains tree. The first level stays
/// free, as a row draws its arrow to its left.
pub fn tree_row(item: ListItem, depth: usize, cx: &App) -> ListItem {
    item.indent_level(depth + 1)
        .always_show_disclosure_icon(true)
        .indent_step_size(Metrics::get(cx).tree_indent.pixels())
}

/// What a tree keeps free at its sides. A row has a part of that distance inside of itself.
pub fn tree_side_padding(cx: &App) -> Rems {
    Metrics::get(cx).tree_inset.rems() - DynamicSpacing::Base06.rems(cx)
}

/// The row of a file, above the rows of its items.
pub fn file_row(
    index: usize,
    name: SharedString,
    directory: SharedString,
    count: usize,
    expanded: bool,
    selected: bool,
    cx: &App,
) -> ListItem {
    let icon = FileIcons::get_icon(Path::new(name.as_ref()), cx)
        .map(Icon::from_path)
        .unwrap_or_else(|| Icon::new(IconName::File))
        .size(IconSize::Medium)
        .color(Color::Muted);
    tree_row(ListItem::new(("tool-window-row", index)), 0, cx)
        .aria_label(name.clone())
        .spacing(ListItemSpacing::Dense)
        .toggle_state(selected)
        .toggle(Some(expanded))
        .start_slot(icon)
        .tooltip(ui::Tooltip::text(name.clone()))
        .child(
            h_flex()
                .min_w_0()
                .gap_2()
                // A name that is too long loses its middle, so that its end stays.
                .child(
                    div()
                        .debug_selector(|| "file-row-name".into())
                        .min_w_0()
                        .child(Label::new(name).truncate_middle()),
                )
                .child(
                    Label::new(directory)
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .single_line()
                        .truncate(),
                )
                .children((count > 0).then(|| {
                    Label::new(count.to_string())
                        .size(LabelSize::Small)
                        .color(Color::Placeholder)
                })),
        )
}

/// The filter field of a tool window.
pub fn filter_field(editor: &Entity<Editor>, is_focused: bool, cx: &App) -> impl IntoElement {
    let metrics = Metrics::get(cx);
    field_shape(h_flex(), is_focused, cx)
        .flex_1()
        .min_w_0()
        .min_h(metrics.control_height.rems())
        .px(metrics.control_inset.rems())
        .gap_1p5()
        .child(
            Icon::new(IconName::MagnifyingGlass)
                .size(IconSize::Small)
                .color(Color::Muted),
        )
        .child(div().flex_1().min_w_0().child(editor.clone()))
}

/// The one sentence a tool window shows when it has no rows.
pub fn empty_state(sentence: impl Into<SharedString>) -> impl IntoElement {
    v_flex()
        .flex_1()
        .size_full()
        .p_4()
        .items_center()
        .justify_center()
        .child(
            div()
                .text_center()
                .child(Label::new(sentence).color(Color::Muted)),
        )
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;
    use settings::{SettingsStore, UiDensity};
    use ui::{ContextMenu, ToolWindowHeader};

    use super::*;

    fn shown(tree: &FileTree<&'static str>) -> Vec<(&'static str, Option<usize>)> {
        (0..tree.len())
            .filter_map(|index| tree.row(index))
            .map(|(key, item)| (*key, item))
            .collect()
    }

    #[test]
    fn the_selection_follows_its_row() {
        let mut tree = FileTree::default();
        tree.set_files(vec![("b", vec![0, 1])]);
        tree.select(2);

        tree.set_files(vec![("a", vec![0]), ("b", vec![0, 1])]);
        assert_eq!(tree.selected_row(), Some((&"b", Some(1))));

        tree.set_files(vec![("a", vec![0]), ("b", vec![0])]);
        assert_eq!(tree.selected_row(), Some((&"b", None)));

        tree.set_files(Vec::new());
        assert_eq!(tree.selected(), None);
    }

    #[test]
    fn a_collapsed_file_keeps_only_its_own_row() {
        let mut tree = FileTree::default();
        tree.set_files(vec![("a", vec![0, 1]), ("b", vec![0])]);
        tree.select(2);

        tree.collapse_selected();
        assert_eq!(tree.selected_row(), Some((&"a", None)));
        tree.collapse_selected();
        assert_eq!(shown(&tree), [("a", None), ("b", None), ("b", Some(0))]);

        tree.expand_selected();
        assert_eq!(tree.len(), 5);
        tree.expand_selected();
        assert_eq!(tree.selected_row(), Some((&"a", Some(0))));
    }

    #[test]
    fn the_selection_wraps_at_both_ends() {
        let mut tree = FileTree::default();
        tree.select_next();
        tree.select_previous();
        assert_eq!(tree.selected(), None);

        tree.set_files(vec![("a", vec![0])]);
        tree.select_previous();
        assert_eq!(tree.selected(), Some(1));
        tree.select_next();
        assert_eq!(tree.selected(), Some(0));
    }

    struct Narrow;

    impl Render for Narrow {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().w(px(200.)).child(file_row(
                0,
                "a_very_long_file_name_that_does_not_fit_into_a_narrow_window_test.rs".into(),
                "src".into(),
                1,
                true,
                false,
                cx,
            ))
        }
    }

    #[gpui::test]
    fn a_long_name_is_cut_to_the_width_of_its_row(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let (_view, cx) = cx.add_window_view(|_, _| Narrow);
        cx.run_until_parked();

        let name = cx.debug_bounds("file-row-name").expect("the name is drawn");
        assert!(name.right() <= px(200.), "{name:?}");
    }

    struct Measured {
        menu: Entity<ContextMenu>,
    }

    impl Render for Measured {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            v_flex()
                .child(
                    div().debug_selector(|| "tool-window-header".into()).child(
                        ToolWindowHeader::new("header")
                            .title("TODO")
                            .action(ToolWindowHeader::button("refresh", IconName::RotateCw)),
                    ),
                )
                .child(div().debug_selector(|| "tree-row".into()).child(file_row(
                    0,
                    "main.rs".into(),
                    "src".into(),
                    1,
                    true,
                    true,
                    cx,
                )))
                .child(
                    h_flex().child(
                        div()
                            .debug_selector(|| "dialog-button".into())
                            .child(Button::new("ok", "OK").for_dialog()),
                    ),
                )
                .child(self.menu.clone())
        }
    }

    struct LongRows;

    impl Render for LongRows {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let long = "A title that is far wider than the tool window that shows it in a row";
            let mark = |selector: &'static str| {
                div()
                    .debug_selector(move || selector.into())
                    .flex_none()
                    .w(px(40.))
                    .h(px(10.))
            };
            div()
                .debug_selector(|| "narrow".into())
                .w(px(220.))
                .child(
                    tree_row(ListItem::new("session"), 3, cx)
                        .child(
                            h_flex()
                                .min_w_0()
                                .child(Label::new(long).single_line().truncate()),
                        )
                        .end_slot(mark("time")),
                )
                .child(
                    tree_row(ListItem::new("project"), 3, cx).child(
                        h_flex()
                            .min_w_0()
                            .child(Label::new(long).single_line().truncate())
                            .child(mark("note")),
                    ),
                )
        }
    }

    #[gpui::test]
    fn what_is_at_the_right_of_a_long_row_stays_inside_it(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let (_view, cx) = cx.add_window_view(|_, _| LongRows);
        cx.run_until_parked();

        let mut bounds = |selector: &'static str| {
            cx.debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} is not drawn"))
        };
        let right = bounds("narrow").right();
        for selector in ["time", "note"] {
            let mark = bounds(selector);
            assert!(
                mark.right() <= right,
                "{selector}: {mark:?} ends after {right:?}"
            );
            assert_eq!(mark.size.width, px(40.), "{selector}");
        }
    }

    #[gpui::test]
    fn rows_headers_and_buttons_follow_the_density(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let (_view, cx) = cx.add_window_view(|window, cx| Measured {
            menu: ContextMenu::build(window, cx, |menu, _, _| {
                menu.entry("First", None, |_, _| {})
                    .entry("Second", None, |_, _| {})
            }),
        });

        for (density, row, header, button) in [
            (UiDensity::Default, 24., 41., 28.),
            (UiDensity::Compact, 22., 31., 24.),
        ] {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.theme.ui_density = Some(density);
                    // The settings of the tests have a smaller font, and all sizes follow it.
                    content.theme.ui_font_size = Some(16.0.into());
                });
            });
            cx.update(|_, cx| cx.refresh_windows());
            cx.run_until_parked();

            let mut bounds = |selector: &'static str| {
                cx.debug_bounds(selector)
                    .unwrap_or_else(|| panic!("{selector} is not drawn"))
            };
            assert_eq!(bounds("tree-row").size.height, px(row), "{density:?}");
            // The rows of the menu follow each other without a gap.
            assert_eq!(
                bounds("MENU_ITEM-Second").top() - bounds("MENU_ITEM-First").top(),
                px(row),
                "{density:?}"
            );
            assert_eq!(
                bounds("tool-window-header").size.height,
                px(header),
                "{density:?}"
            );
            let dialog_button = bounds("dialog-button").size;
            assert_eq!(dialog_button.height, px(button), "{density:?}");
            assert_eq!(dialog_button.width, px(72.), "{density:?}");
        }
    }
}
