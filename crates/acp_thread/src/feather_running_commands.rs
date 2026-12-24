use gpui::{App, Task};
use terminal::TaskStatus;

use crate::{AcpThread, RunningCommand};

impl AcpThread {
    /// The commands that still run: in the terminals of this thread, and below the process of its
    /// agent. Several threads can share that process, and each of them reports its commands.
    pub fn running_commands(&self, cx: &App) -> Task<Vec<RunningCommand>> {
        let mut commands = self.commands_in_terminals(cx);
        let below_agent = self.connection.running_commands(cx);
        cx.background_executor().spawn(async move {
            for command in below_agent.await {
                if commands
                    .iter()
                    .all(|known| known.process_id != command.process_id)
                {
                    commands.push(command);
                }
            }
            commands
        })
    }

    /// The commands that surely belong to this thread and to no other.
    pub fn commands_in_terminals(&self, cx: &App) -> Vec<RunningCommand> {
        self.terminals
            .values()
            .filter_map(|terminal| {
                let terminal = terminal.read(cx).inner().read(cx);
                let task = terminal.task()?;
                if task.status != TaskStatus::Running {
                    return None;
                }
                Some(RunningCommand {
                    process_id: terminal.pid()?.as_u32(),
                    name: task.spawned_task.command_label.clone().into(),
                })
            })
            .collect()
    }
}
