//! Code Vision: a line above each declaration that says how often it is used and who changed it
//! last. A click on the first opens the usages, one on the second the annotation.

use std::{ops::Range, sync::Arc, time::Duration};

use collections::{HashMap, HashSet};
use editor::{
    Addon, Anchor as MultiBufferAnchor, DisplayPoint, Editor, EditorEvent,
    actions::FindAllReferences,
    display_map::{
        BlockContext, BlockPlacement, BlockProperties, BlockStyle, CustomBlockId, DisplayRow,
        RenderBlock,
    },
};
use git::blame::BlameEntry;
use gpui::{
    Action as _, App, AppContext as _, ClickEvent, Context, Entity, Focusable as _, MouseButton,
    Subscription, Task, WeakEntity, Window,
};
use language::{
    Anchor, Bias, Buffer, BufferSnapshot, Point, SymbolKind, ToOffset as _, ToPoint as _,
};
use project::{DocumentSymbol, Project, trusted_worktrees::TrustedWorktrees};
use settings::{RegisterSetting, Settings, SettingsStore};
use ui::prelude::*;
use util::ResultExt as _;

/// How long after the last change the declarations are looked for again.
const REFRESH_DELAY: Duration = Duration::from_millis(750);
/// How long after the view stops moving the declarations on screen are counted.
const VISIBLE_DELAY: Duration = Duration::from_millis(250);
const MAXIMUM_DECLARATIONS: usize = 400;
/// The lines of a view that has not been drawn yet.
const UNKNOWN_VIEW_LINES: f64 = 60.;

#[derive(Clone, Copy, Debug, PartialEq, Eq, RegisterSetting)]
pub struct CodeVisionSettings {
    pub usages: bool,
    pub author: bool,
}

impl Settings for CodeVisionSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let content = content.code_vision.clone().unwrap_or_default();
        Self {
            usages: content.usages.unwrap_or(true),
            author: content.author.unwrap_or(true),
        }
    }
}

