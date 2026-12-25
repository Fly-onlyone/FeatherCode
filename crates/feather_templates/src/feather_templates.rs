//! File templates, in the form JetBrains IDEs keep them, and scratch files.

mod create;
mod popup;
pub mod scratch;
pub mod store;
pub mod template_language;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result, anyhow};
use db::kvp::KeyValueStore;
use editor::{Editor, MultiBufferOffset};
use file_icons::FileIcons;
use fs::Fs;
use gpui::{
    Action, App, Context, Entity, EntityId, Global, PromptLevel, SharedString, Task, TaskExt as _,
    Window, actions,
};
use project::{Project, WorktreeId};
use settings::LineEndingSetting;
use util::{ResultExt as _, rel_path::RelPath};
use workspace::{
    OpenOptions, OpenVisible, SaveIntent, Toast, Workspace,
    feather_user_files::{UserFileChange, user_changed_files},
    item::ItemHandle,
    notifications::{NotificationId, NotifyTaskExt as _},
};

use crate::{
    create::{CreatedFile, ParsedTemplate, apply_text_rules, create_from_template},
    popup::{AfterForm, Choice, ChoicePopup, Chosen, Form, FormField, FormOptions},
    scratch::{Scratch, ScratchLanguage},
    store::{FolderContents, Template, TemplateFolder, TemplateKey},
};

const LAST_LANGUAGE_KEY: &str = "feather-scratch-language";
const PROJECT_TEMPLATES: &str = ".idea/fileTemplates";
const ONLY_LOCAL: &str = "Scratch files are kept on this computer, not on a remote one";

actions!(
    feather_templates,
    [
        /// Creates a scratch file, which belongs to no project.
        NewScratchFile,
        /// Lists the scratch files.
        ShowScratchFiles,
        /// Saves the open file as a file template.
        SaveFileAsTemplate,
        /// Renames the selected scratch file.
        RenameScratch,
        /// Moves the selected scratch file to the recycle bin.
        DeleteScratch,
    ]
);

/// The user's templates as last read, for menus that cannot wait for the disk.
#[derive(Default)]
struct UserTemplates(FolderContents);

impl Global for UserTemplates {}

struct TemplateNotice;

pub fn init(fs: Arc<dyn Fs>, cx: &mut App) {
    refresh_user_templates(fs, cx).detach();
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace.register_action(|workspace, _: &NewScratchFile, window, cx| {
            new_scratch_file(workspace, window, cx);
        });
        workspace.register_action(|workspace, _: &ShowScratchFiles, window, cx| {
            show_scratch_files(workspace, window, cx);
        });
        workspace.register_action(|workspace, _: &SaveFileAsTemplate, window, cx| {
            save_file_as_template(workspace, window, cx);
        });
    })
    .detach();
}

pub fn refresh_user_templates(fs: Arc<dyn Fs>, cx: &App) -> Task<()> {
    cx.spawn(async move |cx| {
        if let Some(contents) = TemplateFolder::user().load(&fs).await.log_err() {
            cx.update(|cx| cx.set_global(UserTemplates(contents)));
        }
    })
}

/// The templates that "New" offers in a folder of this worktree.
pub fn template_keys(
    project: &Entity<Project>,
    worktree_id: WorktreeId,
    cx: &App,
) -> Vec<TemplateKey> {
    let project = project.read(cx);
    if !project.is_local() {
        return Vec::new();
    }
    let Some(worktree) = project.worktree_for_id(worktree_id, cx) else {
        return Vec::new();
    };
    let worktree = worktree.read(cx);
    if !worktree.root_entry().is_some_and(|entry| entry.is_dir()) {
        return Vec::new();
    }
    let project_templates = match RelPath::from_unix_str(PROJECT_TEMPLATES).log_err() {
        Some(directory) => store::listed_by_name(
            worktree
                .child_entries(directory)
                .filter(|entry| entry.is_file())
                .filter_map(|entry| entry.path.file_name()),
        ),
        None => FolderContents::default(),
    };
    let none = FolderContents::default();
    let user = cx
        .try_global::<UserTemplates>()
        .map_or(&none, |templates| &templates.0);
    store::combine(user, &project_templates)
        .into_iter()
        .map(|template| template.key)
        .collect()
}

