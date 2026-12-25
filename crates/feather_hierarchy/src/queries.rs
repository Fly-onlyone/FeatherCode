//! What the hierarchies ask the language servers.

use std::{
    collections::{HashSet, VecDeque},
    path::Path,
    sync::Arc,
};

use anyhow::{Context as _, Result, anyhow, bail};
use gpui::{App, AsyncApp, Entity, SharedString};
use language::{
    Anchor, Bias, Buffer, LanguageServerId, Location, PointUtf16, SymbolKind, ToOffset as _,
    ToPoint as _, ToPointUtf16 as _, Unclipped, point_to_lsp, range_from_lsp,
};
use lsp::LanguageServer;
use project::{
    CallHierarchyItem, DocumentSymbol, Project, lsp_command::file_path_to_lsp_url,
    project_settings::ProjectSettings,
};
use settings::Settings as _;
use ui::IconName;

use crate::{Kind, View};

/// How far the supertypes above a class are followed.
const MAX_SUPERTYPE_DEPTH: usize = 16;
const NO_SERVER: &str = "No language server runs for this file, so there is no hierarchy.";
const NO_TYPE_HIERARCHY: &str = "The language server of this file has no type hierarchy.";
// Only the outermost message of an error is shown, so the text of a server, which this one stands
// in front of, goes to the log alone.
const NO_ANSWER: &str = "The language server could not answer. Try Refresh in a moment.";

/// What the children of a node are asked for with.
#[derive(Clone)]
pub(crate) enum Query {
    Types {
        server: LanguageServerId,
        item: Arc<lsp::TypeHierarchyItem>,
    },
    Calls(Arc<CallHierarchyItem>),
    Implementations(Location),
    /// Implementations that were asked for already, below a type of a server without type
    /// hierarchies.
    Found(Arc<[Location]>),
}

/// The path from the top to what was asked for.
pub(crate) struct Roots {
    pub chain: Vec<Seed>,
    /// Whether the implementations stand in for a type hierarchy that the server does not have.
    pub from_implementations: bool,
}

impl Roots {
    fn of(chain: Vec<Seed>) -> Self {
        Self {
            chain,
            from_implementations: false,
        }
    }
}

/// A node that was found, before it has a place in the tree.
pub(crate) struct Seed {
    pub name: SharedString,
    pub detail: SharedString,
    pub icon: IconName,
    pub query: Option<Query>,
    pub target: Location,
    pub symbol: Location,
}

/// The path from the top to what was asked for. All but the last are its supertypes.
pub(crate) async fn roots(
    project: &Entity<Project>,
    kind: Kind,
    view: View,
    buffer: Entity<Buffer>,
    position: Anchor,
    cx: &mut AsyncApp,
) -> Result<Roots> {
    let servers = servers_of(project, &buffer, cx);
    if servers.is_empty() {
        bail!(NO_SERVER);
    }
    match kind {
        Kind::Type => type_roots(project, view, servers, buffer, position, cx).await,
        Kind::Call => {
            if !servers
                .iter()
                .any(|server| server.capabilities().call_hierarchy_provider.is_some())
            {
                bail!("The language server of this file has no call hierarchy.");
            }
            let items = project
                .update(cx, |project, cx| {
                    project.prepare_call_hierarchy(&buffer, position, cx)
                })
                .await
                .context(NO_ANSWER)?;
            let Some(item) = items.unwrap_or_default().into_iter().next() else {
                bail!("There is no method or function at the cursor.");
            };
            let symbol = Location {
                buffer: item.buffer.clone(),
                range: item.selection_range.clone(),
            };
            Ok(Roots::of(vec![call_seed(
                item,
                symbol.clone(),
                symbol,
                1,
                cx,
            )]))
        }
        Kind::Method => {
            if !servers
                .iter()
                .any(|server| server.capabilities().implementation_provider.is_some())
            {
                bail!("The language server of this file cannot find implementations.");
            }
            let location = Location {
                buffer,
                range: position..position,
            };
            Ok(Roots::of(vec![cx.update(|cx| place_seed(location, cx))]))
        }
    }
}

