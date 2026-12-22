use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use base64::Engine as _;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use encoding_rs::Encoding;
use feather_http::{
    HttpError, JsonPath, Scopes, ScriptOutcome, ScriptRun, TemplatePart, TestResult, VariableMap,
    template_parts,
};
use rquickjs::function::IntoJsFunc;
use rquickjs::{Ctx, Exception, FromJs, Function, IntoJs, Object, TypedArray, Value};
use serde_json::json;

use crate::clock::Clock;
use crate::runner::explain;
use crate::sources::{Location, Sources};
use crate::{ScriptLimits, crypto};

/// The memory limit of QuickJS does not count what is kept here.
const MAXIMUM_LOG: usize = 4 * 1024 * 1024;
const MAXIMUM_VARIABLES: usize = 64 * 1024 * 1024;

/// What the functions of a script work on. It stays for all scripts of a run, while each of them
/// gets a new engine.
pub(crate) struct Host {
    pub run: ScriptRun,
    pub limits: ScriptLimits,
    pub clock: Arc<Clock>,
    pub sources: RefCell<Sources>,
    /// The text of the modules that were found and are not loaded yet, by their labels.
    pub modules: RefCell<HashMap<String, String>>,
    /// The script called `client.exit()`, so the engine has to stop.
    pub is_exiting: Cell<bool>,
    /// Why an `import` failed, with its place, because QuickJS does not know the place.
    pub import_problem: RefCell<Option<(String, Location)>>,
    /// The text of the response, or why there is none.
    body: Result<String, String>,
    started: Instant,
    data: RefCell<HostData>,
}

struct HostData {
    /// The variables as the scripts have changed them.
    scopes: Scopes,
    outcome: ScriptOutcome,
    log_length: usize,
    running_test: Option<String>,
    variable_sizes: HashMap<(Scope, String), usize>,
    variables_length: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Scope {
    Environment,
    Global,
    File,
    Request,
}

impl Scope {
    fn parse(name: &str) -> Result<Self, String> {
        match name {
            "environment" => Ok(Self::Environment),
            "global" => Ok(Self::Global),
            "file" => Ok(Self::File),
            "request" => Ok(Self::Request),
            _ => Err(format!("there are no {name} variables")),
        }
    }
}

impl HostData {
    fn variables(&mut self, scope: Scope) -> Result<&mut VariableMap, String> {
        match scope {
            Scope::Global => Ok(&mut self.scopes.globals.variables),
            Scope::Request => Ok(&mut self.scopes.request),
            Scope::Environment | Scope::File => {
                Err("a script can't change these variables".to_string())
            }
        }
    }

    /// Counts what is stored under a name, and refuses more than the limit.
    fn reserve(&mut self, scope: Scope, name: &str, size: usize) -> Result<(), String> {
        let key = (scope, name.to_string());
        let known = self.variable_sizes.get(&key).copied().unwrap_or(0);
        let length = self.variables_length - known + size;
        if length > MAXIMUM_VARIABLES {
            return Err(format!(
                "The variables of a script can hold up to {} MB.",
                MAXIMUM_VARIABLES / (1024 * 1024)
            ));
        }
        self.variables_length = length;
        self.variable_sizes.insert(key, size);
        Ok(())
    }
}

impl Host {
    pub fn new(
        run: ScriptRun,
        body: Result<String, String>,
        limits: ScriptLimits,
        clock: Arc<Clock>,
    ) -> Self {
        let scopes = run.scopes.clone();
        Self {
            run,
            limits,
            clock,
            sources: RefCell::default(),
            modules: RefCell::default(),
            is_exiting: Cell::new(false),
            import_problem: RefCell::default(),
            body,
            started: Instant::now(),
            data: RefCell::new(HostData {
                scopes,
                outcome: ScriptOutcome::default(),
                log_length: 0,
                running_test: None,
                variable_sizes: HashMap::new(),
                variables_length: 0,
            }),
        }
    }

    /// Forgets what belongs to the engine of the script before.
    pub fn start_script(&self) {
        *self.sources.borrow_mut() = Sources::default();
        self.modules.borrow_mut().clear();
        *self.import_problem.borrow_mut() = None;
    }

    pub fn outcome(&self) -> ScriptOutcome {
        let data = self.data.borrow();
        ScriptOutcome {
            globals: data.scopes.globals.clone(),
            request_variables: data.scopes.request.clone(),
            ..data.outcome.clone()
        }
    }

