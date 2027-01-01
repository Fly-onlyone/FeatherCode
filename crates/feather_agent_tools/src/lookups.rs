//! The tools that only look something up: symbols and run configurations.

#[cfg(test)]
mod tests;

use crate::{
    ToolSession,
    changes::path_of,
    open_files::{
        OpenFile, POLL_INTERVAL, Servers, ended_servers, find_symbol, line_text,
        name_ended_servers, position, servers_that_can, shorten,
    },
    routing::place_of,
};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use collections::HashSet;
use feather_idea::run_configuration::{
    BeforeLaunchStep, ConfigurationReference, FieldFormat, RunConfiguration, RunConfigurationKind,
};
use feather_run::{Entry, RunStore};
use futures::future::join_all;
use gpui::AsyncApp;
use language::{Point, lsp_to_symbol_kind};
use project::{HoverBlock, HoverBlockKind, LocationLink, project_settings::ProjectSettings};
use serde::Serialize;
use serde_json::json;
use settings::Settings as _;
use std::{collections::BTreeMap, time::Duration};

const MAX_SYMBOLS: usize = 500;
const LOAD_WAIT: Duration = Duration::from_secs(10);
/// A script can stand in a configuration as a whole.
const LONGEST_VALUE: usize = 2000;

#[derive(Debug, PartialEq, Eq, Hash, Clone, Serialize)]
struct FoundSymbol {
    name: String,
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    container: Option<String>,
    path: String,
    line: u32,
}

pub(crate) async fn search_symbol(
    session: &ToolSession,
    query: &str,
    file: &str,
    limit: usize,
    cx: &mut AsyncApp,
) -> Result<serde_json::Value> {
    ensure!(
        !query.trim().is_empty(),
        "`query` is empty. Give a name or a part of it."
    );
    let place = place_of(session, file, cx).await?;
    cx.update(|cx| place.ensure_not_private(cx))?;
    let file = OpenFile::open(place, cx).await?;
    let servers = servers_that_can(
        &file,
        "search for symbols",
        |capabilities| match &capabilities.workspace_symbol_provider {
            Some(lsp::OneOf::Left(can_search)) => *can_search,
            Some(lsp::OneOf::Right(_)) => true,
            None => false,
        },
        cx,
    )
    .await?;
    let servers = match servers {
        Servers::Ready(servers) => servers,
        Servers::NotReady(reason) => {
            return Ok(json!({
                "status": "not_ready",
                "note": format!("Nothing was searched: {reason}. Try again later."),
            }));
        }
    };

    // `LspStore::symbols` turns an error of a server into an empty list.
    let lsp_store = file.lsp_store(cx);
    let requests = cx.update(|cx| {
        let timeout = ProjectSettings::get_global(cx)
            .global_lsp_settings
            .get_request_timeout();
        servers
            .into_iter()
            .filter_map(|id| lsp_store.read(cx).language_server_for_id(id))
            .map(|server| {
                server.request::<lsp::request::WorkspaceSymbolRequest>(
                    lsp::WorkspaceSymbolParams {
                        query: query.to_string(),
                        ..Default::default()
                    },
                    timeout,
                )
            })
            .collect::<Vec<_>>()
    });
    let mut seen = HashSet::default();
    let mut symbols = Vec::new();
    for response in join_all(requests).await {
        let response = response
            .into_response()
            .context("The language server could not search");
        let response = name_ended_servers(&file, response, cx)?;
        for symbol in response.map(found_symbols).unwrap_or_default() {
            if seen.insert(symbol.clone()) {
                symbols.push(symbol);
            }
        }
    }
    let found = symbols.len();
    symbols.truncate(limit.clamp(1, MAX_SYMBOLS));
    let mut answer = json!({ "status": "searched", "symbols": symbols });
    if found > symbols.len() {
        answer["note"] = json!(format!(
            "These are {} of {found}. Use a longer name to see fewer.",
            symbols.len()
        ));
    }
    Ok(answer)
}