pub(crate) async fn children(
    project: &Entity<Project>,
    view: View,
    query: Query,
    symbol: Location,
    cx: &mut AsyncApp,
) -> Result<Vec<Seed>> {
    match query {
        Query::Types { server, item } => {
            let supertypes = view == View::Supertypes;
            let items = type_items(project, server, &item, supertypes, cx).await?;
            let mut seeds = Vec::new();
            for item in items {
                seeds.push(type_seed(project, server, item, cx).await?);
            }
            Ok(seeds)
        }
        Query::Calls(item) => {
            let calls = if view == View::Callees {
                let task = project.update(cx, |project, cx| {
                    project.outgoing_calls((*item).clone(), cx)
                });
                task.await
                    .context(NO_ANSWER)?
                    .unwrap_or_default()
                    .into_iter()
                    .map(|call| (call.to, call.from_ranges))
                    .collect::<Vec<_>>()
            } else {
                let task = project.update(cx, |project, cx| {
                    project.incoming_calls((*item).clone(), cx)
                });
                task.await
                    .context(NO_ANSWER)?
                    .unwrap_or_default()
                    .into_iter()
                    .map(|call| (call.from, call.from_ranges))
                    .collect::<Vec<_>>()
            };
            Ok(calls
                .into_iter()
                .map(|(item, mut sites)| {
                    cx.update(|cx| {
                        sites.sort_by_key(|site| site.range.start.to_offset(site.buffer.read(cx)));
                    });
                    let count = sites.len();
                    let symbol = Location {
                        buffer: item.buffer.clone(),
                        range: item.selection_range.clone(),
                    };
                    let target = sites.into_iter().next().unwrap_or_else(|| symbol.clone());
                    call_seed(item, symbol, target, count, cx)
                })
                .collect())
        }
        Query::Found(locations) => Ok(cx.update(|cx| {
            locations
                .iter()
                .cloned()
                .map(|location| Seed {
                    // What an implementation has below it is not asked for.
                    query: None,
                    ..place_seed(location, cx)
                })
                .collect()
        })),
        Query::Implementations(location) => {
            let links = project
                .update(cx, |project, cx| {
                    project.implementations(&location.buffer, location.range.start, cx)
                })
                .await
                .context(NO_ANSWER)?;
            Ok(cx.update(|cx| {
                let line = |location: &Location| {
                    let buffer = location.buffer.read(cx);
                    (
                        location.buffer.entity_id(),
                        location.range.start.to_point(buffer).row,
                    )
                };
                // Some servers answer with the method itself among its implementations.
                let own = line(&symbol);
                let mut seen = HashSet::new();
                links
                    .unwrap_or_default()
                    .into_iter()
                    .map(|link| link.target)
                    .filter(|target| {
                        let place = line(target);
                        place != own && seen.insert(place)
                    })
                    .map(|target| place_seed(target, cx))
                    .collect()
            }))
        }
    }
}

fn servers_of(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    cx: &mut AsyncApp,
) -> Vec<Arc<LanguageServer>> {
    let lsp_store = project.read_with(cx, |project, _| project.lsp_store());
    buffer.update(cx, |buffer, cx| {
        lsp_store.update(cx, |lsp_store, cx| {
            lsp_store
                .running_language_servers_for_local_buffer(buffer, cx)
                .map(|(_, server)| server.clone())
                .collect()
        })
    })
}

async fn type_roots(
    project: &Entity<Project>,
    view: View,
    servers: Vec<Arc<LanguageServer>>,
    buffer: Entity<Buffer>,
    position: Anchor,
    cx: &mut AsyncApp,
) -> Result<Roots> {
    let cursor = cursor_of(project, &buffer, position, cx).await?;
    let Some((server, item)) = prepare_types(&servers, &cursor, cx).await? else {
        return implementation_roots(project, &servers, &buffer, &cursor, cx).await;
    };
    let seed = type_seed(project, server, item.clone(), cx).await?;
    let mut chain = vec![seed];
    if view == View::Class {
        let mut seen = HashSet::new();
        let mut current = item;
        for _ in 0..MAX_SUPERTYPE_DEPTH {
            let supertypes = type_items(project, server, &current, true, cx).await?;
            let Some(first) = supertypes.into_iter().next() else {
                break;
            };
            let start = first.selection_range.start;
            if !seen.insert((first.uri.to_string(), start.line, start.character)) {
                break;
            }
            current = first.clone();
            chain.insert(0, type_seed(project, server, first, cx).await?);
        }
    }
    Ok(Roots::of(chain))
}