fn notify(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    workspace.show_toast(
        Toast::new(NotificationId::unique::<TemplateNotice>(), message),
        cx,
    );
}

async fn load_template(
    fs: &Arc<dyn Fs>,
    worktree_root: &Path,
    key: &TemplateKey,
) -> Result<Template> {
    let user = TemplateFolder::user().load(fs).await?;
    let project = TemplateFolder::project(worktree_root).load(fs).await?;
    store::combine(&user, &project)
        .into_iter()
        .find(|template| template.key.id() == key.id())
        .with_context(|| format!("The template “{}” no longer exists", key.file_name()))
}

/// Asks for the name and the template's own variables, then creates and opens the file.
pub fn new_file_from_template(
    workspace: &mut Workspace,
    worktree_id: WorktreeId,
    directory: Arc<RelPath>,
    key: TemplateKey,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    let Some(worktree) = project.read(cx).worktree_for_id(worktree_id, cx) else {
        return;
    };
    let worktree_root = worktree.read(cx).abs_path();
    let fs = project.read(cx).fs().clone();
    cx.spawn_in(window, async move |workspace, cx| {
        let template = load_template(&fs, &worktree_root, &key)
            .await
            .and_then(|template| ParsedTemplate::new(&template));
        workspace.update_in(cx, |workspace, window, cx| match template {
            Ok(template) => {
                ask_for_name(workspace, worktree_id, directory, key, template, window, cx);
            }
            Err(error) => notify(workspace, format!("{error:#}"), cx),
        })
    })
    .detach_and_log_err(cx);
}

fn ask_for_name(
    workspace: &mut Workspace,
    worktree_id: WorktreeId,
    directory: Arc<RelPath>,
    key: TemplateKey,
    template: ParsedTemplate,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let variables = template.asked_variables();
    let fields = std::iter::once("Name".to_string())
        .chain(variables.iter().cloned())
        .map(|label| FormField {
            label: label.into(),
            value: String::new(),
        })
        .collect();
    let options = FormOptions {
        title: format!("New {}", key.name).into(),
        fields,
        confirm_label: "Create".into(),
        second_label: None,
    };
    let project = workspace.project().clone();
    let workspace_handle = cx.weak_entity();
    let template = Arc::new(template);
    Form::open(
        workspace,
        options,
        move |values, _, window, cx| {
            let mut values = values.into_iter();
            let name = values.next().unwrap_or_default();
            let answers: BTreeMap<String, String> = variables.iter().cloned().zip(values).collect();
            let created = create_from_template(
                &project,
                worktree_id,
                directory.clone(),
                template.clone(),
                name,
                answers,
                cx,
            );
            let workspace = workspace_handle.clone();
            window.spawn(cx, async move |_| {
                let created = created.await?;
                Ok(Box::new(move |window: &mut Window, cx: &mut App| {
                    workspace
                        .update(cx, |workspace, cx| {
                            open_created_file(workspace, created, window, cx)
                        })
                        .log_err();
                }) as AfterForm)
            })
        },
        window,
        cx,
    );
}

fn open_created_file(
    workspace: &mut Workspace,
    created: CreatedFile,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    user_changed_files(
        &project,
        UserFileChange::Created,
        vec![created.project_path.clone()],
        window.window_handle(),
        cx,
    );
    let opened = match created.excluded_path {
        Some(path) => open_outside_project(workspace, path, window, cx),
        None => workspace.open_path(created.project_path, None, true, window, cx),
    };
    let cursor = created.cursor;
    let workspace = cx.weak_entity();
    window
        .spawn(cx, async move |cx| {
            let item = opened.await?;
            if let Some(offset) = cursor {
                cx.update(|window, cx| place_cursor(item.as_ref(), offset, window, cx))?;
            }
            anyhow::Ok(())
        })
        .detach_and_notify_err(workspace, window, cx);
}

