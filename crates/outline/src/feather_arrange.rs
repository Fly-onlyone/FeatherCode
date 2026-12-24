//! How the Structure popup and tool window order and filter the symbols of a file.

use std::borrow::Borrow;

use db::kvp::KeyValueStore;
use gpui::{AnyView, App, Global, WeakEntity};
use language::OutlineItem;
use util::ResultExt as _;
use workspace::Workspace;

const KEY: &str = "feather_structure_options";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StructureOptions {
    pub sort_by_name: bool,
    pub sort_by_visibility: bool,
    pub hide_fields: bool,
    /// Lists the members that the classes of the file inherit.
    pub show_inherited: bool,
}

impl Global for StructureOptions {}

/// Builds the view of the inherited members, which the Structure tool window has below the
/// symbols of the file. `feather_hierarchy` sets it, which can ask the language servers.
#[derive(Clone, Copy)]
pub struct InheritedMembersView(pub fn(WeakEntity<Workspace>, &mut App) -> AnyView);

impl Global for InheritedMembersView {}

impl StructureOptions {
    pub fn get(cx: &App) -> Self {
        if let Some(options) = cx.try_global::<Self>() {
            return *options;
        }
        let saved = KeyValueStore::global(cx)
            .read_kvp(KEY)
            .log_err()
            .flatten()
            .unwrap_or_default();
        let has = |name: &str| saved.split(',').any(|part| part == name);
        Self {
            sort_by_name: has("name"),
            sort_by_visibility: has("visibility"),
            hide_fields: has("hide_fields"),
            show_inherited: has("inherited"),
        }
    }

