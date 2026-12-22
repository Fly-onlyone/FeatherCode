// `URLSearchParams`, the DOM and XPath. xmldom and xpath are loaded when a script first needs them.
(function (kit) {
  "use strict";

  const { native, text, define } = kit;

  // URLSearchParams

  const decodeForm = (value) => native.decodeForm(value);
  const encodeForm = (value) => native.encodeForm(value);

  class URLSearchParams {
    #pairs = [];

    constructor(init = "") {
      if (init === null || typeof init !== "object") {
        this.#pairs = text(init)
          .replace(/^\?/, "")
          .split("&")
          .filter((pair) => pair !== "")
          .map((pair) => {
            const separator = pair.indexOf("=");
            return separator < 0
              ? [decodeForm(pair), ""]
              : [decodeForm(pair.slice(0, separator)), decodeForm(pair.slice(separator + 1))];
          });
        return;
      }
      const pairs = typeof init[Symbol.iterator] === "function" ? init : Object.entries(init);
      for (const pair of pairs) {
        const values = Array.from(pair);
        if (values.length !== 2) {
          throw new TypeError("URLSearchParams needs pairs of a name and a value");
        }
        this.append(values[0], values[1]);
      }
    }

    get size() {
      return this.#pairs.length;
    }

    append(name, value) {
      this.#pairs.push([text(name), text(value)]);
    }

    delete(name, value) {
      const matches = this.#matcher(name, value);
      this.#pairs = this.#pairs.filter((pair) => !matches(pair));
    }

    get(name) {
      return this.#pairs.find(this.#matcher(name))?.[1] ?? null;
    }

    getAll(name) {
      return this.#pairs.filter(this.#matcher(name)).map(([, value]) => value);
    }

    has(name, value) {
      return this.#pairs.some(this.#matcher(name, value));
    }

    set(name, value) {
      const matches = this.#matcher(name);
      const index = this.#pairs.findIndex(matches);
      if (index < 0) {
        this.append(name, value);
        return;
      }
      this.#pairs[index] = [text(name), text(value)];
      this.#pairs = this.#pairs.filter((pair, position) => position <= index || !matches(pair));
    }

    sort() {
      this.#pairs.sort(([left], [right]) => (left < right ? -1 : left > right ? 1 : 0));
    }

    forEach(callback, thisValue) {
      for (const [name, value] of this) {
        callback.call(thisValue, value, name, this);
      }
    }

    *entries() {
      for (let index = 0; index < this.#pairs.length; index += 1) {
        yield [...this.#pairs[index]];
      }
    }

    *keys() {
      for (const [name] of this.entries()) {
        yield name;
      }
    }

    *values() {
      for (const [, value] of this.entries()) {
        yield value;
      }
    }

    [Symbol.iterator]() {
      return this.entries();
    }

    toString() {
      return this.#pairs.map(([name, value]) => `${encodeForm(name)}=${encodeForm(value)}`).join("&");
    }

    #matcher(name, value) {
      const wanted = text(name);
      const wantedValue = value === undefined ? undefined : text(value);
      return ([known, knownValue]) => known === wanted && (wantedValue === undefined || knownValue === wantedValue);
    }
  }

  kit.URLSearchParams = URLSearchParams;
  define("URLSearchParams", URLSearchParams);

  // DOM

  const loaded = new Map();

  function loadModule(name) {
    const known = loaded.get(name);
    if (known) {
      return known.exports;
    }
    const module = { exports: {} };
    loaded.set(name, module);
    kit.host.library(name).call(module.exports, module, module.exports, (request) => loadModule(request.slice(2)));
    return module.exports;
  }

  let library = null;

  function loadDom() {
    if (library) {
      return library;
    }
    const dom = loadModule("index");
    const attribute = (name) => ({
      get() {
        return this.getAttribute(name) ?? "";
      },
      set(value) {
        this.setAttribute(name, text(value));
      },
      configurable: true,
    });
    Object.defineProperties(dom.Element.prototype, { id: attribute("id"), className: attribute("class") });
    dom.Document.prototype.getElementsByName = function (name) {
      const wanted = text(name);
      return Array.from(this.getElementsByTagName("*")).filter((element) => element.getAttribute("name") === wanted);
    };
    // The documentation writes it with this capital letter.
    dom.Node.prototype.isDefaultNameSpace = dom.Node.prototype.isDefaultNamespace;

    kit.isNode = (value) => value instanceof dom.Node;
    kit.isNodeList = (value) => value instanceof dom.NodeList;
    kit.nodeText = serialize;
    library = dom;
    return dom;
  }

  function serialize(node) {
    if (node.nodeType === 2) {
      return `${node.name}="${node.value}"`;
    }
    return new (loadDom().XMLSerializer)().serializeToString(node);
  }

  function parseDocument(source, type) {
    const dom = loadDom();
    const isHtml = type === "text/html";
    let problem = null;
    const onError = (level, message) => {
      if (level === "fatalError" || (level === "error" && !isHtml)) {
        problem ??= message;
      }
      if (problem !== null) {
        throw new Error(problem);
      }
    };
    try {
      return new dom.DOMParser({ onError, locator: false }).parseFromString(source, type);
    } catch (error) {
      // The parser wraps the problem in a sentence about its own workings.
      throw problem !== null && error instanceof dom.ParseError ? new dom.ParseError(problem) : error;
    }
  }

  // `null` for a body that only claims to be XML.
  kit.parseBody = (content, type) => {
    const known = ["text/xml", "application/xml", "application/xhtml+xml", "image/svg+xml"];
    try {
      return parseDocument(content, known.includes(type) ? type : "application/xml");
    } catch (error) {
      if (error instanceof loadDom().ParseError) {
        return null;
      }
      throw error;
    }
  };

  define(
    "DOMParser",
    class DOMParser {
      parseFromString(source, type) {
        try {
          return parseDocument(text(source), text(type));
        } catch (error) {
          throw error instanceof loadDom().ParseError
            ? new Error(`The text can't be read as ${text(type)}: ${error.message}`)
            : error;
        }
      }
    },
  );

  define(
    "XMLSerializer",
    class XMLSerializer {
      serializeToString(node) {
        loadDom();
        if (!kit.isNode(node)) {
          throw new TypeError("serializeToString() needs a node of a document");
        }
        return serialize(node);
      }
    },
  );

  define("xpath", (source, expression) => {
    loadDom();
    const node = kit.isNode(source) ? source : new DOMParser().parseFromString(source, "application/xml");
    // Without this only the prefixes that are declared above the node would be known.
    const root = node.documentElement ?? node;
    const resolver = { lookupNamespaceURI: (prefix) => root.lookupNamespaceURI(prefix) };
    const found = loadModule("xpath").selectWithResolver(text(expression), node, resolver);
    if (!Array.isArray(found)) {
      return found;
    }
    // The text of an attribute and of `text()`, and the node itself for an element.
    const values = found.map((item) => (item.nodeType >= 2 && item.nodeType <= 4 ? item.nodeValue : item));
    return values.length > 1 ? values : (values[0] ?? null);
  });
});