fn place_cursor(item: &dyn ItemHandle, offset: usize, window: &mut Window, cx: &mut App) {
    if let Some(editor) = item.act_as::<Editor>(cx) {
        editor.update(cx, |editor, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([MultiBufferOffset(offset)..MultiBufferOffset(offset)]);
            });
        });
    }
}

/// The action of the HTTP client, which is a crate above this one. `None` without it.
pub fn new_http_request_action(cx: &App) -> Option<Box<dyn Action>> {
    cx.build_action("feather_http::NewRequest", None).ok()
}

fn file_icon(file_name: &str, cx: &App) -> Option<SharedString> {
    FileIcons::get_icon(Path::new(file_name), cx)
}

fn new_menu_icon(label: &str, cx: &App) -> Option<SharedString> {
    match label {
        "Directory" => FileIcons::get_folder_icon(false, Path::new("folder"), cx),
        "HTTP Request" => file_icon("request.http", cx),
        _ => file_icon("file.txt", cx),
    }
}

/// The "New" list: a file, a scratch file, a directory, an HTTP request, or a file from a
/// template.
pub fn toggle_new_menu(
    workspace: &mut Workspace,
    worktree_id: WorktreeId,
    directory: Arc<RelPath>,
    new_file: Box<dyn Action>,
    new_folder: Box<dyn Action>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    refresh_user_templates(project.read(cx).fs().clone(), cx).detach();
    let keys = template_keys(&project, worktree_id, cx);
    let actions: Vec<(&'static str, Box<dyn Action>)> = [
        ("File", new_file),
        ("Scratch File", NewScratchFile.boxed_clone()),
        ("Directory", new_folder),
    ]
    .into_iter()
    .chain(new_http_request_action(cx).map(|action| ("HTTP Request", action)))
    .collect();
    let choices = actions
        .iter()
        .map(|(label, _)| Choice {
            label: (*label).into(),
            detail: SharedString::default(),
            icon: new_menu_icon(label, cx),
        })
        .chain(keys.iter().map(|key| Choice {
            label: key.name.clone().into(),
            detail: key.extension.clone().into(),
            icon: file_icon(&format!("file.{}", key.extension), cx),
        }))
        .collect();
    let workspace_handle = cx.weak_entity();
    ChoicePopup::toggle(
        workspace,
        "New",
        choices,
        false,
        move |index, _, window, cx| match actions.get(index) {
            Some((_, action)) => window.dispatch_action(action.boxed_clone(), cx),
            None => {
                if let Some(key) = keys.get(index - actions.len()) {
                    workspace_handle
                        .update(cx, |workspace, cx| {
                            new_file_from_template(
                                workspace,
                                worktree_id,
                                directory.clone(),
                                key.clone(),
                                window,
                                cx,
                            )
                        })
                        .log_err();
                }
            }
        },
        window,
        cx,
    );
}

struct OpenFile {
    file_name: String,
    content: String,
    /// The root of its project, where the file is in one on this computer.
    project_root: Option<Arc<Path>>,
}

fn active_file(workspace: &Workspace, cx: &App) -> Option<OpenFile> {
    let editor = workspace.active_item(cx)?.act_as::<Editor>(cx)?;
    let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
    let buffer = buffer.read(cx);
    let file = buffer.file()?;
    let project = workspace.project().read(cx);
    let project_root = project
        .worktree_for_id(file.worktree_id(cx), cx)
        .map(|worktree| worktree.read(cx))
        .filter(|worktree| {
            project.is_local()
                && worktree.is_visible()
                && worktree.root_entry().is_some_and(|entry| entry.is_dir())
        })
        .map(|worktree| worktree.abs_path());
    Some(OpenFile {
        file_name: file.file_name(cx).to_string(),
        content: buffer.text(),
        project_root,
    })
}