    pub fn set(self, cx: &mut App) {
        cx.set_global(self);
        let saved = [
            (self.sort_by_name, "name"),
            (self.sort_by_visibility, "visibility"),
            (self.hide_fields, "hide_fields"),
            (self.show_inherited, "inherited"),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect::<Vec<_>>()
        .join(",");
        let store = KeyValueStore::global(cx);
        db::write_and_log(cx, move || async move {
            store.write_kvp(KEY.to_string(), saved).await
        });
    }
}

/// Public first. The protocol of the language servers has no field for the visibility, so it is
/// read off the declaration: what a server says a symbol covers, up to its name, has the
/// modifiers, also those on lines of their own.
fn visibility_rank(declaration: &str) -> u8 {
    declaration
        .lines()
        .map(str::trim_start)
        .filter(|line| {
            !["//", "/*", "*", "#"]
                .iter()
                .any(|comment| line.starts_with(comment))
        })
        .flat_map(str::split_whitespace)
        .find_map(|word| match word {
            "pub" | "public" | "export" => Some(0),
            word if word.starts_with("pub(") => Some(1),
            "internal" => Some(1),
            "protected" => Some(2),
            "private" => Some(4),
            _ => None,
        })
        .unwrap_or(3)
}

/// Whether a symbol that holds nothing reads as a field: no parameters and no word that declares
/// something else.
fn is_field(text: &str) -> bool {
    const DECLARING: &[&str] = &[
        "fn",
        "struct",
        "enum",
        "trait",
        "impl",
        "mod",
        "type",
        "class",
        "interface",
        "def",
        "function",
        "namespace",
        "macro_rules!",
    ];
    !text.contains('(')
        && !text
            .split_whitespace()
            .any(|word| DECLARING.contains(&word))
}

fn name_of<U>(item: &OutlineItem<U>) -> String {
    let name = item
        .name_ranges
        .iter()
        .filter_map(|range| item.text.get(range.clone()))
        .collect::<String>();
    if name.is_empty() {
        item.text.to_lowercase()
    } else {
        name.to_lowercase()
    }
}

/// Orders the symbols among their siblings and drops the fields that are not wanted. Every symbol
/// stays right behind the one it belongs to, which the depths rely on.
///
/// `declaration` is the text of a symbol from its start to its name, where the caller has it.
pub fn arrange<T, U>(
    items: Vec<T>,
    options: StructureOptions,
    declaration: impl Fn(&OutlineItem<U>) -> Option<String>,
) -> Vec<T>
where
    T: Borrow<OutlineItem<U>>,
{
    let unchanged = StructureOptions {
        show_inherited: options.show_inherited,
        ..Default::default()
    };
    if options == unchanged {
        return items;
    }
    let mut order = Vec::with_capacity(items.len());
    arrange_level(&items, 0, items.len(), options, &declaration, &mut order);
    let mut items = items.into_iter().map(Some).collect::<Vec<_>>();
    order
        .into_iter()
        .filter_map(|index| items.get_mut(index)?.take())
        .collect()
}

fn arrange_level<T, U>(
    items: &[T],
    start: usize,
    end: usize,
    options: StructureOptions,
    declaration: &dyn Fn(&OutlineItem<U>) -> Option<String>,
    order: &mut Vec<usize>,
) where
    T: Borrow<OutlineItem<U>>,
{
    let depth = |index: usize| items.get(index).map(|item| item.borrow().depth);
    let mut blocks = Vec::new();
    let mut first = start;
    while first < end {
        let mut behind = first + 1;
        while behind < end && depth(behind) > depth(first) {
            behind += 1;
        }
        let Some(item) = items.get(first).map(Borrow::borrow) else {
            break;
        };
        let hidden = options.hide_fields && behind == first + 1 && is_field(&item.text);
        if !hidden {
            let visibility = if options.sort_by_visibility {
                match declaration(item).filter(|text| !text.trim().is_empty()) {
                    Some(text) => visibility_rank(&text),
                    None => visibility_rank(&item.text),
                }
            } else {
                0
            };
            let name = if options.sort_by_name {
                name_of(item)
            } else {
                String::new()
            };
            blocks.push((visibility, name, first, behind));
        }
        first = behind;
    }
    // Stable, so what compares equal keeps the order of the file.
    blocks.sort_by(|left, right| (left.0, &left.1).cmp(&(right.0, &right.1)));
    for (_, _, first, behind) in blocks {
        order.push(first);
        arrange_level(items, first + 1, behind, options, declaration, order);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(depth: usize, text: &str) -> OutlineItem<usize> {
        // A parser marks the name of a function, which is what it is sorted by.
        let name_ranges = text
            .find('(')
            .and_then(|end| Some(text[..end].rfind(' ')? + 1..end))
            .into_iter()
            .collect();
        OutlineItem {
            depth,
            range: 0..0,
            selection_range: 0..0,
            source_range_for_text: 0..0,
            text: text.to_string().into(),
            highlight_ranges: Vec::new(),
            name_ranges,
            body_range: None,
            annotation_range: None,
        }
    }

    fn texts(items: Vec<OutlineItem<usize>>) -> Vec<String> {
        items
            .into_iter()
            .map(|item| item.text.to_string())
            .collect()
    }

    fn file() -> Vec<OutlineItem<usize>> {
        vec![
            item(0, "struct B"),
            item(1, "value"),
            item(0, "impl B"),
            item(1, "fn second()"),
            item(1, "pub fn first()"),
        ]
    }

    #[test]
    fn test_members_stay_with_their_owner_when_sorted() {
        let by_name = StructureOptions {
            sort_by_name: true,
            ..Default::default()
        };
        assert_eq!(
            texts(arrange(file(), by_name, |_| None)),
            [
                "impl B",
                "pub fn first()",
                "fn second()",
                "struct B",
                "value"
            ]
        );
    }

    #[test]
    fn test_visibility_and_fields() {
        let options = StructureOptions {
            sort_by_visibility: true,
            hide_fields: true,
            ..Default::default()
        };
        assert_eq!(
            texts(arrange(file(), options, |_| None)),
            ["struct B", "impl B", "pub fn first()", "fn second()"]
        );
    }

    #[test]
    fn test_visibility_is_read_from_the_declaration() {
        let options = StructureOptions {
            sort_by_visibility: true,
            ..Default::default()
        };
        let items = vec![item(0, "void hidden()"), item(0, "void shown()")];
        // The modifiers are on lines of their own, behind annotations and comments.
        let declaration = |item: &OutlineItem<usize>| {
            Some(if item.text.contains("shown") {
                "// private once\n@Override\npublic\n".to_string()
            } else {
                "private\n".to_string()
            })
        };
        assert_eq!(
            texts(arrange(items, options, declaration)),
            ["void shown()", "void hidden()"]
        );
    }
}
