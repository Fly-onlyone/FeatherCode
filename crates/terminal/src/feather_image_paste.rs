//! Feather: the key with which the program in a terminal takes an image from the clipboard.

use std::{ffi::OsStr, path::Path};

use collections::HashSet;
use gpui::{AppContext as _, Context};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::Terminal;

const CTRL_V: &[u8] = b"\x16";
const ALT_V: &[u8] = b"\x1bv";

impl Terminal {
    /// Lets the program take the image from the clipboard itself, which a terminal cannot carry.
    /// Every agent listens to Ctrl+V for that, only Claude Code listens to Alt+V on Windows.
    pub fn forward_image_paste(&mut self, cx: &mut Context<Self>) {
        let shell = self
            .pid_getter()
            .filter(|_| cfg!(windows))
            .map(|getter| getter.fallback_pid());
        let Some(shell) = shell else {
            self.input(CTRL_V);
            return;
        };
        cx.spawn(async move |this, cx| {
            let runs_claude_code = cx
                .background_spawn(async move { runs_claude_code(shell) })
                .await;
            let key = if runs_claude_code { ALT_V } else { CTRL_V };
            this.update(cx, |this, _| this.input(key)).ok();
        })
        .detach();
    }
}

fn runs_claude_code(shell: Pid) -> bool {
    let refresh_kind = ProcessRefreshKind::nothing().without_tasks();
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind);
    let family = family(
        shell,
        system
            .processes()
            .iter()
            .filter_map(|(id, process)| Some((*id, process.parent()?, process.start_time())))
            .collect(),
        system.process(shell).map_or(0, |shell| shell.start_time()),
    );

    let mut interpreters = Vec::new();
    for id in family {
        let Some(process) = system.process(id) else {
            continue;
        };
        if is_program(process.name(), &["claude"]) {
            return true;
        }
        if is_program(process.name(), &["node", "bun"]) {
            interpreters.push(id);
        }
    }
    if interpreters.is_empty() {
        return false;
    }
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&interpreters),
        true,
        refresh_kind.with_cmd(UpdateKind::Always),
    );
    interpreters.iter().any(|id| {
        system.process(*id).is_some_and(|process| {
            process
                .cmd()
                .iter()
                .any(|argument| argument.to_string_lossy().contains("claude-code"))
        })
    })
}

/// A process with all that it started, and what those started. Windows gives the number of a
/// process that has ended to another one, so a child is never older than its parent.
fn family(first: Pid, processes: Vec<(Pid, Pid, u64)>, first_start: u64) -> HashSet<Pid> {
    let mut family = HashSet::from_iter([first]);
    let mut parents = vec![(first, first_start)];
    while let Some((parent, parent_start)) = parents.pop() {
        for (id, parent_of_it, start) in &processes {
            if *parent_of_it == parent && *start >= parent_start && family.insert(*id) {
                parents.push((*id, *start));
            }
        }
    }
    family
}

fn is_program(name: &OsStr, programs: &[&str]) -> bool {
    Path::new(name).file_stem().is_some_and(|stem| {
        programs
            .iter()
            .any(|program| stem.eq_ignore_ascii_case(program))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_family_has_no_process_with_a_reused_number() {
        let id = Pid::from_u32;
        let processes = vec![
            (id(2), id(1), 10),
            (id(3), id(2), 11),
            (id(4), id(3), 11),
            // Started before the process that has the number of its parent now.
            (id(5), id(2), 9),
            (id(6), id(5), 12),
            (id(7), id(9), 12),
        ];
        assert_eq!(
            family(id(1), processes, 10),
            HashSet::from_iter([id(1), id(2), id(3), id(4)])
        );
    }

    #[cfg(windows)]
    #[test]
    #[allow(clippy::disallowed_methods, reason = "a test may wait")]
    fn claude_code_is_found_below_the_shell() {
        let shell = Pid::from_u32(std::process::id());
        assert!(!runs_claude_code(shell));

        let directory = tempfile::tempdir().unwrap();
        let program = directory.path().join("claude.exe");
        std::fs::copy(r"C:\Windows\System32\cmd.exe", &program).unwrap();
        // It waits for its input, which stays open.
        let mut claude = std::process::Command::new(&program)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let is_found = runs_claude_code(shell);
        claude.kill().unwrap();
        claude.wait().unwrap();
        assert!(is_found);
    }
}