/// What is known about the cursor before a server is asked for a hierarchy.
struct Cursor {
    uri: lsp::Uri,
    position: PointUtf16,
    symbols: Vec<DocumentSymbol>,
}

async fn cursor_of(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    position: Anchor,
    cx: &mut AsyncApp,
) -> Result<Cursor> {
    let (uri, position) = cx.update(|cx| {
        let buffer = buffer.read(cx);
        let file = buffer
            .file()
            .and_then(|file| file.as_local())
            .ok_or_else(|| anyhow!("The file has to be saved first."))?;
        let uri = file_path_to_lsp_url(&file.abs_path(cx))?;
        anyhow::Ok((uri, position.to_point_utf16(&buffer.snapshot())))
    })?;
    let symbols = project
        .update(cx, |project, cx| project.document_symbols(buffer, cx))
        .await
        .context(NO_ANSWER)?;
    Ok(Cursor {
        uri,
        position,
        symbols,
    })
}

fn is_type(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Class | SymbolKind::Struct | SymbolKind::Enum | SymbolKind::Interface
    )
}

/// The type whose name is at `position`.
fn named_type(symbols: &[DocumentSymbol], position: PointUtf16) -> Option<&DocumentSymbol> {
    symbols.iter().find_map(|symbol| {
        let range = &symbol.selection_range;
        if is_type(symbol.kind) && range.start.0 <= position && position <= range.end.0 {
            return Some(symbol);
        }
        named_type(&symbol.children, position)
    })
}

/// The innermost type around `position`.
fn enclosing_type(symbols: &[DocumentSymbol], position: PointUtf16) -> Option<&DocumentSymbol> {
    let symbol = symbols
        .iter()
        .find(|symbol| symbol.range.start.0 <= position && position <= symbol.range.end.0)?;
    enclosing_type(&symbol.children, position).or_else(|| is_type(symbol.kind).then_some(symbol))
}

fn position_params(uri: lsp::Uri, position: PointUtf16) -> lsp::TextDocumentPositionParams {
    lsp::TextDocumentPositionParams {
        text_document: lsp::TextDocumentIdentifier { uri },
        position: point_to_lsp(position),
    }
}

/// Whether the server said that it does not know the request, which a busy one does not.
fn is_unsupported(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<lsp::ResponseError>()
        .is_some_and(|error| error.code == lsp::ResponseErrorCode::MethodNotFound)
}

/// What the servers have at one position.
enum Prepared {
    Item(LanguageServerId, Box<lsp::TypeHierarchyItem>),
    Nothing,
    /// No server has type hierarchies.
    Unsupported,
}

async fn prepare_at(
    servers: &[Arc<LanguageServer>],
    uri: &lsp::Uri,
    position: PointUtf16,
    cx: &mut AsyncApp,
) -> Result<Prepared> {
    let timeout = request_timeout(cx);
    let mut answered = false;
    let mut failure = None;
    for server in servers {
        let params = lsp::TypeHierarchyPrepareParams {
            text_document_position_params: position_params(uri.clone(), position),
            work_done_progress_params: Default::default(),
        };
        // A server without type hierarchies answers with an error.
        let response = server
            .request::<lsp::request::TypeHierarchyPrepare>(params, timeout)
            .await
            .into_response();
        match response {
            Ok(items) => {
                answered = true;
                if let Some(item) = items.unwrap_or_default().into_iter().next() {
                    return Ok(Prepared::Item(server.server_id(), Box::new(item)));
                }
            }
            Err(error) if is_unsupported(&error) => {
                log::debug!("no type hierarchy from {}: {error:#}", server.name())
            }
            Err(error) => failure = Some(error),
        }
    }
    match failure {
        Some(error) => Err(error.context(NO_ANSWER)),
        None if answered => Ok(Prepared::Nothing),
        None => Ok(Prepared::Unsupported),
    }
}

