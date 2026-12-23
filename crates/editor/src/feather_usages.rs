//! Feather: hands the results of a search for usages, or of a jump with more than one target, to
//! the Find tool window or the popup at the caret. Without a presenter they open as a tab, as
//! upstream does.

use std::{collections::HashMap, ops::Range};

use gpui::{App, Context, Entity, Global, Window};
use itertools::Itertools as _;
use language::{Buffer, Location, ToPoint as _};
use text::Point;
use workspace::Workspace;

use crate::{Editor, FindAllReferences, MultibufferSelectionMode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsagesKind {
    Usages,
    Definitions,
    Declarations,
    TypeDefinitions,
    Implementations,
    Callers,
    Callees,
}

pub struct Usages {
    pub kind: UsagesKind,
    /// The text of what was searched for, empty when it is not known.
    pub target: String,
    pub locations: Vec<Location>,
    /// Where the symbol is, for a search that can be run again.
    pub symbol: Option<(Entity<Buffer>, text::Anchor)>,
    /// Whether they are wanted at the caret and not in a tool window.
    pub at_caret: bool,
}

#[derive(Clone, Copy)]
pub struct UsagesPresenter(pub fn(Usages, &mut Workspace, &mut Window, &mut Context<Workspace>));

impl Global for UsagesPresenter {}

/// The request that a jump to a definition falls back to. On a declaration JetBrains shows the
/// usages at the caret, and goes straight to the only one.
pub(crate) fn fallback_action(cx: &App) -> FindAllReferences {
    FindAllReferences {
        always_open_multibuffer: !cx.has_global::<UsagesPresenter>(),
        ..FindAllReferences::default()
    }
}

pub(crate) fn to_locations(
    ranges: HashMap<Entity<Buffer>, Vec<Range<Point>>>,
    cx: &App,
) -> Vec<Location> {
    ranges
        .into_iter()
        .flat_map(|(buffer, ranges)| {
            let snapshot = buffer.read(cx);
            ranges
                .into_iter()
                .map(|range| Location {
                    buffer: buffer.clone(),
                    range: snapshot.anchor_before(range.start)..snapshot.anchor_after(range.end),
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Up to three of the different single-line texts at the places, as the title of a tab has them.
pub(crate) fn target_text(ranges: &HashMap<Entity<Buffer>, Vec<Range<Point>>>, cx: &App) -> String {
    ranges
        .iter()
        .flat_map(|(buffer, ranges)| {
            ranges.iter().map(|range| {
                buffer
                    .read(cx)
                    .text_for_range(range.clone())
                    .collect::<String>()
            })
        })
        .filter(|text| !text.contains('\n'))
        .unique()
        .take(3)
        .join(", ")
}

impl Editor {
    /// Opens the places as one tab of excerpts.
    pub fn open_usages_in_editor(
        workspace: &mut Workspace,
        locations: Vec<Location>,
        title: String,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        if locations.is_empty() {
            return;
        }
        let mut ranges: HashMap<Entity<Buffer>, Vec<Range<Point>>> = HashMap::default();
        for location in locations {
            let snapshot = location.buffer.read(cx).snapshot();
            let range =
                location.range.start.to_point(&snapshot)..location.range.end.to_point(&snapshot);
            ranges.entry(location.buffer).or_default().push(range);
        }
        Self::open_locations_in_multibuffer(
            workspace,
            ranges,
            title,
            false,
            false,
            MultibufferSelectionMode::First,
            window,
            cx,
        );
    }
}