    /// Whether the scripts after this one are left out.
    pub fn is_finished(&self) -> bool {
        let data = self.data.borrow();
        data.outcome.error.is_some() || data.outcome.has_exited
    }

    /// Whether QuickJS has to stop now. It asks in between the steps of a script.
    pub fn should_stop(&self) -> bool {
        self.is_exiting.get() || self.clock.stop_reason().is_some()
    }

    /// Notes the first error of the run.
    pub fn fail(&self, text: &str, location: Option<Location>) {
        let mut data = self.data.borrow_mut();
        if data.outcome.error.is_some() {
            return;
        }
        data.outcome.error = Some(match &location {
            Some(location) => location.describe(text),
            None => text.to_string(),
        });
        data.outcome.error_place = location
            .or_else(|| self.sources.borrow().start())
            .map(|location| location.place);
    }

    pub fn end_test(&self, failure: Option<String>) {
        let mut data = self.data.borrow_mut();
        if let Some(name) = data.running_test.take() {
            data.outcome.tests.push(TestResult { name, failure });
        }
    }

    fn log(&self, text: String) {
        let mut data = self.data.borrow_mut();
        if data.log_length > MAXIMUM_LOG {
            return;
        }
        data.log_length += text.len();
        let line = if data.log_length > MAXIMUM_LOG {
            format!(
                "The log is longer than {} MB, the rest is left out.",
                MAXIMUM_LOG / (1024 * 1024)
            )
        } else {
            text
        };
        data.outcome.log.push(line);
    }

    fn get(&self, scope: Scope, name: &str) -> Option<serde_json::Value> {
        let data = self.data.borrow();
        let scopes = &data.scopes;
        match scope {
            Scope::Global => scopes.globals.variables.get(name).cloned(),
            Scope::Request => scopes.request.get(name).cloned(),
            Scope::File => self
                .run
                .file_variable(name, scopes)
                .map(serde_json::Value::String),
            Scope::Environment => scopes
                .environment
                .variables
                .get(name)
                .map(|value| self.expand(value, scopes)),
        }
    }

    /// Replaces the variables in a value of an environment file.
    fn expand(&self, value: &serde_json::Value, scopes: &Scopes) -> serde_json::Value {
        match value {
            serde_json::Value::String(text) if text.contains("{{") => {
                let expanded = self.run.substitute(text, scopes);
                serde_json::Value::String(expanded.unwrap_or_else(|| text.clone()))
            }
            serde_json::Value::Array(values) => values
                .iter()
                .map(|value| self.expand(value, scopes))
                .collect(),
            serde_json::Value::Object(values) => values
                .iter()
                .map(|(name, value)| (name.clone(), self.expand(value, scopes)))
                .collect(),
            _ => value.clone(),
        }
    }

    fn set(&self, scope: Scope, name: String, json: &str) -> Result<(), String> {
        let value = parse_json(json)?;
        let mut data = self.data.borrow_mut();
        data.reserve(scope, &name, name.len() + json.len())?;
        data.variables(scope)?.insert(name, value);
        Ok(())
    }

    fn remove(&self, scope: Scope, name: &str) -> Result<(), String> {
        let mut data = self.data.borrow_mut();
        data.reserve(scope, name, 0)?;
        // The order of the other variables stays the same.
        data.variables(scope)?.shift_remove(name);
        Ok(())
    }

    fn remove_all(&self, scope: Scope) -> Result<(), String> {
        let mut data = self.data.borrow_mut();
        data.variables(scope)?.clear();
        let mut freed = 0;
        data.variable_sizes.retain(|(known, _), size| {
            let is_kept = *known != scope;
            if !is_kept {
                freed += *size;
            }
            is_kept
        });
        data.variables_length -= freed;
        Ok(())
    }

    fn is_empty(&self, scope: Scope) -> Result<bool, String> {
        Ok(self.data.borrow_mut().variables(scope)?.is_empty())
    }

    fn set_header(&self, name: String, value: Option<String>) -> Result<(), String> {
        let mut data = self.data.borrow_mut();
        let size = value.as_ref().map_or(0, |value| name.len() + value.len());
        // A header is counted like a variable with a name that no script can use.
        data.reserve(Scope::File, &name.to_ascii_lowercase(), size)?;
        let headers = &mut data.scopes.globals.headers;
        headers.retain(|(known, _)| !known.eq_ignore_ascii_case(&name));
        if let Some(value) = value {
            headers.push((name, value));
        }
        Ok(())
    }