/// The type at the cursor, or else the class that the cursor is in. `None` when no server has
/// type hierarchies.
async fn prepare_types(
    servers: &[Arc<LanguageServer>],
    cursor: &Cursor,
    cx: &mut AsyncApp,
) -> Result<Option<(LanguageServerId, lsp::TypeHierarchyItem)>> {
    let enclosing = enclosing_type(&cursor.symbols, cursor.position)
        .map(|symbol| symbol.selection_range.start.0);
    let mut answered = false;
    for position in [Some(cursor.position), enclosing].into_iter().flatten() {
        match prepare_at(servers, &cursor.uri, position, cx).await? {
            Prepared::Item(server, item) => return Ok(Some((server, *item))),
            Prepared::Nothing => answered = true,
            Prepared::Unsupported => {}
        }
    }
    if answered {
        bail!("There is no class or interface at the cursor.");
    }
    Ok(None)
}

/// The classes of a file whose inherited members are looked up.
const INHERITING_CLASSES: usize = 20;

/// The members that one class takes from one of its supertypes.
pub(crate) struct Inherited {
    pub class: SharedString,
    pub from: SharedString,
    pub members: Vec<Member>,
}

pub(crate) struct Member {
    pub name: SharedString,
    pub kind: SymbolKind,
    pub location: Location,
}

fn types_of<'a>(symbols: &'a [DocumentSymbol], types: &mut Vec<&'a DocumentSymbol>) {
    for symbol in symbols {
        if is_type(symbol.kind) {
            types.push(symbol);
        }
        types_of(&symbol.children, types);
    }
}

fn is_member(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Method
            | SymbolKind::Function
            | SymbolKind::Field
            | SymbolKind::Property
            | SymbolKind::Constant
            | SymbolKind::Variable
            | SymbolKind::Event
            | SymbolKind::Operator
            | SymbolKind::EnumMember
    )
}

/// What the classes of a file inherit, by the type hierarchy of the server and the symbols of the
/// supertypes. A member that a nearer class has by the same name is left out.
pub(crate) async fn inherited(
    project: &Entity<Project>,
    buffer: Entity<Buffer>,
    cx: &mut AsyncApp,
) -> Result<Vec<Inherited>> {
    let servers = servers_of(project, &buffer, cx);
    if servers.is_empty() {
        bail!(NO_SERVER);
    }
    let start = buffer.read_with(cx, |buffer, _| buffer.anchor_before(0));
    let cursor = cursor_of(project, &buffer, start, cx).await?;
    let mut classes = Vec::new();
    types_of(&cursor.symbols, &mut classes);

    let mut inherited = Vec::new();
    for class in classes.into_iter().take(INHERITING_CLASSES) {
        let position = class.selection_range.start.0;
        let (server, item) = match prepare_at(&servers, &cursor.uri, position, cx).await? {
            Prepared::Item(server, item) => (server, *item),
            Prepared::Nothing => continue,
            Prepared::Unsupported => bail!(
                "The language server of this file has no type hierarchy, so the inherited \
                 members are not known."
            ),
        };
        let mut names = class
            .children
            .iter()
            .map(|member| member.name.clone())
            .collect::<HashSet<_>>();
        let mut seen = HashSet::new();
        let mut waiting = VecDeque::from([(item, 0)]);
        while let Some((current, depth)) = waiting.pop_front() {
            if depth >= MAX_SUPERTYPE_DEPTH {
                continue;
            }
            for parent in type_items(project, server, &current, true, cx).await? {
                let start = parent.selection_range.start;
                if !seen.insert((parent.uri.to_string(), start.line, start.character)) {
                    continue;
                }
                let members = members_of(project, server, &parent, cx)
                    .await?
                    .into_iter()
                    .filter(|member| !names.contains(&*member.name))
                    .collect::<Vec<_>>();
                names.extend(members.iter().map(|member| member.name.to_string()));
                if !members.is_empty() {
                    inherited.push(Inherited {
                        class: class.name.clone().into(),
                        from: parent.name.clone().into(),
                        members,
                    });
                }
                waiting.push_back((parent, depth + 1));
            }
        }
    }
    Ok(inherited)
}