fn save_file_as_template(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(file) = active_file(workspace, cx) else {
        notify(
            workspace,
            "Open a file to save it as a template".to_string(),
            cx,
        );
        return;
    };
    let guessed = TemplateKey::from_file_name(&file.file_name);
    let (name, extension) = if guessed.name.is_empty() {
        (guessed.extension, String::new())
    } else {
        (guessed.name, guessed.extension)
    };
    let options = FormOptions {
        title: "Save File as Template".into(),
        fields: vec![
            FormField {
                label: "Name".into(),
                value: name,
            },
            FormField {
                label: "Extension".into(),
                value: extension,
            },
        ],
        confirm_label: "Save".into(),
        second_label: file
            .project_root
            .is_some()
            .then(|| "Save in Project".into()),
    };
    let fs = workspace.project().read(cx).fs().clone();
    let template = template_language::literal_template(&file.content);
    let project_root = file.project_root;
    Form::open(
        workspace,
        options,
        move |values, in_project, window, cx| {
            let key = TemplateKey::parse(
                values.first().map_or("", String::as_str),
                values.get(1).map_or("", String::as_str),
            );
            let folder = match &project_root {
                Some(root) if in_project => TemplateFolder::project(root),
                _ => TemplateFolder::user(),
            };
            let fs = fs.clone();
            let template = template.clone();
            window.spawn(cx, async move |cx| {
                let key = key.map_err(|error| anyhow!(error))?;
                folder.create(&fs, &key, &template).await?;
                cx.update(|_, cx| refresh_user_templates(fs, cx))?.await;
                Ok(Box::new(|_: &mut Window, _: &mut App| {}) as AfterForm)
            })
        },
        window,
        cx,
    );
}

fn selected_text(workspace: &Workspace, cx: &mut App) -> String {
    let Some(editor) = workspace
        .active_item(cx)
        .and_then(|item| item.act_as::<Editor>(cx))
    else {
        return String::new();
    };
    editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        let selection = editor.selections.newest_adjusted(&snapshot);
        snapshot
            .buffer_snapshot()
            .text_for_range(selection.start..selection.end)
            .collect()
    })
}

/// The C# extension names its language "CSharp".
fn shown_language_name(name: &str) -> String {
    match name {
        "CSharp" => "C#".to_string(),
        _ => name.to_string(),
    }
}

fn new_scratch_file(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let project = workspace.project().clone();
    if !project.read(cx).is_local() {
        notify(workspace, ONLY_LOCAL.to_string(), cx);
        return;
    }
    let content = selected_text(workspace, cx);
    let last_used = KeyValueStore::global(cx)
        .read_kvp(LAST_LANGUAGE_KEY)
        .log_err()
        .flatten();
    let languages = scratch::scratch_languages(project.read(cx).languages(), last_used.as_deref());
    let choices = languages
        .iter()
        .map(|language| Choice {
            label: shown_language_name(language.name.as_ref()).into(),
            detail: language.extension.clone().into(),
            icon: None,
        })
        .collect();
    let workspace_handle = cx.weak_entity();
    ChoicePopup::toggle(
        workspace,
        "New Scratch File",
        choices,
        false,
        move |index, _, window, cx| {
            if let Some(language) = languages.get(index) {
                workspace_handle
                    .update(cx, |workspace, cx| {
                        create_scratch_file(
                            workspace,
                            language.clone(),
                            content.clone(),
                            window,
                            cx,
                        );
                    })
                    .log_err();
            }
        },
        window,
        cx,
    );
}

fn create_scratch_file(
    workspace: &mut Workspace,
    language: ScratchLanguage,
    content: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let fs = workspace.project().read(cx).fs().clone();
    let database = KeyValueStore::global(cx);
    let workspace_handle = cx.weak_entity();
    cx.spawn_in(window, async move |workspace, cx| {
        let content = apply_text_rules(content, LineEndingSetting::Detect, false);
        let path =
            scratch::create_scratch(&fs, paths::scratches_dir(), &language.extension, &content)
                .await?;
        database
            .write_kvp(LAST_LANGUAGE_KEY.to_string(), language.name.to_string())
            .await
            .log_err();
        workspace
            .update_in(cx, |workspace, window, cx| {
                open_outside_project(workspace, path, window, cx)
            })?
            .await?;
        anyhow::Ok(())
    })
    .detach_and_notify_err(workspace_handle, window, cx);
}

