//! Feather: a task that writes into a pipe and not into a pseudoterminal, so that its output can be
//! read on the way to the terminal. The test runner needs it: a pseudoterminal gives a screen, on
//! which long lines are cut and old ones are gone.

use crate::{
    PtyEvent, SubprocessHandle, TaskState, TaskStatus, Terminal, TerminalBackendEvent,
    TerminalBuilder, TerminalMode, TerminalModeKind,
    alacritty::{AlacrittyTermLock, OutputParser, RegexSearches},
    convert_lf_to_crlf,
};
use anyhow::{Context as _, Result};
use collections::HashMap;
use gpui::{Context, Task};
use std::{
    io::{ErrorKind, Read as _},
    path::PathBuf,
    process::{ExitStatus, Stdio},
    sync::Arc,
    time::Duration,
};
use task::SpawnInTerminal;

const STATUS_INTERVAL: Duration = Duration::from_millis(20);

/// Gets the output as it comes and gives what the terminal shows of it. It is called once more, with
/// nothing, when the output has ended.
pub type OutputFilter = Box<dyn FnMut(&[u8]) -> Vec<u8> + Send>;

impl TerminalMode {
    /// A task like that of [`TerminalMode::task`], without input. Its standard output and its error
    /// output go through `filter` in the order in which the program wrote them.
    pub fn filtered_task(spawned_task: SpawnInTerminal, filter: OutputFilter) -> Self {
        let (completion_tx, completion_rx) = async_channel::bounded(1);
        Self(TerminalModeKind::Task {
            state: TaskState {
                status: TaskStatus::Running,
                completion_rx,
                spawned_task,
            },
            completion_tx,
            output_filter: Some(filter),
        })
    }
}

impl TerminalBuilder {
    /// Makes the paths in the output of a display-only terminal links, as in every other one.
    pub fn with_path_links(mut self, regexes: Vec<String>, timeout: Duration) -> Self {
        self.terminal.hyperlink_regex_searches = RegexSearches::new(&regexes, timeout);
        self.terminal.template.path_hyperlink_regexes = regexes;
        self.terminal.template.path_hyperlink_timeout = timeout;
        self
    }
}

impl Terminal {
    /// Shows other output in a display-only terminal. Relative paths in it start at `directory`.
    pub fn show_output(
        &mut self,
        output: &[u8],
        directory: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        self.replace_display_output(output, cx)?;
        self.output_directory = directory;
        self.reset_cwd_history();
        Ok(())
    }
}

/// Starts the program with one pipe for both kinds of output, which keeps their order.
pub(crate) fn spawn_filtered(
    program: &str,
    arguments: &[String],
    environment: &HashMap<String, String>,
    working_directory: Option<PathBuf>,
    mut filter: OutputFilter,
    term: Arc<AlacrittyTermLock>,
    events_tx: futures::channel::mpsc::UnboundedSender<PtyEvent>,
) -> Result<SubprocessHandle> {
    let mut command = util::command::new_std_command(program);
    command.args(arguments);
    command.envs(environment);
    if let Some(directory) = &working_directory {
        command.current_dir(directory);
    }
    let (mut reader, writer) = std::io::pipe().context("no pipe for the output")?;
    let error_writer = writer.try_clone().context("no pipe for the output")?;
    let child = util::process::Child::spawn(
        command,
        Stdio::null(),
        Stdio::from(writer),
        Stdio::from(error_writer),
    )?;
    let child = Arc::new(parking_lot::Mutex::new(Some(child)));

    // A thread, because the pipe can only be read by waiting for it.
    std::thread::Builder::new()
        .name("test-output".to_string())
        .spawn({
            let child = child.clone();
            move || {
                let mut processor = OutputParser::new();
                let mut previous_byte_was_cr = false;
                let mut show = |output: Vec<u8>| {
                    if output.is_empty() {
                        return;
                    }
                    let converted = convert_lf_to_crlf(&output, &mut previous_byte_was_cr);
                    processor.advance(&mut term.lock(), &converted);
                    events_tx
                        .unbounded_send(PtyEvent::Event(TerminalBackendEvent::Wakeup, 0))
                        .ok();
                };
                let mut buffer = [0u8; 8192];
                loop {
                    match reader.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(count) => show(filter(buffer.get(..count).unwrap_or_default())),
                        Err(error) if error.kind() == ErrorKind::Interrupted => {}
                        Err(error) => {
                            log::warn!("failed to read the output of a task: {error}");
                            break;
                        }
                    }
                }
                show(filter(&[]));
                let event = match wait_for_exit(&child) {
                    Some(status) => TerminalBackendEvent::ChildExit(status),
                    None => TerminalBackendEvent::Exit,
                };
                // Dropping it ends what the program left running, as closing its tab does.
                child.lock().take();
                events_tx.unbounded_send(PtyEvent::Event(event, 0)).ok();
            }
        })
        .context("no thread for the output")?;

    Ok(SubprocessHandle {
        child,
        _reader: Task::ready(()),
    })
}

fn wait_for_exit(child: &parking_lot::Mutex<Option<util::process::Child>>) -> Option<ExitStatus> {
    loop {
        let status = child.lock().as_mut()?.try_status();
        match status {
            Ok(Some(status)) => return Some(status),
            Ok(None) => std::thread::sleep(STATUS_INTERVAL),
            Err(error) => {
                log::warn!("failed to get the exit status of a task: {error}");
                return None;
            }
        }
    }
}