/// The members that a type of the hierarchy declares itself.
async fn members_of(
    project: &Entity<Project>,
    server: LanguageServerId,
    item: &lsp::TypeHierarchyItem,
    cx: &mut AsyncApp,
) -> Result<Vec<Member>> {
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer_via_lsp(item.uri.clone(), server, cx)
        })
        .await?;
    // The server tells the symbols of a file that it has open.
    let _handle = project.update(cx, |project, cx| {
        project.register_buffer_with_language_servers(&buffer, cx)
    });
    let symbols = project
        .update(cx, |project, cx| project.document_symbols(&buffer, cx))
        .await
        .context(NO_ANSWER)?;
    let position = range_from_lsp(item.selection_range).start.0;
    let Some(declared) = named_type(&symbols, position) else {
        return Ok(Vec::new());
    };
    Ok(declared
        .children
        .iter()
        .filter(|member| is_member(member.kind))
        .map(|member| Member {
            name: member.name.clone().into(),
            kind: member.kind,
            location: location_of(&buffer, member.selection_range.clone(), cx),
        })
        .collect())
}

/// Where no server has type hierarchies, as with rust-analyzer: the trait or type at the cursor,
/// with what the server names as its implementations below it.
async fn implementation_roots(
    project: &Entity<Project>,
    servers: &[Arc<LanguageServer>],
    buffer: &Entity<Buffer>,
    cursor: &Cursor,
    cx: &mut AsyncApp,
) -> Result<Roots> {
    let Some(server) = servers
        .iter()
        .find(|server| server.capabilities().implementation_provider.is_some())
    else {
        bail!(NO_TYPE_HIERARCHY);
    };
    let own = |symbol: &DocumentSymbol, cx: &mut AsyncApp| {
        let location = location_of(buffer, symbol.selection_range.clone(), cx);
        (symbol.name.clone(), location)
    };
    // The name under the cursor first, then what that name stands for, then the type around it.
    let (name, location) = match named_type(&cursor.symbols, cursor.position) {
        Some(symbol) => own(symbol, cx),
        None => match defined_type(project, server, cursor, cx).await? {
            Some(found) => found,
            None => match enclosing_type(&cursor.symbols, cursor.position) {
                Some(symbol) => own(symbol, cx),
                None => bail!("There is no trait or type at the cursor."),
            },
        },
    };

    let (uri, position) = cx.update(|cx| {
        let buffer = location.buffer.read(cx);
        let file = buffer
            .file()
            .and_then(|file| file.as_local())
            .ok_or_else(|| anyhow!("The file has to be saved first."))?;
        let uri = file_path_to_lsp_url(&file.abs_path(cx))?;
        anyhow::Ok((uri, location.range.start.to_point_utf16(&buffer.snapshot())))
    })?;
    let params = lsp::GotoDefinitionParams {
        text_document_position_params: position_params(uri, position),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    };
    let timeout = request_timeout(cx);
    let response = server
        .request::<lsp::request::GotoImplementation>(params, timeout)
        .await
        .into_response()
        .context(NO_ANSWER)?;
    let mut found = locations_of(project, server.server_id(), response, cx).await?;
    cx.update(|cx| {
        let line = |location: &Location| {
            let buffer = location.buffer.read(cx);
            (
                location.buffer.entity_id(),
                location.range.start.to_point(buffer).row,
            )
        };
        let own = line(&location);
        let mut seen = HashSet::new();
        found.retain(|target| {
            let place = line(target);
            place != own && seen.insert(place)
        });
    });
    if found.is_empty() {
        bail!(
            "The language server gave no implementations of {name}, so there is no hierarchy \
             to show."
        );
    }
    let detail = cx.update(|cx| {
        let buffer = location.buffer.read(cx);
        place_text(buffer, location.range.start, cx)
    });
    Ok(Roots {
        chain: vec![Seed {
            name: name.into(),
            detail: detail.into(),
            icon: IconName::Box,
            query: Some(Query::Found(found.into())),
            target: location.clone(),
            symbol: location,
        }],
        from_implementations: true,
    })
}

