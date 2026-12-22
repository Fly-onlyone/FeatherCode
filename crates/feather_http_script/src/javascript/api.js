// What a script finds as `client`, `request`, `response`, `console` and the global functions.
// Rust calls this function before the script starts. Everything that leaves the engine goes
// through `kit.host`, and no script can reach that object.
(function (kit) {
  "use strict";

  const { parse, stringify } = JSON;

  // An error that Rust makes has no stack. A new one has, so that it can be shown at its place.
  const native = {};
  for (const name of Object.keys(kit.host)) {
    const call = kit.host[name];
    native[name] = (...values) => {
      try {
        return call(...values);
      } catch (error) {
        throw new Error(error.message);
      }
    };
  }
  kit.native = native;

  const text = (value) => String(value).toWellFormed();
  kit.text = text;

  const define = (name, value) => {
    Object.defineProperty(globalThis, name, { value, writable: true, configurable: true });
  };
  kit.define = define;

  const defineGetter = (name, get) => {
    Object.defineProperty(globalThis, name, { get, set: (value) => define(name, value), configurable: true });
  };

  const unavailable = (name, reason) => new Error(`${name} isn't available in Feather${reason ? `: ${reason}` : ""}.`);
  kit.unavailable = unavailable;

  // Values as text and as JSON

  // `web.js` replaces these when a document was made.
  kit.isNode = () => false;
  kit.isNodeList = () => false;
  kit.nodeText = () => "";

  function replacer(_key, value) {
    if (typeof value === "string") {
      return value.toWellFormed();
    }
    if (typeof value === "bigint") {
      return String(value);
    }
    if (value === null || typeof value !== "object") {
      return value;
    }
    if (kit.isNode(value)) {
      return kit.nodeText(value);
    }
    if (kit.isNodeList(value)) {
      return Array.from(value);
    }
    if (value instanceof ArrayBuffer) {
      return Array.from(new Uint8Array(value));
    }
    if (ArrayBuffer.isView(value) && !(value instanceof DataView)) {
      return Array.from(value);
    }
    if (value instanceof Map) {
      return Object.fromEntries(value);
    }
    if (value instanceof Set) {
      return Array.from(value);
    }
    if (value instanceof Error) {
      return describe(value).text;
    }
    if (value instanceof kit.URLSearchParams) {
      return value.toString();
    }
    return value;
  }

  // The value for a variable. A document becomes its text.
  function toJson(value, where) {
    if (typeof value === "function" || typeof value === "symbol") {
      throw new TypeError(`${where}: a variable can't hold a ${typeof value}`);
    }
    let json;
    try {
      json = stringify(value, replacer);
    } catch (error) {
      if (error instanceof TypeError && /circular/i.test(error.message)) {
        throw new TypeError(`${where}: the value contains itself, so a variable can't hold it`);
      }
      throw error;
    }
    return json === undefined ? "null" : json;
  }
  kit.toJson = toJson;

  const fromJson = (json) => (json === undefined || json === null ? null : parse(json));
  kit.fromJson = fromJson;

  const isPrimitive = (value) => value === null || typeof value !== "object";

  function format(value) {
    if (typeof value === "string") {
      return value.toWellFormed();
    }
    if (isPrimitive(value)) {
      return text(value);
    }
    if (kit.isNode(value)) {
      return kit.nodeText(value);
    }
    if (value instanceof Error) {
      return describe(value).text;
    }
    if (value instanceof kit.URLSearchParams) {
      return value.toString();
    }
    try {
      const isShort = Array.isArray(value) && value.every(isPrimitive);
      return stringify(value, replacer, isShort ? undefined : 2) ?? text(value);
    } catch (error) {
      if (error instanceof TypeError && /circular/i.test(error.message)) {
        return "[an object that contains itself]";
      }
      throw error;
    }
  }

  const log = (...values) => {
    native.log(values.map(format).join(" "));
  };

  class AssertionError extends Error {
    constructor(message) {
      super(message);
      this.name = "AssertionError";
    }
  }

  // The text of anything that was thrown, and its stack for the place.
  function describe(error) {
    if (!(error instanceof Error)) {
      return { text: isPrimitive(error) ? text(error) : format(error), stack: "", isAssertion: false };
    }
    const name = text(error.name || "Error");
    const message = text(error.message ?? "");
    const isPlain = error instanceof AssertionError || name === "Error";
    return {
      text: message === "" ? name : isPlain ? message : `${name}: ${message}`,
      stack: typeof error.stack === "string" ? error.stack.toWellFormed() : "",
      isAssertion: error instanceof AssertionError,
    };
  }
  kit.describe = (error) => {
    const { text, stack } = describe(error);
    return [text, stack];
  };

  // Timers

  let timers = [];
  let lastTimer = 0;

  function setTimeout(callback, delay = 0, ...values) {
    if (typeof callback !== "function") {
      throw new TypeError("setTimeout() needs a function");
    }
    const milliseconds = Number(delay);
    lastTimer += 1;
    timers.push({ id: lastTimer, due: native.now() + (milliseconds > 0 ? milliseconds : 0), callback, values });
    return lastTimer;
  }

  function clearTimeout(id) {
    timers = timers.filter((timer) => timer.id !== id);
  }

  const nextTimer = () => timers.reduce((first, timer) => (first && first.due <= timer.due ? first : timer), null);

  // The milliseconds until a timer is due, or -1 without one.
  kit.untilTimer = () => {
    const timer = nextTimer();
    return timer ? Math.max(0, timer.due - native.now()) : -1;
  };

  kit.dropTimers = () => {
    timers = [];
  };

  kit.fireTimer = () => {
    const timer = nextTimer();
    if (timer) {
      clearTimeout(timer.id);
      timer.callback(...timer.values);
    }
  };

  define("setTimeout", setTimeout);
  define("clearTimeout", clearTimeout);
  define("sleep", (milliseconds) => new Promise((resolve) => setTimeout(resolve, milliseconds)));

  // client

  const tests = [];

  kit.runTests = async () => {
    while (tests.length > 0) {
      const { name, body } = tests.shift();
      native.startTest(name);
      let failure = null;
      try {
        await body();
      } catch (error) {
        failure = describe(error);
      }
      native.endTest(failure ? failure.text : null, failure && !failure.isAssertion ? failure.stack : "");
    }
  };

  const readOnly = (kind) => () => {
    throw new Error(`A script can't change ${kind} variables.`);
  };

  const globalVariables = {
    set: (name, value) => native.set("global", text(name), toJson(value, "client.global.set()")),
    get: (name) => fromJson(native.get("global", text(name))),
    isEmpty: () => native.isEmpty("global"),
    clear: (name) => native.remove("global", text(name)),
    clearAll: () => native.removeAll("global"),
    headers: {
      set(name, value) {
        if (value === null || value === undefined) {
          native.removeHeader(text(name));
        } else {
          native.setHeader(text(name), text(value));
        }
      },
      clear: (name) => native.removeHeader(text(name)),
    },
  };

  const requestVariables = {
    set: (name, value) => native.set("request", text(name), toJson(value, "request.variables.set()")),
    get: (name) => fromJson(native.get("request", text(name))),
    isEmpty: () => native.isEmpty("request"),
    clear: (name) => native.remove("request", text(name)),
    clearAll: () => native.removeAll("request"),
  };

  const environment = {
    get: (name) => fromJson(native.get("environment", text(name))),
    set: readOnly("environment"),
  };

  define("client", {
    test(name, body) {
      if (typeof body !== "function") {
        throw new TypeError("client.test() needs a name and a function");
      }
      tests.push({ name: text(name), body });
    },
    assert(condition, message) {
      if (!condition) {
        throw new AssertionError(message === undefined ? "The assertion failed" : format(message));
      }
    },
    log,
    exit() {
      native.exit();
      // Rust stops the engine in this loop. An exception could be caught by the script.
      for (;;) {}
    },
    global: globalVariables,
    variables: {
      environment,
      global: globalVariables,
      file: { get: (name) => fromJson(native.get("file", text(name))), set: readOnly("in-place") },
      request: requestVariables,
    },
  });

  define("console", { log, info: log, debug: log, warn: log, error: log });

  // request

  const sent = parse(kit.request);

  // `request.url()` after the request, `request.url.getRaw()` before it. Both work in both.
  function requestText({ raw, substituted }) {
    const getSubstituted = () => substituted ?? native.substitute(raw);
    return Object.assign(() => getSubstituted(), { getRaw: () => raw, tryGetSubstituted: getSubstituted });
  }

  const requestHeaders = sent.headers.map(([name, raw, substituted]) => {
    const value = requestText({ raw, substituted });
    return {
      name,
      value,
      getRawValue: value.getRaw,
      tryGetSubstitutedValue: value.tryGetSubstituted,
    };
  });

  define("request", {
    method: sent.method,
    url: requestText(sent.url),
    body: requestText(sent.body),
    headers: {
      all: () => [...requestHeaders],
      findByName(name) {
        const wanted = text(name).toLowerCase();
        return requestHeaders.find((header) => header.name.toLowerCase() === wanted) ?? null;
      },
    },
    environment,
    variables: requestVariables,
    iteration: () => sent.iteration,
    templateValue: (index) => sent.templateValues[index] ?? null,
  });

  // response

  const isJson = (type) => /^(application|text)\/json$|\+json$/.test(type);
  const isXml = (type) => /^(application|text)\/xml$|\+xml$/.test(type);
  const isStream = (type) => /^(text\/event-stream|application\/(x-)?ndjson|application\/(x-)?jsonl(ines)?)$/.test(type);

  // A line of a stream is an object when it holds JSON.
  function streamValue(line) {
    try {
      const value = parse(line);
      return isPrimitive(value) ? line : value;
    } catch (error) {
      if (error instanceof SyntaxError) {
        return line;
      }
      throw error;
    }
  }

  function streamLines(content, type) {
    const lines = content.split(/\r\n|\n|\r/);
    if (type !== "text/event-stream") {
      return lines.filter((line) => line.trim() !== "");
    }
    return lines.filter((line) => line.startsWith("data:")).map((line) => line.slice(5).replace(/^ /, ""));
  }

  class TextStreamResponse {
    #lines;

    constructor(content, type) {
      this.#lines = streamLines(content, type);
    }

    onEachLine(subscriber, onFinish) {
      if (typeof subscriber !== "function") {
        throw new TypeError("onEachLine() needs a function");
      }
      // After the rest of the script, as it is when the lines are still on their way.
      setTimeout(() => {
        let isSubscribed = true;
        const unsubscribe = () => {
          isSubscribed = false;
        };
        for (const line of this.#lines) {
          subscriber(streamValue(line), unsubscribe);
          if (!isSubscribed) {
            break;
          }
        }
        if (typeof onFinish === "function") {
          onFinish();
        }
      }, 0);
    }

    onEachMessage() {
      throw unavailable("response.body.onEachMessage()", "this response has lines, use onEachLine()");
    }
  }

  function readBody(type) {
    const content = native.body();
    if (isStream(type)) {
      return new TextStreamResponse(content, type);
    }
    if (isJson(type)) {
      try {
        return parse(content);
      } catch (error) {
        if (!(error instanceof SyntaxError)) {
          throw error;
        }
      }
    } else if (isXml(type)) {
      return kit.parseBody(content, type) ?? content;
    }
    return content;
  }

  function readCookie(header) {
    const [pair, ...attributes] = header.split(";");
    const separator = pair.indexOf("=");
    const cookie = {
      name: (separator < 0 ? "" : pair.slice(0, separator)).trim(),
      value: pair.slice(separator + 1).trim(),
      domain: null,
      path: null,
      expires: null,
      maxAge: null,
      sameSite: null,
      secure: false,
      httpOnly: false,
    };
    for (const attribute of attributes) {
      const [name, ...rest] = attribute.split("=");
      const value = rest.join("=").trim();
      switch (name.trim().toLowerCase()) {
        case "domain":
          cookie.domain = value;
          break;
        case "path":
          cookie.path = value;
          break;
        case "expires":
          cookie.expires = value;
          break;
        case "max-age":
          cookie.maxAge = value;
          break;
        case "samesite":
          cookie.sameSite = value;
          break;
        case "secure":
          cookie.secure = true;
          break;
        case "httponly":
          cookie.httpOnly = true;
          break;
      }
    }
    return cookie;
  }

  const received = fromJson(kit.response);
  if (received) {
    const valuesOf = (name) => {
      const wanted = text(name).toLowerCase();
      return received.headers.filter(([known]) => known === wanted).map(([, value]) => value);
    };
    const cookies = () => valuesOf("set-cookie").map(readCookie);
    let body = null;
    const response = {
      status: received.status,
      contentType: { mimeType: received.mimeType, charset: received.charset },
      headers: { valueOf: (name) => valuesOf(name)[0] ?? null, valuesOf },
      cookies,
      cookiesByName: (name) => cookies().filter((cookie) => cookie.name === text(name)),
    };
    Object.defineProperty(response, "body", {
      get() {
        body ??= { value: readBody(received.mimeType ?? "") };
        return body.value;
      },
      set(value) {
        body = { value };
      },
      enumerable: true,
      configurable: true,
    });
    define("response", response);
  }

  // Built-in variables

  const dynamic = (expression) => fromJson(native.evaluate(expression));

  for (const name of ["$uuid", "$timestamp", "$isoTimestamp", "$randomInt", "$exampleServer"]) {
    defineGetter(name, () => dynamic(name));
  }

  const RANDOM_FUNCTIONS = ["integer", "float", "alphabetic", "alphanumeric", "hexadecimal"];
  const RANDOM_GROUPS = [
    "ChuckNorris",
    "address",
    "beer",
    "bool",
    "business",
    "code",
    "color",
    "commerce",
    "company",
    "crypto",
    "educator",
    "finance",
    "hacker",
    "idNumber",
    "internet",
    "lorem",
    "name",
    "number",
    "phoneNumber",
    "shakespeare",
    "superhero",
    "team",
    "university",
  ];

  // Promises and JSON ask an object for these names.
  const isAskedByEngine = (name) => typeof name !== "string" || name === "then" || name === "toJSON";

  const randomGroup = (path) =>
    new Proxy(Object.create(null), {
      get: (_target, name) => (isAskedByEngine(name) ? undefined : dynamic(`${path}.${name}`)),
    });

  define(
    "$random",
    new Proxy(Object.create(null), {
      get(_target, name) {
        if (isAskedByEngine(name)) {
          return undefined;
        }
        const expression = `$random.${name}`;
        if (name === "locale") {
          throw unavailable(expression);
        }
        if (RANDOM_GROUPS.includes(name)) {
          return randomGroup(expression);
        }
        if (!RANDOM_FUNCTIONS.includes(name)) {
          return dynamic(expression);
        }
        return (...values) => {
          if (!values.every(Number.isFinite)) {
            throw new TypeError(`${expression}() needs numbers`);
          }
          return dynamic(`${expression}(${values.join(", ")})`);
        };
      },
    }),
  );

  const systemVariable = (name) => (typeof name === "string" ? native.systemVariable(name.toWellFormed()) : undefined);
  define(
    "$env",
    new Proxy(Object.create(null), {
      get: (_target, name) => systemVariable(name),
      has: (_target, name) => systemVariable(name) !== undefined,
    }),
  );

  const signInToken = (name) => (id) => {
    const quote = text(id).includes('"') ? "'" : '"';
    const token = dynamic(`$auth.${name}(${quote}${text(id)}${quote})`);
    if (token === "") {
      throw new Error(
        `There is no token of "${text(id)}" yet. It is there after the request when the request uses {{$auth.${name}("${text(id)}")}}.`,
      );
    }
    return token;
  };
  define("$auth", { token: signInToken("token"), idToken: signInToken("idToken") });

  define("jsonPath", (value, path) => {
    const json = typeof value === "string" ? value : toJson(value, "jsonPath()");
    return fromJson(native.jsonPath(json, text(path)));
  });

  define("string2byteArray", (value) => native.encodeText(text(value), "utf-8"));
  define("Window", { btoa: globalThis.btoa, atob: globalThis.atob });

  // Functions that exist elsewhere and are left out on purpose

  const forbid = (names, reason) => {
    for (const name of names) {
      define(name, function () {
        throw unavailable(`${name}()`, reason);
      });
    }
  };
  forbid(["exec", "execFile", "execSync", "execFileSync", "spawn", "spawnSync"], "scripts can't start programs");
  forbid(["fetch", "XMLHttpRequest", "WebSocket", "EventSource"], "scripts have no network access");
  forbid(["require"], 'use import, for example import { name } from "./file.js"');
});