    /// Replaces the variables that are known and leaves the others as they are written.
    fn substitute(&self, text: &str) -> String {
        let data = self.data.borrow();
        template_parts(text)
            .into_iter()
            .map(|part| match part {
                TemplatePart::Text(range) => text[range].to_string(),
                TemplatePart::Expression { outer, .. } => {
                    let written = &text[outer];
                    self.run
                        .substitute(written, &data.scopes)
                        .unwrap_or_else(|| written.to_string())
                }
            })
            .collect()
    }

    fn evaluate(&self, expression: &str) -> Result<String, String> {
        let data = self.data.borrow();
        match self.run.evaluate(expression, &data.scopes) {
            Ok(value) => Ok(value.to_string()),
            Err(HttpError::Variables(problems)) => Err(problems
                .first()
                .map(|problem| {
                    if problem.message.starts_with("There is no built-in variable") {
                        format!("Feather has no built-in variable {expression}.")
                    } else {
                        problem.message.clone()
                    }
                })
                .unwrap_or_default()),
            Err(error) => Err(error.to_string()),
        }
    }

    fn describe_request(&self) -> String {
        let request = &self.run.request;
        let text = |text: &feather_http::ScriptText| json!({"raw": text.raw, "substituted": text.substituted});
        json!({
            "method": request.method,
            "url": text(&request.url),
            "body": text(&request.body),
            "headers": request
                .headers
                .iter()
                .map(|(name, value)| json!([name, value.raw, value.substituted]))
                .collect::<Vec<_>>(),
            "iteration": request.iteration,
            "templateValues": request.template_values,
        })
        .to_string()
    }

    fn describe_response(&self) -> Option<String> {
        let response = self.run.response.as_ref()?;
        let headers: Vec<_> = response
            .headers
            .iter()
            .map(|(name, value)| json!([name.as_str(), String::from_utf8_lossy(value.as_bytes())]))
            .collect();
        let description = json!({
            "status": response.status.as_u16(),
            "headers": headers,
            "mimeType": response.mime_type(),
            "charset": response.charset(),
        });
        Some(description.to_string())
    }
}

/// Bytes of a `Uint8Array`, copied on the way in and out.
struct Bytes(Vec<u8>);

impl<'js> FromJs<'js> for Bytes {
    fn from_js(_: &Ctx<'js>, value: Value<'js>) -> rquickjs::Result<Self> {
        let array = TypedArray::<u8>::from_value(value)?;
        if array.is_empty() {
            return Ok(Self(Vec::new()));
        }
        // SAFETY: the bytes are copied before any script runs again.
        let bytes = unsafe { array.as_bytes() }.map(<[u8]>::to_vec);
        bytes
            .map(Self)
            .ok_or_else(|| rquickjs::Error::new_from_js("detached array", "bytes"))
    }
}

impl<'js> IntoJs<'js> for Bytes {
    fn into_js(self, ctx: &Ctx<'js>) -> rquickjs::Result<Value<'js>> {
        // The copy lies in the memory of QuickJS, where its limit counts it.
        Ok(TypedArray::<u8>::new_copy(ctx.clone(), &self.0)?.into_value())
    }
}

/// Turns a sentence into an exception of the script.
fn throw<T>(ctx: &Ctx<'_>, result: Result<T, String>) -> rquickjs::Result<T> {
    result.map_err(|message| Exception::throw_message(ctx, &message))
}

fn define<'js, P, F>(object: &Object<'js>, name: &str, function: F) -> rquickjs::Result<()>
where
    F: IntoJsFunc<'js, P> + 'js,
{
    object.set(name, Function::new(object.ctx().clone(), function)?)
}

/// The object that `src/javascript` builds everything on.
pub(crate) fn create_kit<'js>(ctx: &Ctx<'js>, host: &Rc<Host>) -> rquickjs::Result<Object<'js>> {
    let kit = Object::new(ctx.clone())?;
    kit.set("request", host.describe_request())?;
    kit.set("response", host.describe_response())?;
    let functions = Object::new(ctx.clone())?;
    define_script_functions(&functions, host)?;
    define_variable_functions(&functions, host)?;
    define_text_functions(&functions)?;
    define_crypto_functions(&functions)?;
    kit.set("host", functions)?;
    Ok(kit)
}