/// The type that the name at the cursor stands for, such as the trait in `impl Shape for Square`.
async fn defined_type(
    project: &Entity<Project>,
    server: &Arc<LanguageServer>,
    cursor: &Cursor,
    cx: &mut AsyncApp,
) -> Result<Option<(String, Location)>> {
    if server.capabilities().definition_provider.is_none() {
        return Ok(None);
    }
    let params = lsp::GotoDefinitionParams {
        text_document_position_params: position_params(cursor.uri.clone(), cursor.position),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    };
    let timeout = request_timeout(cx);
    let response = server
        .request::<lsp::request::GotoDefinition>(params, timeout)
        .await
        .into_response()
        .context(NO_ANSWER)?;
    let found = locations_of(project, server.server_id(), response, cx).await?;
    let Some(location) = found.into_iter().next() else {
        return Ok(None);
    };
    // The server tells the symbols of a file that it has open.
    let _handle = project.update(cx, |project, cx| {
        project.register_buffer_with_language_servers(&location.buffer, cx)
    });
    let symbols = project
        .update(cx, |project, cx| {
            project.document_symbols(&location.buffer, cx)
        })
        .await
        .context(NO_ANSWER)?;
    let position = location.buffer.read_with(cx, |buffer, _| {
        location.range.start.to_point_utf16(&buffer.snapshot())
    });
    Ok(named_type(&symbols, position).map(|symbol| {
        let found = location_of(&location.buffer, symbol.selection_range.clone(), cx);
        (symbol.name.clone(), found)
    }))
}

fn location_of(
    buffer: &Entity<Buffer>,
    range: std::ops::Range<Unclipped<PointUtf16>>,
    cx: &mut AsyncApp,
) -> Location {
    let range = buffer.read_with(cx, |buffer, _| {
        let start = buffer.clip_point_utf16(range.start, Bias::Left);
        let end = buffer.clip_point_utf16(range.end, Bias::Left);
        buffer.anchor_after(start)..buffer.anchor_before(end)
    });
    Location {
        buffer: buffer.clone(),
        range,
    }
}

/// The places of an answer to a request for definitions or implementations.
async fn locations_of(
    project: &Entity<Project>,
    server: LanguageServerId,
    response: Option<lsp::GotoDefinitionResponse>,
    cx: &mut AsyncApp,
) -> Result<Vec<Location>> {
    let targets = match response {
        None => Vec::new(),
        Some(lsp::GotoDefinitionResponse::Scalar(location)) => vec![(location.uri, location.range)],
        Some(lsp::GotoDefinitionResponse::Array(locations)) => locations
            .into_iter()
            .map(|location| (location.uri, location.range))
            .collect(),
        Some(lsp::GotoDefinitionResponse::Link(links)) => links
            .into_iter()
            .map(|link| (link.target_uri, link.target_selection_range))
            .collect(),
    };
    let mut locations = Vec::new();
    for (uri, range) in targets {
        let buffer = project
            .update(cx, |project, cx| {
                project.open_local_buffer_via_lsp(uri, server, cx)
            })
            .await?;
        locations.push(location_of(&buffer, range_from_lsp(range), cx));
    }
    Ok(locations)
}

async fn type_items(
    project: &Entity<Project>,
    server: LanguageServerId,
    item: &lsp::TypeHierarchyItem,
    supertypes: bool,
    cx: &mut AsyncApp,
) -> Result<Vec<lsp::TypeHierarchyItem>> {
    let server = project
        .read_with(cx, |project, cx| {
            project.lsp_store().read(cx).language_server_for_id(server)
        })
        .ok_or_else(|| anyhow!("The language server stopped. Refresh the hierarchy."))?;
    let timeout = request_timeout(cx);
    let items = if supertypes {
        let params = lsp::TypeHierarchySupertypesParams {
            item: item.clone(),
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        };
        server
            .request::<lsp::request::TypeHierarchySupertypes>(params, timeout)
            .await
            .into_response()
            .context(NO_ANSWER)?
    } else {
        let params = lsp::TypeHierarchySubtypesParams {
            item: item.clone(),
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        };
        server
            .request::<lsp::request::TypeHierarchySubtypes>(params, timeout)
            .await
            .into_response()
            .context(NO_ANSWER)?
    };
    Ok(items.unwrap_or_default())
}

fn request_timeout(cx: &mut AsyncApp) -> std::time::Duration {
    cx.update(|cx| {
        ProjectSettings::get_global(cx)
            .global_lsp_settings
            .get_request_timeout()
    })
}