/// Creates a scratch file with the given extension and content, and opens it.
pub fn open_new_scratch(
    workspace: &mut Workspace,
    extension: &'static str,
    content: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !workspace.project().read(cx).is_local() {
        notify(workspace, ONLY_LOCAL.to_string(), cx);
        return;
    }
    let fs = workspace.project().read(cx).fs().clone();
    let workspace_handle = cx.weak_entity();
    cx.spawn_in(window, async move |workspace, cx| {
        let content = apply_text_rules(content, LineEndingSetting::Detect, false);
        let path =
            scratch::create_scratch(&fs, paths::scratches_dir(), extension, &content).await?;
        workspace
            .update_in(cx, |workspace, window, cx| {
                open_outside_project(workspace, path, window, cx)
            })?
            .await?;
        anyhow::Ok(())
    })
    .detach_and_notify_err(workspace_handle, window, cx);
}

/// Opens a file without making it, or its folder, part of the project.
fn open_outside_project(
    workspace: &mut Workspace,
    path: PathBuf,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Result<Box<dyn ItemHandle>>> {
    workspace.open_abs_path(
        path,
        OpenOptions {
            visible: Some(OpenVisible::None),
            ..OpenOptions::default()
        },
        window,
        cx,
    )
}

fn show_scratch_files(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let fs = workspace.project().read(cx).fs().clone();
    let workspace_handle = cx.weak_entity();
    cx.spawn_in(window, async move |workspace, cx| {
        let scratches = scratch::list_scratches(&fs, paths::scratches_dir()).await?;
        workspace.update_in(cx, |workspace, window, cx| {
            toggle_scratch_list(workspace, scratches, window, cx);
        })
    })
    .detach_and_notify_err(workspace_handle, window, cx);
}

fn toggle_scratch_list(
    workspace: &mut Workspace,
    scratches: Vec<Scratch>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let choices = scratches
        .iter()
        .map(|scratch| Choice {
            label: scratch.file_name.clone().into(),
            detail: scratch.first_line.clone().into(),
            icon: None,
        })
        .collect();
    let workspace_handle = cx.weak_entity();
    ChoicePopup::toggle(
        workspace,
        "Scratch Files",
        choices,
        true,
        move |index, chosen, window, cx| {
            let Some(scratch) = scratches.get(index).cloned() else {
                return;
            };
            workspace_handle
                .update(cx, |workspace, cx| match chosen {
                    Chosen::Open => {
                        let handle = cx.weak_entity();
                        open_outside_project(workspace, scratch.path, window, cx)
                            .detach_and_notify_err(handle, window, cx);
                    }
                    Chosen::Rename => ask_for_new_name(workspace, scratch, window, cx),
                    Chosen::Delete => ask_to_delete(workspace, scratch, window, cx),
                })
                .log_err();
        },
        window,
        cx,
    );
}

/// The open tabs of a file, with whether they have unsaved changes.
fn tabs_of(workspace: &Workspace, path: &Path, cx: &App) -> Vec<(EntityId, bool)> {
    let project = workspace.project().read(cx);
    workspace
        .items(cx)
        .filter(|item| {
            item.project_path(cx)
                .and_then(|project_path| project.absolute_path(&project_path, cx))
                .is_some_and(|item_path| item_path == path)
        })
        .map(|item| (item.item_id(), item.is_dirty(cx)))
        .collect()
}

fn close_tabs(
    workspace: &mut Workspace,
    tabs: &[(EntityId, bool)],
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    for pane in workspace.panes().to_vec() {
        for (item_id, _) in tabs {
            pane.update(cx, |pane, cx| {
                pane.close_item_by_id(*item_id, SaveIntent::Skip, window, cx)
            })
            .detach_and_log_err(cx);
        }
    }
}

/// Saves what is unsaved in the tabs of a file, so that it moves along with the file.
fn save_open_buffer(
    workspace: &Workspace,
    path: &Path,
    cx: &mut Context<Workspace>,
) -> Task<Result<()>> {
    let project = workspace.project().clone();
    let buffer = workspace
        .items(cx)
        .filter_map(|item| item.project_path(cx))
        .find(|project_path| {
            project
                .read(cx)
                .absolute_path(project_path, cx)
                .is_some_and(|item_path| item_path == path)
        })
        .and_then(|project_path| project.read(cx).get_open_buffer(&project_path, cx));
    match buffer {
        Some(buffer) if buffer.read(cx).is_dirty() => {
            project.update(cx, |project, cx| project.save_buffer(buffer, cx))
        }
        _ => Task::ready(Ok(())),
    }
}

fn ask_for_new_name(
    workspace: &mut Workspace,
    scratch: Scratch,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let options = FormOptions {
        title: "Rename Scratch File".into(),
        fields: vec![FormField {
            label: "Name".into(),
            value: scratch.file_name.clone(),
        }],
        confirm_label: "Rename".into(),
        second_label: None,
    };
    let fs = workspace.project().read(cx).fs().clone();
    let workspace_handle = cx.weak_entity();
    Form::open(
        workspace,
        options,
        move |values, _, window, cx| {
            let target = scratch::renamed_scratch_path(
                &scratch.path,
                values.first().map_or("", String::as_str),
            );
            let fs = fs.clone();
            let path = scratch.path.clone();
            let workspace = workspace_handle.clone();
            window.spawn(cx, async move |cx| {
                let target = target?;
                if target != path {
                    workspace
                        .update(cx, |workspace, cx| save_open_buffer(workspace, &path, cx))?
                        .await?;
                    scratch::rename_scratch(&fs, &path, &target).await?;
                }
                Ok(Box::new(move |window: &mut Window, cx: &mut App| {
                    if target == path {
                        return;
                    }
                    workspace
                        .update(cx, |workspace, cx| {
                            let tabs = tabs_of(workspace, &path, cx);
                            if tabs.is_empty() {
                                return;
                            }
                            close_tabs(workspace, &tabs, window, cx);
                            let handle = cx.weak_entity();
                            open_outside_project(workspace, target, window, cx)
                                .detach_and_notify_err(handle, window, cx);
                        })
                        .log_err();
                }) as AfterForm)
            })
        },
        window,
        cx,
    );
}

fn ask_to_delete(
    workspace: &mut Workspace,
    scratch: Scratch,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let unsaved = tabs_of(workspace, &scratch.path, cx)
        .iter()
        .any(|(_, is_dirty)| *is_dirty);
    let answer = window.prompt(
        PromptLevel::Warning,
        &format!("Move “{}” to the recycle bin?", scratch.file_name),
        unsaved.then_some("Its unsaved changes are lost."),
        &["Move to Recycle Bin", "Cancel"],
        cx,
    );
    let fs = workspace.project().read(cx).fs().clone();
    let workspace_handle = cx.weak_entity();
    cx.spawn_in(window, async move |workspace, cx| {
        if !matches!(answer.await, Ok(0)) {
            return anyhow::Ok(());
        }
        // Found before the file is gone, and with it its place among the open files.
        let tabs =
            workspace.read_with(cx, |workspace, cx| tabs_of(workspace, &scratch.path, cx))?;
        scratch::delete_scratch(&fs, &scratch.path).await?;
        workspace.update_in(cx, |workspace, window, cx| {
            close_tabs(workspace, &tabs, window, cx);
        })
    })
    .detach_and_notify_err(workspace_handle, window, cx);
}

#[cfg(test)]
mod tests;