fn define_script_functions<'js>(object: &Object<'js>, host: &Rc<Host>) -> rquickjs::Result<()> {
    define(object, "log", {
        let host = host.clone();
        move |text: String| host.log(text)
    })?;
    define(object, "exit", {
        let host = host.clone();
        move || {
            host.is_exiting.set(true);
            host.data.borrow_mut().outcome.has_exited = true;
        }
    })?;
    define(object, "startTest", {
        let host = host.clone();
        move |name: String| host.data.borrow_mut().running_test = Some(name)
    })?;
    define(object, "endTest", {
        let host = host.clone();
        move |failure: Option<String>, stack: String| {
            let location = host.sources.borrow().find_in_stack(&stack);
            host.end_test(failure.map(explain).map(|text| match location {
                Some(location) => location.describe(&text),
                None => text,
            }));
        }
    })?;
    define(object, "now", {
        let host = host.clone();
        move || host.started.elapsed().as_secs_f64() * 1000.0
    })?;
    define(object, "body", {
        let host = host.clone();
        move |ctx: Ctx<'js>| -> rquickjs::Result<String> { throw(&ctx, host.body.clone()) }
    })?;
    define(
        object,
        "library",
        |ctx: Ctx<'js>, name: String| -> rquickjs::Result<Function<'js>> {
            let source = throw(
                &ctx,
                library(&name).ok_or_else(|| format!("there is no library {name}")),
            )?;
            evaluate_builtin(
                &ctx,
                &name,
                &format!("(function (module, exports, require) {{{source}\n}})"),
            )
        },
    )
}

fn define_variable_functions<'js>(object: &Object<'js>, host: &Rc<Host>) -> rquickjs::Result<()> {
    define(object, "get", {
        let host = host.clone();
        move |ctx: Ctx<'js>, scope: String, name: String| -> rquickjs::Result<Option<String>> {
            let scope = throw(&ctx, Scope::parse(&scope))?;
            Ok(host.get(scope, &name).map(|value| value.to_string()))
        }
    })?;
    define(object, "set", {
        let host = host.clone();
        move |ctx: Ctx<'js>, scope: String, name: String, json: String| -> rquickjs::Result<()> {
            let scope = throw(&ctx, Scope::parse(&scope))?;
            throw(&ctx, host.set(scope, name, &json))
        }
    })?;
    define(object, "remove", {
        let host = host.clone();
        move |ctx: Ctx<'js>, scope: String, name: String| -> rquickjs::Result<()> {
            let scope = throw(&ctx, Scope::parse(&scope))?;
            throw(&ctx, host.remove(scope, &name))
        }
    })?;
    define(object, "removeAll", {
        let host = host.clone();
        move |ctx: Ctx<'js>, scope: String| -> rquickjs::Result<()> {
            let scope = throw(&ctx, Scope::parse(&scope))?;
            throw(&ctx, host.remove_all(scope))
        }
    })?;
    define(object, "isEmpty", {
        let host = host.clone();
        move |ctx: Ctx<'js>, scope: String| -> rquickjs::Result<bool> {
            let scope = throw(&ctx, Scope::parse(&scope))?;
            throw(&ctx, host.is_empty(scope))
        }
    })?;
    define(object, "setHeader", {
        let host = host.clone();
        move |ctx: Ctx<'js>, name: String, value: String| -> rquickjs::Result<()> {
            throw(&ctx, host.set_header(name, Some(value)))
        }
    })?;
    define(object, "removeHeader", {
        let host = host.clone();
        move |ctx: Ctx<'js>, name: String| -> rquickjs::Result<()> {
            throw(&ctx, host.set_header(name, None))
        }
    })?;
    define(object, "substitute", {
        let host = host.clone();
        move |text: String| host.substitute(&text)
    })?;
    define(object, "evaluate", {
        let host = host.clone();
        move |ctx: Ctx<'js>, expression: String| -> rquickjs::Result<String> {
            throw(&ctx, host.evaluate(&expression))
        }
    })?;
    define(object, "systemVariable", |name: String| -> Option<String> {
        // `std` refuses these names with a panic on some systems.
        if name.is_empty() || name.contains(['=', '\0']) {
            return None;
        }
        std::env::var(&name).ok()
    })?;
    define(
        object,
        "jsonPath",
        |ctx: Ctx<'js>, json: String, path: String| -> rquickjs::Result<String> {
            throw(&ctx, select_json(&json, &path))
        },
    )
}

