use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use feather_http::{ScriptOutcome, ScriptRun, ScriptSource};
use rquickjs::context::EvalOptions;
use rquickjs::promise::PromiseState;
use rquickjs::{
    CatchResultExt as _, CaughtError, Context, Ctx, Function, Module, Object, Persistent, Promise,
    Runtime, Value,
};

use crate::ScriptLimits;
use crate::clock::Clock;
use crate::host::{Host, create_kit, evaluate_builtin};
use crate::modules::{ModuleLoader, ModuleResolver, is_typescript};
use crate::sources::{Location, has_module_syntax};

const SCRIPT_API: [(&str, &str); 3] = [
    ("api", include_str!("javascript/api.js")),
    ("web", include_str!("javascript/web.js")),
    ("crypto", include_str!("javascript/crypto.js")),
];

/// The promises that failed while nobody waits for them, with the reasons.
type Rejections = Rc<RefCell<Vec<(Persistent<Value<'static>>, Persistent<Value<'static>>)>>>;

/// Why a script did not come to its end.
enum Problem<'js> {
    Thrown(CaughtError<'js>),
    /// The script waits for a promise that nothing can settle.
    NeverEnds,
    /// The clock or `client.exit()` ended it.
    Stopped,
}

impl<'js> From<CaughtError<'js>> for Problem<'js> {
    fn from(error: CaughtError<'js>) -> Self {
        Self::Thrown(error)
    }
}

/// Runs the scripts one after another, until one fails or calls `client.exit()`.
pub(crate) fn run_scripts(
    run: ScriptRun,
    body: Result<String, String>,
    limits: ScriptLimits,
    clock: Arc<Clock>,
) -> ScriptOutcome {
    let host = Rc::new(Host::new(run, body, limits, clock));
    for script in &host.run.scripts {
        if let Err(error) = run_script(&host, script) {
            let text = match host.clock.stop_reason() {
                Some(reason) => host.clock.describe(reason),
                None => format!("The script engine can't start ({error})"),
            };
            host.fail(&text, None);
        }
        if host.is_finished() {
            break;
        }
    }
    host.outcome()
}

fn run_script(host: &Rc<Host>, script: &ScriptSource) -> rquickjs::Result<()> {
    host.start_script();
    let sources = host.run.common.iter().chain([script]).cloned().collect();
    let (label, text) = host.sources.borrow_mut().add(&script.path, sources);
    if is_typescript(&script.path) {
        host.fail(
            "This script is TypeScript, and Feather runs JavaScript only",
            None,
        );
        return Ok(());
    }

    let runtime = Runtime::new()?;
    runtime.set_memory_limit(host.limits.memory);
    runtime.set_max_stack_size(host.limits.stack);
    runtime.set_interrupt_handler(Some(Box::new({
        let host = host.clone();
        move || host.should_stop()
    })));
    runtime.set_loader(
        ModuleResolver::new(host.clone()),
        ModuleLoader::new(host.clone()),
    );
    let rejections = Rejections::default();
    runtime.set_host_promise_rejection_tracker(Some(Box::new({
        let rejections = rejections.clone();
        move |ctx, promise, reason, is_handled| {
            let mut rejections = rejections.borrow_mut();
            if is_handled {
                rejections.retain(|(known, _)| {
                    known
                        .clone()
                        .restore(&ctx)
                        .is_ok_and(|known| known != promise)
                });
            } else {
                rejections.push((
                    Persistent::save(&ctx, promise),
                    Persistent::save(&ctx, reason),
                ));
            }
        }
    })));

    let context = Context::full(&runtime)?;
    let result = context.with(|ctx| run_in_context(&ctx, host, &label, text, &rejections));
    // They must not outlive the runtime.
    rejections.borrow_mut().clear();
    result
}

fn run_in_context<'js>(
    ctx: &Ctx<'js>,
    host: &Rc<Host>,
    label: &str,
    text: String,
    rejections: &Rejections,
) -> rquickjs::Result<()> {
    let kit = create_kit(ctx, host)?;
    for (name, source) in SCRIPT_API {
        evaluate_builtin(ctx, name, source)?.call::<_, ()>((kit.clone(),))?;
    }

    let result = evaluate(ctx, label, text)
        .catch(ctx)
        .map_err(Problem::from)
        .and_then(|promise| drive(ctx, host, &kit, &promise))
        .and_then(|()| check_rejections(ctx, rejections));
    let has_ended_early = result.is_err();
    if let Err(problem) = result {
        let (text, location) = describe(ctx, host, &kit, problem);
        if let Some(text) = text {
            host.fail(&text, location);
        }
    }

    // The tests a script has made run after it, also when it ended early.
    host.is_exiting.set(false);
    if host.should_stop() {
        return Ok(());
    }
    rejections.borrow_mut().clear();
    if has_ended_early {
        kit.get::<_, Function>("dropTimers")?.call::<_, ()>(())?;
    }
    let result = kit
        .get::<_, Function>("runTests")
        .and_then(|run_tests| run_tests.call::<_, Promise>(()))
        .catch(ctx)
        .map_err(Problem::from)
        .and_then(|promise| drive(ctx, host, &kit, &promise))
        .and_then(|()| check_rejections(ctx, rejections));
    if let Err(problem) = result {
        let (text, location) = describe(ctx, host, &kit, problem);
        host.end_test(text.clone());
        if let Some(text) = text {
            host.fail(&text, location);
        }
    }
    host.is_exiting.set(false);
    Ok(())
}