async fn type_seed(
    project: &Entity<Project>,
    server: LanguageServerId,
    item: lsp::TypeHierarchyItem,
    cx: &mut AsyncApp,
) -> Result<Seed> {
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer_via_lsp(item.uri.clone(), server, cx)
        })
        .await?;
    let (range, detail) = buffer.read_with(cx, |buffer, cx| {
        let range = range_from_lsp(item.selection_range);
        let start = buffer.clip_point_utf16(range.start, Bias::Left);
        let end = buffer.clip_point_utf16(range.end, Bias::Left);
        let range = buffer.anchor_after(start)..buffer.anchor_before(end);
        let place = place_text(buffer, range.start, cx);
        let detail = match &item.detail {
            Some(detail) if !detail.is_empty() => format!("{detail}  {place}"),
            _ => place,
        };
        (range, detail)
    });
    let location = Location { buffer, range };
    Ok(Seed {
        name: item.name.clone().into(),
        detail: detail.into(),
        icon: IconName::Box,
        target: location.clone(),
        symbol: location,
        query: Some(Query::Types {
            server,
            item: Arc::new(item),
        }),
    })
}

/// Whether the item stands for the code of a file that is in no function. It is no function, so a
/// server cannot be asked who calls it.
fn is_file_item(item: &CallHierarchyItem, cx: &App) -> bool {
    let buffer = item.buffer.read(cx);
    matches!(item.kind, lsp::SymbolKind::FILE | lsp::SymbolKind::MODULE)
        && item.selection_range.start.to_offset(buffer) == 0
        && item.selection_range.end.to_offset(buffer) == 0
}

/// The file and the line of a place, with the folders from the root of the project.
fn path_text(location: &Location, cx: &App) -> String {
    let buffer = location.buffer.read(cx);
    let row = location.range.start.to_point(&buffer.snapshot()).row;
    let path = buffer
        .file()
        .map(|file| {
            let path = file.path().as_unix_str();
            if path.is_empty() {
                file.file_name(cx).to_string()
            } else {
                path.to_string()
            }
        })
        .unwrap_or_default();
    format!("{path}:{}", row + 1)
}

fn call_seed(
    item: CallHierarchyItem,
    symbol: Location,
    target: Location,
    count: usize,
    cx: &mut AsyncApp,
) -> Seed {
    let (is_file, mut detail) = cx.update(|cx| {
        let is_file = is_file_item(&item, cx);
        // The place of a file is where the call is, its symbol being the start of the file.
        let detail = if is_file {
            path_text(&target, cx)
        } else {
            let buffer = symbol.buffer.read(cx);
            let place = place_text(buffer, symbol.range.start, cx);
            match &item.detail {
                // Some servers give a folder of this computer, from the root of the disk.
                Some(detail) if Path::new(detail).has_root() => path_text(&symbol, cx),
                Some(detail) if !detail.is_empty() => format!("{place}  {detail}"),
                _ => place,
            }
        };
        (is_file, detail)
    });
    if count > 1 {
        detail = format!("{count} calls  {detail}");
    }
    Seed {
        name: item.name.clone().into(),
        detail: detail.into(),
        icon: IconName::Code,
        target,
        symbol,
        query: (!is_file).then(|| Query::Calls(Arc::new(item))),
    }
}

fn place_text(buffer: &Buffer, position: Anchor, cx: &App) -> String {
    let row = position.to_point(&buffer.snapshot()).row;
    let file_name = buffer
        .file()
        .map(|file| file.file_name(cx).to_string())
        .unwrap_or_default();
    format!("{file_name}:{}", row + 1)
}

/// A place named by the symbols around it, or else by its line.
fn place_seed(location: Location, cx: &App) -> Seed {
    let buffer = location.buffer.read(cx);
    let snapshot = buffer.snapshot();
    let offset = location.range.start.to_offset(&snapshot);
    let symbols = snapshot
        .symbols_containing(offset, None)
        .into_iter()
        .map(|item| item.text.to_string())
        .collect::<Vec<_>>();
    let name = if symbols.is_empty() {
        let row = location.range.start.to_point(&snapshot).row;
        snapshot
            .text_for_range(
                language::Point::new(row, 0)..language::Point::new(row, snapshot.line_len(row)),
            )
            .collect::<String>()
            .trim()
            .to_string()
    } else {
        symbols.join(" · ")
    };
    Seed {
        name: name.into(),
        detail: place_text(buffer, location.range.start, cx).into(),
        icon: IconName::Code,
        target: location.clone(),
        query: Some(Query::Implementations(location.clone())),
        symbol: location,
    }
}