// The addon keeps the entity alive; only tests read it back.
struct CodeVisionAddon(#[cfg_attr(not(test), expect(dead_code))] Entity<CodeVision>);

impl Addon for CodeVisionAddon {
    fn to_any(&self) -> &dyn std::any::Any {
        self
    }
}

struct Declaration {
    /// The name and which of the declarations of that name it is, which stays while typing.
    key: SharedString,
    /// Where the line above goes: the first line of the declaration after its comments.
    line: Anchor,
    name: Anchor,
    end: Anchor,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Summary {
    usages: Option<usize>,
    author: Option<SharedString>,
}

struct Shown {
    block: CustomBlockId,
    line: Anchor,
    name: Anchor,
    summary: Summary,
}

/// What the declarations on screen still lack.
struct Work {
    blame: Option<(
        clock::Global,
        Task<anyhow::Result<Option<git::blame::Blame>>>,
    )>,
    uncounted: Vec<(SharedString, Anchor)>,
}

pub(crate) struct CodeVision {
    editor: WeakEntity<Editor>,
    buffer: Entity<Buffer>,
    project: Entity<Project>,
    settings: CodeVisionSettings,
    declarations: Vec<Declaration>,
    shown: HashMap<SharedString, Shown>,
    /// The declarations whose usages are of the current text.
    counted: HashSet<SharedString>,
    blame: Option<(clock::Global, Arc<[BlameEntry]>)>,
    /// Whether a language server named the declarations, so that their usages can be asked for.
    counts_usages: bool,
    names_authors: bool,
    refresh_task: Task<()>,
    visible_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// Gives the editor of a file its lines above the declarations.
pub(crate) fn attach(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    if !editor.mode().is_full() {
        return;
    }
    let Some(project) = editor.project().cloned() else {
        return;
    };
    let Some(buffer) = editor.buffer().read(cx).as_singleton() else {
        return;
    };
    if buffer.read(cx).file().is_none() {
        return;
    }
    let editor_entity = cx.entity();
    let vision = cx.new(|cx| CodeVision::new(editor_entity, buffer, project, window, cx));
    editor.register_addon(CodeVisionAddon(vision));
}

#[cfg(test)]
pub(crate) fn usages_in(editor: &Editor, cx: &App) -> Vec<Option<usize>> {
    editor
        .addon::<CodeVisionAddon>()
        .map(|addon| {
            let vision = addon.0.read(cx);
            vision
                .shown
                .values()
                .map(|shown| shown.summary.usages)
                .collect()
        })
        .unwrap_or_default()
}

fn is_trusted(project: &Entity<Project>, buffer: &Entity<Buffer>, cx: &mut App) -> bool {
    let Some(trusted) = TrustedWorktrees::try_get_global(cx) else {
        return true;
    };
    let Some(worktree_id) = buffer.read(cx).file().map(|file| file.worktree_id(cx)) else {
        return false;
    };
    let worktree_store = project.read(cx).worktree_store();
    trusted.update(cx, |trusted, cx| {
        trusted.can_trust(&worktree_store, worktree_id, cx)
    })
}

fn declares_something(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Class
            | SymbolKind::Method
            | SymbolKind::Constructor
            | SymbolKind::Function
            | SymbolKind::Struct
            | SymbolKind::Enum
            | SymbolKind::Interface
    )
}

/// A declaration as found, before its place in the file is settled.
struct Found {
    name: String,
    position: Anchor,
    end: Anchor,
}

/// A server also lists functions that have no name, such as the callback of a call, and names them
/// after where they stand: "items.reduce() callback", "<function>". Nothing can use one by name.
fn is_anonymous(symbol: &DocumentSymbol, snapshot: &BufferSnapshot) -> bool {
    if symbol.name.starts_with('<') || symbol.name.ends_with(" callback") {
        return true;
    }
    // TypeScript calls an `export default function () {}` "default" and names the whole of it.
    symbol.name == "default" && {
        let start = snapshot.clip_point_utf16(symbol.selection_range.start, Bias::Left);
        let end = snapshot.clip_point_utf16(symbol.selection_range.end, Bias::Left);
        snapshot.text_for_range(start..end).collect::<String>() != "default"
    }
}

fn from_symbols(symbols: &[DocumentSymbol], snapshot: &BufferSnapshot, found: &mut Vec<Found>) {
    for symbol in symbols {
        if declares_something(symbol.kind) && !is_anonymous(symbol, snapshot) {
            let name = snapshot.clip_point_utf16(symbol.selection_range.start, Bias::Left);
            let end = snapshot.clip_point_utf16(symbol.range.end, Bias::Left);
            found.push(Found {
                name: symbol.name.clone(),
                position: snapshot.anchor_after(name),
                end: snapshot.anchor_before(end),
            });
        }
        from_symbols(&symbol.children, snapshot, found);
    }
}

/// Without a server the syntax tree tells the declarations, for their authors. An outline also
/// lists the keys of a data file, so only the items that read like declarations count.
fn from_outline(snapshot: &BufferSnapshot) -> Vec<Found> {
    const WORDS: &[&str] = &[
        "fn",
        "def",
        "class",
        "struct",
        "enum",
        "trait",
        "interface",
        "function",
        "func",
    ];
    snapshot
        .outline(None)
        .items
        .into_iter()
        .filter(|item| {
            item.text
                .split_whitespace()
                .any(|word| WORDS.contains(&word))
        })
        .map(|item| Found {
            name: item.text.to_string(),
            position: item.selection_range.start,
            end: item.range.end,
        })
        .collect()
}

/// The first line of the declaration at `row`, with its attributes.
fn first_line(snapshot: &BufferSnapshot, mut row: u32) -> u32 {
    while let Some(above) = row.checked_sub(1) {
        let start = Point::new(above, 0);
        let end = Point::new(above, snapshot.line_len(above));
        let text = snapshot.text_for_range(start..end).collect::<String>();
        let text = text.trim_start();
        if !text.starts_with("#[") && !text.starts_with('@') {
            break;
        }
        row = above;
    }
    row
}

fn declarations(found: Vec<Found>, snapshot: &BufferSnapshot) -> Vec<Declaration> {
    let mut names = HashMap::default();
    let mut rows = HashSet::default();
    found
        .into_iter()
        .filter_map(|found| {
            let row = first_line(snapshot, found.position.to_point(snapshot).row);
            // One line above a row, also when the row declares several things.
            if !rows.insert(row) {
                return None;
            }
            let ordinal = names.entry(found.name.clone()).or_insert(0usize);
            *ordinal += 1;
            let indent = snapshot.indent_size_for_line(row).len;
            Some(Declaration {
                key: format!("{}#{ordinal}", found.name).into(),
                line: snapshot.anchor_after(Point::new(row, indent)),
                name: found.position,
                end: found.end,
            })
        })
        .take(MAXIMUM_DECLARATIONS)
        .collect()
}

fn usages_text(usages: usize) -> String {
    match usages {
        0 => "no usages".to_string(),
        1 => "1 usage".to_string(),
        usages => format!("{usages} usages"),
    }
}

/// Who changed the rows last. A change that is not committed is the user's own.
fn last_author(entries: &[BlameEntry], rows: Range<u32>) -> Option<SharedString> {
    let latest = entries
        .iter()
        .filter(|entry| entry.range.start < rows.end && entry.range.end > rows.start)
        .max_by_key(|entry| (entry.sha.is_zero(), entry.author_time))?;
    if latest.sha.is_zero() {
        return Some("You".into());
    }
    latest.author.clone().map(SharedString::from)
}

fn renderer(summary: Summary, name: MultiBufferAnchor, editor: WeakEntity<Editor>) -> RenderBlock {
    Arc::new(move |cx: &mut BlockContext| {
        let font_size = cx
            .editor_style
            .text
            .font_size
            .to_pixels(cx.window.rem_size())
            * 0.85;
        let colors = cx.app.theme().colors();
        let (color, hover_color) = (colors.text_muted, colors.text);
        let part = |id: &'static str, text: SharedString| {
            div()
                .id(id)
                .debug_selector(|| id.into())
                .text_size(font_size)
                .text_color(color)
                .cursor_pointer()
                .hover(move |style| style.text_color(hover_color))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(text)
        };
        h_flex()
            .id(cx.block_id)
            // A spacer block starts where the text does, and the anchor is counted from the left
            // edge of the gutter.
            .pl(cx.anchor_x - cx.margins.gutter.full_width())
            .h_full()
            .gap_3()
            .when_some(summary.usages, |line, usages| {
                let editor = editor.clone();
                line.child(
                    part("code_vision_usages", usages_text(usages).into()).on_click(
                        move |_: &ClickEvent, window, cx| {
                            editor
                                .update(cx, |editor, cx| show_usages(editor, name, window, cx))
                                .log_err();
                        },
                    ),
                )
            })
            .when_some(summary.author.clone(), |line, author| {
                let editor = editor.clone();
                line.child(part("code_vision_author", author).on_click(
                    move |_: &ClickEvent, window, cx| {
                        editor
                            .update(cx, |editor, cx| {
                                if !editor.show_git_blame_gutter() {
                                    editor.toggle_git_blame(&git::Blame, window, cx);
                                }
                            })
                            .log_err();
                    },
                ))
            })
            .into_any_element()
    })
}

fn show_usages(
    editor: &mut Editor,
    name: MultiBufferAnchor,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    window.focus(&editor.focus_handle(cx), cx);
    editor.change_selections(Default::default(), window, cx, |selections| {
        selections.select_ranges([name..name])
    });
    // At the caret, which the package of the usages popup shows as one.
    let action = FindAllReferences {
        always_open_multibuffer: false,
        ..FindAllReferences::default()
    };
    window.dispatch_action(action.boxed_clone(), cx);
}

impl CodeVision {
    fn new(
        editor: Entity<Editor>,
        buffer: Entity<Buffer>,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.subscribe_in(&editor, window, |this, _, event, window, cx| match event {
                EditorEvent::BufferEdited | EditorEvent::Reparsed(_) | EditorEvent::Saved => {
                    this.refresh(window, cx)
                }
                EditorEvent::ScrollPositionChanged { .. } => this.fill_visible(window, cx),
                EditorEvent::FocusedIn => {
                    // Other files may have changed how often something is used.
                    this.counted.clear();
                    this.fill_visible(window, cx);
                }
                _ => {}
            }),
            cx.subscribe_in(&project, window, |this, _, event, window, cx| {
                if matches!(
                    event,
                    project::Event::LanguageServerBufferRegistered { .. }
                        | project::Event::DiskBasedDiagnosticsFinished { .. }
                        | project::Event::RefreshDocumentSymbols { .. }
                ) {
                    this.refresh(window, cx);
                }
            }),
            cx.observe_global_in::<SettingsStore>(window, |this, window, cx| {
                let settings = *CodeVisionSettings::get_global(cx);
                if this.settings != settings {
                    this.apply_settings(settings, window, cx);
                }
            }),
        ];
        let mut this = Self {
            editor: editor.downgrade(),
            buffer,
            project,
            settings: *CodeVisionSettings::get_global(cx),
            declarations: Vec::new(),
            shown: HashMap::default(),
            counted: HashSet::default(),
            blame: None,
            counts_usages: false,
            names_authors: false,
            refresh_task: Task::ready(()),
            visible_task: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.refresh(window, cx);
        this
    }

    /// A part that was switched off is neither asked for any longer nor left on screen.
    fn apply_settings(
        &mut self,
        settings: CodeVisionSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings = settings;
        self.visible_task = Task::ready(());
        if !settings.usages {
            self.counts_usages = false;
            self.counted.clear();
        }
        if !settings.author {
            self.names_authors = false;
            self.blame = None;
        }
        let keys = self.shown.keys().cloned().collect::<Vec<_>>();
        for key in keys {
            self.show(
                &key,
                |summary| {
                    if !settings.usages {
                        summary.usages = None;
                    }
                    if !settings.author {
                        summary.author = None;
                    }
                },
                cx,
            );
        }
        self.refresh(window, cx);
    }

    /// Asks for the declarations once the text has rested.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(REFRESH_DELAY).await;
            let Ok(request) = this.update(cx, |this, cx| {
                if !this.settings.usages && !this.settings.author {
                    return Task::ready(Ok(Vec::new()));
                }
                let buffer = this.buffer.clone();
                this.project
                    .update(cx, |project, cx| project.document_symbols(&buffer, cx))
            }) else {
                return;
            };
            let symbols = request.await.unwrap_or_else(|error| {
                log::info!("the declarations of the file are not known: {error:#}");
                Vec::new()
            });
            this.update_in(cx, |this, window, cx| {
                this.declare(&symbols, cx);
                this.fill_visible(window, cx);
            })
            .log_err();
        });
    }

    fn declare(&mut self, symbols: &[DocumentSymbol], cx: &mut Context<Self>) {
        let snapshot = self.buffer.read(cx).snapshot();
        let mut found = Vec::new();
        from_symbols(symbols, &snapshot, &mut found);
        self.counts_usages = self.settings.usages && !found.is_empty();
        let buffer_id = snapshot.remote_id();
        let has_repository = self
            .project
            .read(cx)
            .git_store()
            .read(cx)
            .repository_and_path_for_buffer_id(buffer_id, cx)
            .is_some();
        // Git runs nothing in a project that is not trusted.
        self.names_authors =
            self.settings.author && has_repository && is_trusted(&self.project, &self.buffer, cx);
        if found.is_empty() && self.names_authors {
            found = from_outline(&snapshot);
        }
        self.declarations = if self.counts_usages || self.names_authors {
            declarations(found, &snapshot)
        } else {
            Vec::new()
        };
        if self
            .blame
            .as_ref()
            .is_some_and(|(version, _)| *version != self.buffer.read(cx).version())
        {
            self.blame = None;
        }
        self.counted.clear();
        self.place(cx);
    }

    /// Adds and removes the lines so that there is one above each declaration. A line that stays
    /// keeps what it shows until it has been counted again.
    fn place(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.upgrade() else {
            return;
        };
        let snapshot = self.buffer.read(cx).snapshot();
        let multi_buffer = editor.read(cx).buffer().read(cx).snapshot(cx);
        let rows = self
            .declarations
            .iter()
            .map(|declaration| (&declaration.key, declaration.line.to_point(&snapshot).row))
            .collect::<HashMap<_, _>>();
        let mut removed = HashSet::default();
        self.shown.retain(|key, shown| {
            let stays = rows.get(key) == Some(&shown.line.to_point(&snapshot).row);
            if !stays {
                removed.insert(shown.block);
            }
            stays
        });

        let mut added = Vec::new();
        let mut blocks = Vec::new();
        for declaration in &self.declarations {
            let Some(name) = multi_buffer.anchor_in_buffer(declaration.name) else {
                continue;
            };
            if let Some(shown) = self.shown.get_mut(&declaration.key) {
                shown.name = declaration.name;
                continue;
            }
            let Some(line) = multi_buffer.anchor_in_buffer(declaration.line) else {
                continue;
            };
            blocks.push(BlockProperties {
                placement: BlockPlacement::Above(line),
                height: Some(1),
                style: BlockStyle::Spacer,
                render: renderer(Summary::default(), name, editor.downgrade()),
                priority: 0,
            });
            added.push((declaration.key.clone(), declaration.line, declaration.name));
        }
        if removed.is_empty() && blocks.is_empty() {
            return;
        }
        let ids = editor.update(cx, |editor, cx| {
            if !removed.is_empty() {
                editor.remove_blocks(removed, None, cx);
            }
            editor.insert_blocks(blocks, None, cx)
        });
        for (block, (key, line, name)) in ids.into_iter().zip(added) {
            self.shown.insert(
                key,
                Shown {
                    block,
                    line,
                    name,
                    summary: Summary::default(),
                },
            );
        }
    }

    /// The buffer rows that the view shows.
    fn visible_rows(
        editor: &mut Editor,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> Range<u32> {
        let lines = editor.visible_line_count().unwrap_or(UNKNOWN_VIEW_LINES);
        let snapshot = editor.snapshot(window, cx);
        let top = snapshot.scroll_position().y.max(0.) as u32;
        let last = snapshot.max_point().row().0;
        let buffer_row = |display_row: u32| {
            snapshot
                .display_point_to_point(
                    DisplayPoint::new(DisplayRow(display_row.min(last)), 0),
                    Bias::Left,
                )
                .row
        };
        buffer_row(top)..buffer_row(top.saturating_add(lines.ceil() as u32)) + 1
    }

    fn visible_work(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Work> {
        let editor = self.editor.upgrade()?;
        let visible = editor.update(cx, |editor, cx| Self::visible_rows(editor, window, cx));
        let snapshot = self.buffer.read(cx).snapshot();
        let on_screen = self
            .declarations
            .iter()
            .filter(|declaration| visible.contains(&declaration.line.to_point(&snapshot).row))
            .collect::<Vec<_>>();
        if on_screen.is_empty() {
            return None;
        }
        let uncounted = if self.counts_usages {
            on_screen
                .iter()
                .filter(|declaration| !self.counted.contains(&declaration.key))
                .map(|declaration| (declaration.key.clone(), declaration.name))
                .collect()
        } else {
            Vec::new()
        };
        let version = self.buffer.read(cx).version();
        let blame_is_current = self
            .blame
            .as_ref()
            .is_some_and(|(blamed, _)| *blamed == version);
        let blame = (self.names_authors && !blame_is_current).then(|| {
            let git_store = self.project.read(cx).git_store().clone();
            let buffer = self.buffer.clone();
            let blame = git_store.update(cx, |git_store, cx| {
                git_store.blame_buffer(&buffer, None, cx)
            });
            (version, blame)
        });
        Some(Work { blame, uncounted })
    }

    /// Gets what the declarations on screen lack, one request after the other.
    fn fill_visible(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.visible_task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(VISIBLE_DELAY).await;
            let Ok(Some(work)) =
                this.update_in(cx, |this, window, cx| this.visible_work(window, cx))
            else {
                return;
            };
            if let Some((version, blame)) = work.blame {
                match blame.await {
                    Ok(Some(blame)) => {
                        this.update(cx, |this, cx| {
                            this.blame = Some((version, blame.entries.into()));
                            this.show_authors(cx);
                        })
                        .log_err();
                    }
                    Ok(None) => {}
                    Err(error) => log::info!("the authors of the file are not known: {error:#}"),
                }
            } else {
                this.update(cx, |this, cx| this.show_authors(cx)).log_err();
            }
            for (key, name) in work.uncounted {
                let Ok(request) = this.update(cx, |this, cx| {
                    let buffer = this.buffer.clone();
                    this.project
                        // The same list as Find Usages shows, so that the two numbers agree.
                        .update(cx, |project, cx| project.usages(&buffer, name, cx))
                }) else {
                    return;
                };
                match request.await {
                    Ok(Some(locations)) => {
                        this.update(cx, |this, cx| {
                            let snapshot = this.buffer.read(cx).snapshot();
                            let name = name.to_offset(&snapshot);
                            // With several definitions, a server may still have sent the one
                            // that the line stands above.
                            let usages = locations
                                .iter()
                                .filter(|location| {
                                    location.buffer != this.buffer
                                        || !(location.range.start.to_offset(&snapshot)
                                            ..=location.range.end.to_offset(&snapshot))
                                            .contains(&name)
                                })
                                .count();
                            this.counted.insert(key.clone());
                            this.show(&key, |summary| summary.usages = Some(usages), cx);
                        })
                        .log_err();
                    }
                    Ok(None) => {}
                    Err(error) => log::info!("the usages are not known: {error:#}"),
                }
            }
        });
    }

    fn show_authors(&mut self, cx: &mut Context<Self>) {
        let Some((_, entries)) = self.blame.clone() else {
            return;
        };
        let snapshot = self.buffer.read(cx).snapshot();
        let authors = self
            .declarations
            .iter()
            .map(|declaration| {
                let first = declaration.line.to_point(&snapshot).row;
                let last = declaration.end.to_point(&snapshot).row.max(first);
                (
                    declaration.key.clone(),
                    last_author(&entries, first..last + 1),
                )
            })
            .collect::<Vec<_>>();
        for (key, author) in authors {
            self.show(&key, |summary| summary.author = author, cx);
        }
    }

    fn show(
        &mut self,
        key: &SharedString,
        change: impl FnOnce(&mut Summary),
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.editor.upgrade() else {
            return;
        };
        let Some(shown) = self.shown.get_mut(key) else {
            return;
        };
        let mut summary = shown.summary.clone();
        change(&mut summary);
        if summary == shown.summary {
            return;
        }
        shown.summary = summary.clone();
        let (block, name) = (shown.block, shown.name);
        editor.update(cx, |editor, cx| {
            let Some(name) = editor.buffer().read(cx).snapshot(cx).anchor_in_buffer(name) else {
                return;
            };
            let render = renderer(summary, name, cx.entity().downgrade());
            editor.replace_blocks(HashMap::from_iter([(block, render)]), None, cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{last_author, usages_text};
    use git::blame::BlameEntry;

    #[test]
    fn test_usages_are_counted_in_words() {
        assert_eq!(usages_text(0), "no usages");
        assert_eq!(usages_text(1), "1 usage");
        assert_eq!(usages_text(7), "7 usages");
    }

    #[test]
    fn test_the_author_of_the_last_change_of_the_rows() {
        let entry =
            |rows: std::ops::Range<u32>, author: &str, time: i64, committed: bool| BlameEntry {
                sha: if committed {
                    "1111111111111111111111111111111111111111"
                } else {
                    "0000000000000000000000000000000000000000"
                }
                .parse()
                .expect("a commit hash"),
                range: rows,
                original_line_number: 0,
                author: Some(author.to_string()),
                author_mail: None,
                author_time: Some(time),
                author_tz: None,
                committer_name: None,
                committer_email: None,
                committer_time: None,
                committer_tz: None,
                summary: None,
                previous: None,
                filename: "main.rs".to_string(),
                boundary: false,
            };
        let entries = [
            entry(0..2, "Ada", 10, true),
            entry(2..4, "Grace", 20, true),
            entry(4..5, "Not Committed Yet", 30, false),
        ];
        assert_eq!(last_author(&entries, 0..2), Some("Ada".into()));
        assert_eq!(last_author(&entries, 1..3), Some("Grace".into()));
        assert_eq!(last_author(&entries, 3..5), Some("You".into()));
        assert_eq!(last_author(&entries, 5..9), None);
    }
}