fn define_text_functions<'js>(object: &Object<'js>) -> rquickjs::Result<()> {
    define(
        object,
        "encodeText",
        |ctx: Ctx<'js>, text: String, encoding: String| -> rquickjs::Result<Bytes> {
            throw(&ctx, encode_text(&text, &encoding)).map(Bytes)
        },
    )?;
    define(object, "decodeText", |bytes: Bytes| {
        String::from_utf8_lossy(&bytes.0).into_owned()
    })?;
    define(object, "toHex", |bytes: Bytes| hex::encode(bytes.0))?;
    define(
        object,
        "fromHex",
        |ctx: Ctx<'js>, text: String| -> rquickjs::Result<Bytes> {
            let bytes = hex::decode(text.trim())
                .map_err(|error| format!("this is not a hexadecimal text ({error})"));
            throw(&ctx, bytes).map(Bytes)
        },
    )?;
    define(object, "toBase64", |bytes: Bytes, is_url_safe: bool| {
        base64_engine(is_url_safe).encode(bytes.0)
    })?;
    define(
        object,
        "fromBase64",
        |ctx: Ctx<'js>, text: String, is_url_safe: bool| -> rquickjs::Result<Bytes> {
            let text: String = text.split_whitespace().collect();
            let bytes = base64_engine(is_url_safe)
                .decode(text)
                .map_err(|error| format!("this is not a Base64 text ({error})"));
            throw(&ctx, bytes).map(Bytes)
        },
    )?;
    define(object, "encodeForm", |text: String| -> String {
        url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
    })?;
    define(object, "decodeForm", |text: String| -> String {
        percent_encoding::percent_decode_str(&text.replace('+', " "))
            .decode_utf8_lossy()
            .into_owned()
    })
}

fn define_crypto_functions<'js>(object: &Object<'js>) -> rquickjs::Result<()> {
    define(
        object,
        "hash",
        |ctx: Ctx<'js>, algorithm: String, data: Bytes| -> rquickjs::Result<Bytes> {
            throw(&ctx, crypto::hash(&algorithm, &data.0)).map(Bytes)
        },
    )?;
    define(
        object,
        "hmac",
        |ctx: Ctx<'js>, algorithm: String, secret: Bytes, data: Bytes| -> rquickjs::Result<Bytes> {
            throw(&ctx, crypto::hmac(&algorithm, &secret.0, &data.0)).map(Bytes)
        },
    )?;
    define(object, "isEqual", |left: Bytes, right: Bytes| {
        crypto::is_equal(&left.0, &right.0)
    })?;
    define(
        object,
        "generateRsaKey",
        |ctx: Ctx<'js>, bits: f64| -> rquickjs::Result<Vec<Bytes>> {
            let (private, public) = throw(&ctx, crypto::generate_rsa_key(bits))?;
            Ok(vec![Bytes(private), Bytes(public)])
        },
    )?;
    define(
        object,
        "generateEcKey",
        |ctx: Ctx<'js>, curve: String| -> rquickjs::Result<Vec<Bytes>> {
            let (private, public) = throw(&ctx, crypto::generate_ec_key(&curve))?;
            Ok(vec![Bytes(private), Bytes(public)])
        },
    )?;
    define(
        object,
        "checkKey",
        |ctx: Ctx<'js>,
         kind: String,
         curve: String,
         is_private: bool,
         key: Bytes|
         -> rquickjs::Result<()> {
            throw(&ctx, crypto::check_key(&kind, &curve, is_private, &key.0))
        },
    )?;
    define(
        object,
        "keyKind",
        |ctx: Ctx<'js>, is_private: bool, key: Bytes| -> rquickjs::Result<&'static str> {
            throw(&ctx, crypto::key_kind(is_private, &key.0))
        },
    )?;
    define(
        object,
        "sign",
        |ctx: Ctx<'js>,
         scheme: String,
         hash: String,
         curve: String,
         key: Bytes,
         data: Bytes|
         -> rquickjs::Result<Bytes> {
            let signature = crypto::sign(&scheme, &hash, &curve, &key.0, &data.0);
            throw(&ctx, signature).map(Bytes)
        },
    )?;
    define(
        object,
        "verify",
        |ctx: Ctx<'js>,
         scheme: String,
         hash: String,
         curve: String,
         key: Bytes,
         signature: Bytes,
         data: Bytes|
         -> rquickjs::Result<bool> {
            let is_valid = crypto::verify(&scheme, &hash, &curve, &key.0, &signature.0, &data.0);
            throw(&ctx, is_valid)
        },
    )?;
    define(
        object,
        "encrypt",
        |ctx: Ctx<'js>,
         hash: String,
         key: Bytes,
         label: Bytes,
         data: Bytes|
         -> rquickjs::Result<Bytes> {
            throw(&ctx, crypto::encrypt(&hash, &key.0, &label.0, &data.0)).map(Bytes)
        },
    )?;
    define(
        object,
        "decrypt",
        |ctx: Ctx<'js>,
         hash: String,
         key: Bytes,
         label: Bytes,
         data: Bytes|
         -> rquickjs::Result<Bytes> {
            throw(&ctx, crypto::decrypt(&hash, &key.0, &label.0, &data.0)).map(Bytes)
        },
    )
}