fn found_symbols(response: lsp::WorkspaceSymbolResponse) -> Vec<FoundSymbol> {
    let found = |name: String,
                 kind: lsp::SymbolKind,
                 container: Option<String>,
                 uri: lsp::Uri,
                 line: Option<u32>| {
        FoundSymbol {
            name,
            kind: words(&format!("{:?}", lsp_to_symbol_kind(kind))),
            container: container.filter(|container| !container.is_empty()),
            path: uri
                .to_file_path()
                .map_or_else(|()| uri.to_string(), |path| path.display().to_string()),
            line: line.unwrap_or(0) + 1,
        }
    };
    match response {
        lsp::WorkspaceSymbolResponse::Flat(symbols) => symbols
            .into_iter()
            .map(|symbol| {
                found(
                    symbol.name,
                    symbol.kind,
                    symbol.container_name,
                    symbol.location.uri,
                    Some(symbol.location.range.start.line),
                )
            })
            .collect(),
        lsp::WorkspaceSymbolResponse::Nested(symbols) => symbols
            .into_iter()
            .map(|symbol| {
                let (uri, line) = match symbol.location {
                    lsp::OneOf::Left(location) => (location.uri, Some(location.range.start.line)),
                    lsp::OneOf::Right(location) => (location.uri, None),
                };
                found(symbol.name, symbol.kind, symbol.container_name, uri, line)
            })
            .collect(),
    }
}

/// “TypeParameter” becomes “type parameter”.
fn words(name: &str) -> String {
    let mut words = String::new();
    for character in name.chars() {
        if character.is_uppercase() && !words.is_empty() {
            words.push(' ');
        }
        words.extend(character.to_lowercase());
    }
    words
}

#[derive(Debug, Serialize)]
struct Definition {
    path: String,
    line: u32,
    column: u32,
    /// Missing for a private file.
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
}

pub(crate) async fn symbol_info(
    session: &ToolSession,
    file: &str,
    line: u32,
    symbol: &str,
    column: Option<u32>,
    cx: &mut AsyncApp,
) -> Result<serde_json::Value> {
    let place = place_of(session, file, cx).await?;
    cx.update(|cx| place.ensure_not_private(cx))?;
    let file = OpenFile::open(place, cx).await?;
    // A wrong line is said at once, not after the server has started.
    find_symbol(&file.snapshot(cx), line, symbol, column)?;
    let servers = servers_that_can(
        &file,
        "look up symbols",
        |capabilities| {
            capabilities.definition_provider.is_some() || capabilities.hover_provider.is_some()
        },
        cx,
    )
    .await?;
    if let Servers::NotReady(reason) = servers {
        return Ok(json!({
            "status": "not_ready",
            "note": format!("Nothing was looked up: {reason}. Try again later."),
        }));
    }
    let snapshot = file.snapshot(cx);
    let point = snapshot.point_to_point_utf16(find_symbol(&snapshot, line, symbol, column)?);
    let (definitions, hover) = file.place.project.update(cx, |project, cx| {
        (
            project.definitions(&file.buffer, point, cx),
            project.hover(&file.buffer, point, cx),
        )
    });
    let definitions = definitions
        .await
        .context("The language server could not look up the definition");
    let definitions = name_ended_servers(&file, definitions, cx)?
        .unwrap_or_default()
        .into_iter()
        .map(|link| definition(link, cx))
        .collect::<Vec<_>>();
    let documentation = hover
        .await
        .unwrap_or_default()
        .into_iter()
        .flat_map(|hover| hover.contents)
        .filter_map(hover_text)
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut answer = json!({
        "status": "found",
        "definitions": definitions,
        "documentation": documentation,
    });
    if definitions.is_empty() && documentation.is_empty() {
        // The editor turns some errors of a server into an empty answer.
        if let Some(ended) = ended_servers(&file, cx) {
            bail!("Nothing was looked up. {ended}");
        }
        answer = json!({
            "status": "unknown",
            "note": format!("The language server knows nothing about `{symbol}` in line {line}."),
        });
    }
    Ok(answer)
}

fn definition(link: LocationLink, cx: &AsyncApp) -> Definition {
    link.target.buffer.read_with(cx, |buffer, cx| {
        let snapshot = buffer.snapshot();
        let start: Point = snapshot.summary_for_anchor(&link.target.range.start);
        let (line, column) = position(&snapshot, start);
        Definition {
            path: path_of(buffer, cx),
            line,
            column,
            code: buffer
                .file()
                .is_none_or(|file| !file.is_private())
                .then(|| shorten(&line_text(&snapshot, start.row))),
        }
    })
}