fn evaluate<'js>(ctx: &Ctx<'js>, label: &str, text: String) -> rquickjs::Result<Promise<'js>> {
    if has_module_syntax(&text) {
        return Module::evaluate(ctx.clone(), label, text);
    }
    let mut options = EvalOptions::default();
    options.strict = false;
    options.promise = true;
    options.filename = Some(label.to_string());
    ctx.eval_with_options(text, options)
}

/// Runs what waits in the engine until the promise is settled and no timer is left.
fn drive<'js>(
    ctx: &Ctx<'js>,
    host: &Host,
    kit: &Object<'js>,
    promise: &Promise<'js>,
) -> Result<(), Problem<'js>> {
    let until_timer: Function = kit.get("untilTimer").catch(ctx)?;
    let fire_timer: Function = kit.get("fireTimer").catch(ctx)?;
    loop {
        if let Err(error) = ctx.drain_jobs() {
            let error = match error.into_value(ctx) {
                Ok(value) => ctx.throw(value),
                Err(error) => error,
            };
            return Err(CaughtError::from_error(ctx, error).into());
        }
        if host.should_stop() {
            return Err(Problem::Stopped);
        }
        if promise.state() == PromiseState::Rejected {
            break;
        }
        let milliseconds: f64 = until_timer.call(()).catch(ctx)?;
        if milliseconds < 0.0 {
            break;
        }
        if milliseconds > 0.0 {
            let duration = Duration::try_from_secs_f64(milliseconds / 1000.0);
            host.clock.wait(duration.unwrap_or(Duration::MAX));
            if host.should_stop() {
                return Err(Problem::Stopped);
            }
        }
        fire_timer.call::<_, ()>(()).catch(ctx)?;
    }
    match promise.result::<Value>() {
        Some(result) => {
            result.catch(ctx)?;
            Ok(())
        }
        None => Err(Problem::NeverEnds),
    }
}

/// An error in a promise that nobody waits for would get lost otherwise.
fn check_rejections<'js>(ctx: &Ctx<'js>, rejections: &Rejections) -> Result<(), Problem<'js>> {
    let first = rejections
        .borrow()
        .first()
        .map(|(_, reason)| reason.clone());
    let Some(reason) = first else {
        return Ok(());
    };
    let reason = reason.restore(ctx).catch(ctx)?;
    Err(CaughtError::from_error(ctx, ctx.throw(reason)).into())
}

/// The sentence for the user and the place. There is no sentence after `client.exit()`.
fn describe<'js>(
    ctx: &Ctx<'js>,
    host: &Host,
    kit: &Object<'js>,
    problem: Problem<'js>,
) -> (Option<String>, Option<Location>) {
    if host.is_exiting.get() {
        return (None, None);
    }
    let find =
        |stack: Option<String>| stack.and_then(|stack| host.sources.borrow().find_in_stack(&stack));
    if let Some(reason) = host.clock.stop_reason() {
        let stack = match &problem {
            Problem::Thrown(CaughtError::Exception(exception)) => exception.stack(),
            _ => None,
        };
        return (Some(host.clock.describe(reason)), find(stack));
    }
    let error = match problem {
        Problem::Stopped => return (None, None),
        Problem::NeverEnds => {
            let text = "The script waits for something that never happens";
            return (Some(text.to_string()), None);
        }
        Problem::Thrown(error) => error,
    };
    let memory = host.limits.memory / (1024 * 1024);
    let value = match error {
        CaughtError::Error(error) => return (Some(error.to_string()), None),
        CaughtError::Exception(exception) => {
            if exception.message().as_deref() == Some("out of memory") {
                let text =
                    format!("The script needs more than {memory} MB of memory and was stopped");
                return (Some(text), find(exception.stack()));
            }
            exception.into_object().into_value()
        }
        // QuickJS throws this when not even the error has room.
        CaughtError::Value(value) if value.is_null() => {
            let text =
                format!("The script threw null, or it needs more than {memory} MB of memory");
            return (Some(text), None);
        }
        CaughtError::Value(value) => value,
    };
    let described = kit
        .get::<_, Function>("describe")
        .and_then(|describe| describe.call::<_, Vec<String>>((value,)))
        .catch(ctx);
    let (text, stack) = match described {
        Ok(parts) => {
            let mut parts = parts.into_iter();
            (parts.next().unwrap_or_default(), parts.next())
        }
        Err(error) => (format!("The script failed ({error})"), None),
    };
    let mut location = find(stack);
    if location.is_none()
        && let Some((message, place)) = host.import_problem.take()
        && message == text
    {
        location = Some(place);
    }
    (Some(explain(text)), location)
}

/// Says in plain words what QuickJS means.
pub(crate) fn explain(text: String) -> String {
    if text == "RangeError: Maximum call stack size exceeded" {
        "The functions of the script call each other too deeply".to_string()
    } else {
        text
    }
}
