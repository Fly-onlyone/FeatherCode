//! Runs the scripts of JetBrains `.http` files in QuickJS.
//!
//! Each script gets an engine of its own on a thread of its own, so that only the variables go
//! from one script to the next. What a script can do is written in `src/javascript`. It reaches
//! the rest of the computer only through the functions in `host.rs`.

mod clock;
mod crypto;
mod host;
mod modules;
mod runner;
mod sources;

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use feather_http::{HttpError, Response, ScriptEngine, ScriptOutcome, ScriptRun};
use tokio::sync::oneshot;

use crate::clock::Clock;

/// How much one run of scripts may use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptLimits {
    /// The time in which the scripts calculate. Waiting in `sleep` and for timers does not count.
    pub running: Duration,
    /// The time in which the scripts wait.
    pub waiting: Duration,
    /// The memory of one script, in bytes.
    pub memory: usize,
    /// How deep functions can call each other, in bytes.
    pub stack: usize,
    /// The largest response body that a script can read, in bytes.
    pub body: u64,
}

impl Default for ScriptLimits {
    fn default() -> Self {
        Self {
            running: Duration::from_secs(30),
            waiting: Duration::from_secs(5 * 60),
            memory: 256 * 1024 * 1024,
            stack: 1024 * 1024,
            body: 64 * 1024 * 1024,
        }
    }
}

/// Room for the functions of this crate and of QuickJS that a script calls at its deepest point.
const EXTRA_STACK: usize = 4 * 1024 * 1024;
const CHECK_INTERVAL: Duration = Duration::from_millis(250);
/// QuickJS looks at the clock between two steps of a script. A single step can take long when it
/// works on a huge value, and then the thread is left alone after this time.
const PATIENCE: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Default)]
pub struct QuickJsEngine {
    limits: ScriptLimits,
}

impl QuickJsEngine {
    pub fn new(limits: ScriptLimits) -> Self {
        Self { limits }
    }
}

/// Ends the script when the future is dropped.
struct CancelOnDrop(Arc<Clock>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

#[async_trait]
impl ScriptEngine for QuickJsEngine {
    async fn run(&self, run: ScriptRun) -> Result<ScriptOutcome, HttpError> {
        let limits = self.limits.clone();
        let body = match &run.response {
            Some(response) => read_body(response, limits.body).await,
            None => Ok(String::new()),
        };
        let unfinished = ScriptOutcome {
            globals: run.scopes.globals.clone(),
            request_variables: run.scopes.request.clone(),
            ..ScriptOutcome::default()
        };

        let clock = Arc::new(Clock::new(limits.running, limits.waiting));
        let _cancel = CancelOnDrop(clock.clone());
        let (sender, mut receiver) = oneshot::channel();
        std::thread::Builder::new()
            .name("http script".to_string())
            .stack_size(limits.stack + EXTRA_STACK)
            .spawn({
                let clock = clock.clone();
                move || {
                    let outcome = runner::run_scripts(run, body, limits, clock);
                    if sender.send(outcome).is_err() {
                        log::debug!("nobody waits for the outcome of a script any more");
                    }
                }
            })
            .map_err(|error| HttpError::Script(format!("it can't get a thread ({error})")))?;

        loop {
            match tokio::time::timeout(CHECK_INTERVAL, &mut receiver).await {
                Ok(Ok(outcome)) => return Ok(outcome),
                Ok(Err(_)) => {
                    return Ok(ScriptOutcome {
                        error: Some("The script engine stopped unexpectedly.".to_string()),
                        ..unfinished
                    });
                }
                Err(_) if clock.is_overdue(PATIENCE) => {
                    log::warn!("a script does not react and is left alone");
                    return Ok(ScriptOutcome {
                        error: Some(format!(
                            "The script ran longer than {} and does not react. What it did is not used.",
                            clock::describe_duration(self.limits.running)
                        )),
                        ..unfinished
                    });
                }
                Err(_) => {}
            }
        }
    }
}

/// The text of the body, or the sentence that a script gets when it asks for it.
async fn read_body(response: &Response, limit: u64) -> Result<String, String> {
    if response.body.len() > limit {
        return Err(format!(
            "The response body has {} MB. A script can read up to {} MB",
            response.body.len().div_ceil(1024 * 1024),
            limit / (1024 * 1024)
        ));
    }
    response
        .text(limit)
        .await
        .map_err(|error| format!("The response body can't be read ({error})"))
}