/// Runs code of this crate, which is always one function in brackets.
pub(crate) fn evaluate_builtin<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    source: &str,
) -> rquickjs::Result<Function<'js>> {
    let mut options = rquickjs::context::EvalOptions::default();
    options.strict = false;
    options.filename = Some(format!("feather:{name}"));
    ctx.eval_with_options(source, options)
}

fn library(name: &str) -> Option<&'static str> {
    Some(match name {
        "conventions" => include_str!("../vendor/xmldom/lib/conventions.js"),
        "dom" => include_str!("../vendor/xmldom/lib/dom.js"),
        "dom-parser" => include_str!("../vendor/xmldom/lib/dom-parser.js"),
        "entities" => include_str!("../vendor/xmldom/lib/entities.js"),
        "errors" => include_str!("../vendor/xmldom/lib/errors.js"),
        "grammar" => include_str!("../vendor/xmldom/lib/grammar.js"),
        "index" => include_str!("../vendor/xmldom/lib/index.js"),
        "sax" => include_str!("../vendor/xmldom/lib/sax.js"),
        "xpath" => include_str!("../vendor/xpath/xpath.js"),
        _ => return None,
    })
}

fn parse_json(json: &str) -> Result<serde_json::Value, String> {
    serde_json::from_str(json).map_err(|error| {
        if error.to_string().contains("recursion limit") {
            "The value is nested too deeply.".to_string()
        } else {
            format!("This is not JSON ({error}).")
        }
    })
}

/// A path such as `$.slides[0].title`. A path that can only lead to one place gives its value,
/// or `null`. Any other path gives a list.
fn select_json(json: &str, path: &str) -> Result<String, String> {
    let value = parse_json(json)?;
    let path = path.trim();
    let steps = path.strip_prefix('$').unwrap_or(path);
    // `JsonPath` starts with the name of a variable.
    let named = if steps.is_empty() || steps.starts_with(['.', '[']) {
        format!("root{steps}")
    } else {
        format!("root.{steps}")
    };
    let parsed = JsonPath::parse(&named)
        .map_err(|message| format!("The JSONPath {path} can't be read: {message}."))?;
    let found = parsed.select(&value);
    let selected = if parsed.is_definite() {
        found.first().copied().cloned().unwrap_or_default()
    } else {
        found.into_iter().cloned().collect()
    };
    Ok(selected.to_string())
}

fn encode_text(text: &str, encoding: &str) -> Result<Vec<u8>, String> {
    let name = encoding.trim().to_ascii_lowercase().replace('_', "-");
    // `encoding_rs` follows the rules for web pages, where UTF-16 is only read.
    let is_little = match name.as_str() {
        "utf-16le" | "utf16le" => true,
        "utf-16be" | "utf16be" => false,
        "utf-16" | "utf16" => {
            let mut bytes = vec![0xfe, 0xff];
            bytes.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
            return Ok(bytes);
        }
        _ => {
            let encoding = Encoding::for_label(name.as_bytes())
                .ok_or_else(|| format!("The encoding {encoding} is not known."))?;
            let (bytes, _, has_replacements) = encoding.encode(text);
            if has_replacements {
                return Err(format!(
                    "The text has characters that {} does not have.",
                    encoding.name()
                ));
            }
            return Ok(bytes.into_owned());
        }
    };
    Ok(text
        .encode_utf16()
        .flat_map(|unit| {
            if is_little {
                unit.to_le_bytes()
            } else {
                unit.to_be_bytes()
            }
        })
        .collect())
}

/// Writes the padding, and reads with and without it.
fn base64_engine(is_url_safe: bool) -> GeneralPurpose {
    let alphabet = if is_url_safe {
        &alphabet::URL_SAFE
    } else {
        &alphabet::STANDARD
    };
    let configuration =
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent);
    GeneralPurpose::new(alphabet, configuration)
}