fn hover_text(block: HoverBlock) -> Option<String> {
    let text = block.text.trim();
    if text.is_empty() {
        return None;
    }
    Some(match block.kind {
        HoverBlockKind::Code { language } => format!("```{language}\n{text}\n```"),
        HoverBlockKind::PlainText | HoverBlockKind::Markdown => text.to_string(),
    })
}

#[derive(Debug, Serialize)]
struct FoundConfiguration {
    name: String,
    r#type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    folder: Option<String>,
    stored_in: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    fields: BTreeMap<&'static str, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    environment_variables: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    starts: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    before_launch: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

pub(crate) async fn run_configurations(
    session: &ToolSession,
    folder: &str,
    cx: &mut AsyncApp,
) -> Result<serde_json::Value> {
    let place = place_of(session, folder, cx).await?;
    let store = cx.update(|cx| {
        let store = RunStore::of_project(&place.project, cx);
        store.update(cx, |store, cx| store.reload_all(cx));
        store
    });
    let start = cx.background_executor().now();
    while !store.read_with(cx, |store, _| store.is_up_to_date()) {
        if cx.background_executor().now() - start >= LOAD_WAIT {
            return Err(anyhow!(
                "Feather still reads the run configurations. Try again later."
            ));
        }
        cx.background_executor().timer(POLL_INTERVAL).await;
    }
    Ok(store.read_with(cx, |store, _| {
        let configurations = store
            .entries()
            .filter(|entry| entry.id.worktree_id == place.path.worktree_id)
            .map(found_configuration)
            .collect::<Vec<_>>();
        let mut answer = json!({
            "folder": store
                .root_path(place.path.worktree_id)
                .map(|path| path.display().to_string()),
            "configurations": configurations,
        });
        let problems = store.problems().collect::<Vec<_>>();
        if !problems.is_empty() {
            answer["problems"] = json!(problems);
        }
        answer
    }))
}

fn found_configuration(entry: &Entry) -> FoundConfiguration {
    let configuration = &entry.configuration;
    FoundConfiguration {
        name: configuration.name.clone(),
        r#type: configuration.kind.map_or_else(
            || configuration.type_id.clone(),
            |kind| kind.display_name().to_string(),
        ),
        folder: configuration.folder.clone(),
        stored_in: entry.id.place.name().to_string(),
        fields: main_fields(configuration),
        // The values can be secrets.
        environment_variables: configuration
            .environment
            .variables
            .iter()
            .map(|(name, _)| name.clone())
            .collect(),
        starts: configuration.members.iter().map(reference_name).collect(),
        before_launch: configuration
            .before_launch
            .iter()
            .filter_map(|step| match step {
                BeforeLaunchStep::RunConfiguration(reference) => Some(reference_name(reference)),
                BeforeLaunchStep::Task(label) => Some(format!("task {label}")),
                BeforeLaunchStep::DoneByTool => None,
                BeforeLaunchStep::Unknown(step) => Some(step.name.clone()),
            })
            .collect(),
        note: match (configuration.kind, configuration.obstacle) {
            (None, _) => Some("Feather cannot run this type.".to_string()),
            (_, Some(obstacle)) => Some(obstacle.to_string()),
            _ => None,
        },
    }
}

fn reference_name(reference: &ConfigurationReference) -> String {
    reference.name.clone()
}

/// What the user can see in the dialog, apart from switches and choices that are as usual.
fn main_fields(configuration: &RunConfiguration) -> BTreeMap<&'static str, String> {
    configuration
        .kind
        .map(RunConfigurationKind::fields)
        .unwrap_or_default()
        .iter()
        .filter(|field| !field.label.is_empty())
        .filter_map(|field| {
            let value = configuration.value(field.name);
            let is_usual = value == field.default
                && matches!(field.format, FieldFormat::Toggle | FieldFormat::Choice(_));
            if value.is_empty() || is_usual {
                return None;
            }
            let value = match value.char_indices().nth(LONGEST_VALUE) {
                Some((end, _)) => format!("{}…", &value[..end]),
                None => value.to_string(),
            };
            Some((field.label, value))
        })
        .collect()
}
