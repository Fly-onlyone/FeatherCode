// `crypto` and `jwt`. The calculations are done in Rust.
(function (kit) {
  "use strict";

  const { native, text, define, unavailable } = kit;

  function toBytes(value, where) {
    if (value instanceof ArrayBuffer) {
      return new Uint8Array(value);
    }
    if (ArrayBuffer.isView(value)) {
      return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
    }
    if (Array.isArray(value)) {
      return Uint8Array.from(value);
    }
    throw new TypeError(`${where} needs bytes, for example a Uint8Array`);
  }

  function join(parts) {
    const joined = new Uint8Array(parts.reduce((length, part) => length + part.length, 0));
    let offset = 0;
    for (const part of parts) {
      joined.set(part, offset);
      offset += part.length;
    }
    return joined;
  }

  // Hashes

  class Digest {
    #bytes;

    constructor(bytes) {
      this.#bytes = bytes;
    }

    toHex() {
      return native.toHex(this.#bytes);
    }

    toBase64(isUrlSafe = false) {
      return native.toBase64(this.#bytes, Boolean(isUrlSafe));
    }
  }

  class Hash {
    #algorithm;
    #parts = [];

    constructor(algorithm) {
      this.#algorithm = algorithm;
    }

    updateWithText(value, encoding = "utf-8") {
      this.#parts.push(native.encodeText(text(value), text(encoding)));
      return this;
    }

    updateWithHex(value) {
      this.#parts.push(native.fromHex(text(value)));
      return this;
    }

    updateWithBase64(value, isUrlSafe = false) {
      this.#parts.push(native.fromBase64(text(value), Boolean(isUrlSafe)));
      return this;
    }

    digest() {
      return new Digest(this.calculate(this.#algorithm, join(this.#parts)));
    }

    calculate(algorithm, data) {
      return native.hash(algorithm, data);
    }
  }

  class Hmac extends Hash {
    #secret = null;

    withTextSecret(value, encoding = "utf-8") {
      this.#secret = native.encodeText(text(value), text(encoding));
      return this;
    }

    withHexSecret(value) {
      this.#secret = native.fromHex(text(value));
      return this;
    }

    withBase64Secret(value, isUrlSafe = false) {
      this.#secret = native.fromBase64(text(value), Boolean(isUrlSafe));
      return this;
    }

    calculate(algorithm, data) {
      if (this.#secret === null) {
        throw new Error("crypto.hmac needs a secret, for example with withTextSecret()");
      }
      return native.hmac(algorithm, this.#secret, data);
    }
  }

  function hashes(Kind) {
    const functions = {};
    for (const [name, algorithm] of [
      ["md5", "MD5"],
      ["sha1", "SHA-1"],
      ["sha224", "SHA-224"],
      ["sha256", "SHA-256"],
      ["sha384", "SHA-384"],
      ["sha512", "SHA-512"],
    ]) {
      functions[name] = () => new Kind(algorithm);
    }
    functions.sha3 = (bits = "256") => {
      if (!["256", "384", "512"].includes(text(bits))) {
        throw unavailable(`sha3("${text(bits)}")`, "it has 256, 384 and 512");
      }
      return new Kind(`SHA3-${text(bits)}`);
    };
    return functions;
  }

  // Keys

  const RSA = ["RSASSA-PKCS1-v1_5", "RSA-PSS", "RSA-OAEP"];
  const CURVES = { "P-256": "SHA-256", "P-384": "SHA-384", "P-521": "SHA-512" };
  const PRIVATE_USAGES = ["sign", "decrypt", "unwrapKey", "deriveKey", "deriveBits"];

  // The bytes of the keys, which a script only gets from `exportKey`.
  const keyBytes = new WeakMap();

  class CryptoKey {
    constructor(type, extractable, algorithm, usages, bytes) {
      Object.assign(this, { type, extractable, algorithm, usages });
      Object.freeze(algorithm);
      Object.freeze(usages);
      keyBytes.set(this, bytes);
      Object.freeze(this);
    }
  }

  const hashName = (hash) => {
    const name = text((typeof hash === "object" && hash !== null ? hash.name : hash) ?? "").toUpperCase();
    return name.replace(/^SHA(\d)/, "SHA-$1");
  };

  function keyAlgorithm(algorithm, where) {
    const given = typeof algorithm === "string" ? { name: algorithm } : (algorithm ?? {});
    const name = [...RSA, "ECDSA"].find((known) => known.toUpperCase() === text(given.name).toUpperCase());
    if (!name) {
      throw unavailable(`${where} with "${text(given.name)}"`);
    }
    if (name !== "ECDSA") {
      return { name, hash: { name: hashName(given.hash ?? "SHA-256") } };
    }
    const curve = text(given.namedCurve);
    if (!Object.hasOwn(CURVES, curve)) {
      throw unavailable(`${where} with the curve "${curve}"`);
    }
    return { name, namedCurve: curve };
  }

  const isRsa = (algorithm) => algorithm.name !== "ECDSA";
  const curveOf = (algorithm) => algorithm.namedCurve ?? "";

  function useKey(algorithm, key, usage, type, where) {
    if (!(key instanceof CryptoKey)) {
      throw new TypeError(`${where} needs a CryptoKey`);
    }
    const name = text(typeof algorithm === "string" ? algorithm : algorithm?.name);
    if (name.toUpperCase() !== key.algorithm.name.toUpperCase()) {
      throw new Error(`${where}: the key is for ${key.algorithm.name}, not for ${name}`);
    }
    if (key.type !== type || !key.usages.includes(usage)) {
      throw new Error(`${where} needs a ${type} key with the usage "${usage}"`);
    }
    return keyBytes.get(key);
  }

  const DIGEST_LENGTHS = { "SHA-256": 32, "SHA-384": 48, "SHA-512": 64 };

  // The hash of a signature: ECDSA names it with each call, RSA with the key.
  function signatureHash(algorithm, key, where) {
    if (!isRsa(key.algorithm)) {
      const hash = hashName(algorithm.hash);
      if (hash === "") {
        throw new TypeError(`${where} with ECDSA needs a hash, for example { name: "ECDSA", hash: "SHA-256" }`);
      }
      return hash;
    }
    const hash = key.algorithm.hash.name;
    const salt = algorithm.saltLength;
    if (key.algorithm.name === "RSA-PSS" && salt !== undefined && salt !== DIGEST_LENGTHS[hash]) {
      throw unavailable(`${where} with a salt of ${text(salt)} bytes`, `${hash} uses ${DIGEST_LENGTHS[hash]}`);
    }
    return hash;
  }

  const subtle = {
    generateKey(algorithm, extractable, usages) {
      const where = "crypto.subtle.generateKey()";
      const known = keyAlgorithm(algorithm, where);
      let pair;
      if (isRsa(known)) {
        const exponent = algorithm.publicExponent;
        if (exponent !== undefined && toBytes(exponent, where).reduce((sum, byte) => sum * 256 + byte, 0) !== 65537) {
          throw unavailable(`${where} with this publicExponent`, "it uses 65537");
        }
        known.modulusLength = Number(algorithm.modulusLength ?? 2048);
        known.publicExponent = new Uint8Array([1, 0, 1]);
        pair = native.generateRsaKey(known.modulusLength);
      } else {
        pair = native.generateEcKey(curveOf(known));
      }
      const wanted = Array.from(usages ?? [], text);
      const usagesOf = (isPrivate) => wanted.filter((usage) => PRIVATE_USAGES.includes(usage) === isPrivate);
      return {
        privateKey: new CryptoKey("private", Boolean(extractable), known, usagesOf(true), pair[0]),
        publicKey: new CryptoKey("public", true, { ...known }, usagesOf(false), pair[1]),
      };
    },

    importKey(format, keyData, algorithm, extractable, usages) {
      const where = "crypto.subtle.importKey()";
      if (format !== "pkcs8" && format !== "spki") {
        throw unavailable(`${where} with "${text(format)}"`, 'it has "pkcs8" and "spki"');
      }
      const known = keyAlgorithm(algorithm, where);
      const bytes = toBytes(keyData, where).slice();
      const isPrivate = format === "pkcs8";
      native.checkKey(isRsa(known) ? "RSA" : "EC", curveOf(known), isPrivate, bytes);
      const type = isPrivate ? "private" : "public";
      return new CryptoKey(type, Boolean(extractable), known, Array.from(usages ?? [], text), bytes);
    },

    exportKey(format, key) {
      const where = "crypto.subtle.exportKey()";
      if (format !== "pkcs8" && format !== "spki") {
        throw unavailable(`${where} with "${text(format)}"`, 'it has "pkcs8" and "spki"');
      }
      if (!(key instanceof CryptoKey)) {
        throw new TypeError(`${where} needs a CryptoKey`);
      }
      if (!key.extractable) {
        throw new Error(`${where}: this key was made with extractable = false`);
      }
      const type = format === "pkcs8" ? "private" : "public";
      if (key.type !== type) {
        throw new Error(`${where}: "${format}" is for a ${type} key`);
      }
      return keyBytes.get(key).slice().buffer;
    },

    sign(algorithm, key, data) {
      const where = "crypto.subtle.sign()";
      const bytes = useKey(algorithm, key, "sign", "private", where);
      const hash = signatureHash(algorithm, key, where);
      return native.sign(key.algorithm.name, hash, curveOf(key.algorithm), bytes, toBytes(data, where)).buffer;
    },

    verify(algorithm, key, signature, data) {
      const where = "crypto.subtle.verify()";
      const bytes = useKey(algorithm, key, "verify", "public", where);
      const hash = signatureHash(algorithm, key, where);
      return native.verify(
        key.algorithm.name,
        hash,
        curveOf(key.algorithm),
        bytes,
        toBytes(signature, where),
        toBytes(data, where),
      );
    },

    encrypt(algorithm, key, data) {
      const where = "crypto.subtle.encrypt()";
      const bytes = useKey(algorithm, key, "encrypt", "public", where);
      const label = algorithm.label === undefined ? new Uint8Array(0) : toBytes(algorithm.label, where);
      return native.encrypt(key.algorithm.hash.name, bytes, label, toBytes(data, where)).buffer;
    },

    decrypt(algorithm, key, data) {
      const where = "crypto.subtle.decrypt()";
      const bytes = useKey(algorithm, key, "decrypt", "private", where);
      const label = algorithm.label === undefined ? new Uint8Array(0) : toBytes(algorithm.label, where);
      return native.decrypt(key.algorithm.hash.name, bytes, label, toBytes(data, where)).buffer;
    },
  };
  for (const name of ["digest", "wrapKey", "unwrapKey", "deriveKey", "deriveBits"]) {
    subtle[name] = () => {
      throw unavailable(`crypto.subtle.${name}()`);
    };
  }

  define("crypto", { ...hashes(Hash), hmac: hashes(Hmac), subtle });
  define("CryptoKey", CryptoKey);

  // JSON Web Tokens

  const encodeSegment = (bytes) => native.toBase64(bytes, true).replace(/=+$/, "");
  const encodeText = (value) => native.encodeText(value, "utf-8");
  const encodeJson = (value) => encodeSegment(encodeText(kit.toJson(value, "jwt.sign()")));

  function readPem(value) {
    const match = /-----BEGIN ([A-Z0-9 ]+)-----([\s\S]*?)-----END \1-----/.exec(value);
    if (!match) {
      return null;
    }
    const [, label, content] = match;
    if (!/^(RSA |EC )?(PRIVATE|PUBLIC) KEY$/.test(label) || /^(Proc-Type|DEK-Info):/m.test(content)) {
      throw unavailable(`jwt with "${label}"`, "it reads private and public keys without a passphrase");
    }
    return { bytes: native.fromBase64(content, false), isPrivate: label.endsWith("PRIVATE KEY") };
  }

  // A secret, or a key with the algorithms it can be used for.
  function readKey(key, isPrivate, where) {
    if (key instanceof CryptoKey) {
      if ((key.type === "private") !== isPrivate) {
        throw new Error(`${where} needs a ${isPrivate ? "private" : "public"} key`);
      }
      const { name, namedCurve } = key.algorithm;
      if (name === "RSA-OAEP") {
        throw new Error(`${where}: a key for RSA-OAEP can't sign`);
      }
      const bits = namedCurve ? CURVES[namedCurve].slice(-3) : key.algorithm.hash.name.slice(-3);
      const family = { ECDSA: "ES", "RSA-PSS": "PS", "RSASSA-PKCS1-v1_5": "RS" }[name];
      const others = namedCurve ? [] : ["256", "384", "512"].map((size) => family + size);
      return { bytes: keyBytes.get(key), algorithms: [family + bits, ...others] };
    }
    if (typeof key !== "string") {
      return { bytes: toBytes(key, where), algorithms: ["HS256", "HS384", "HS512"] };
    }
    const pem = readPem(key);
    if (!pem) {
      if (key === "") {
        throw new Error(`${where} needs a secret or a key`);
      }
      return { bytes: encodeText(text(key)), algorithms: ["HS256", "HS384", "HS512"] };
    }
    if (pem.isPrivate !== isPrivate) {
      throw new Error(`${where} needs a ${isPrivate ? "private" : "public"} key`);
    }
    const kind = native.keyKind(pem.isPrivate, pem.bytes);
    const algorithms =
      kind === "RSA"
        ? ["RS256", "RS384", "RS512", "PS256", "PS384", "PS512"]
        : [{ "P-256": "ES256", "P-384": "ES384", "P-521": "ES512" }[kind]];
    return { bytes: pem.bytes, algorithms };
  }

  const SCHEMES = { RS: "RSASSA-PKCS1-v1_5", PS: "RSA-PSS", ES: "ECDSA" };
  const JWT_CURVES = { ES256: "P-256", ES384: "P-384", ES512: "P-521" };

  // `alg` was checked against the algorithms of the key before.
  function calculateSignature(alg, bytes, data) {
    const hash = `SHA-${alg.slice(2)}`;
    return alg.startsWith("HS")
      ? native.hmac(hash, bytes, data)
      : native.sign(SCHEMES[alg.slice(0, 2)], hash, JWT_CURVES[alg] ?? "", bytes, data);
  }

  function isSignatureValid(alg, bytes, signature, data) {
    const hash = `SHA-${alg.slice(2)}`;
    return alg.startsWith("HS")
      ? native.isEqual(native.hmac(hash, bytes, data), signature)
      : native.verify(SCHEMES[alg.slice(0, 2)], hash, JWT_CURVES[alg] ?? "", bytes, signature, data);
  }

  const UNITS = { s: 1, m: 60, h: 3600, d: 86400, w: 604800, y: 31557600 };

  function seconds(value, name) {
    if (typeof value === "number" && Number.isFinite(value)) {
      return value;
    }
    const match = /^(-?\d+(?:\.\d+)?)\s*([smhdwy])$/.exec(value);
    if (!match) {
      throw new Error(`jwt: ${name} is a number of seconds or a time such as "2h"`);
    }
    return Number(match[1]) * UNITS[match[2]];
  }

  function checkOptions(options, known, where) {
    for (const name of Object.keys(options)) {
      if (!known.includes(name) && options[name] !== undefined) {
        throw unavailable(`the option "${name}" of ${where}`);
      }
    }
  }

  const asList = (value) => (Array.isArray(value) ? value : [value]);

  function chooseAlgorithm(wanted, algorithms, where) {
    const alg = wanted === undefined ? algorithms[0] : text(wanted);
    if (!algorithms.includes(alg)) {
      throw new Error(`${where}: the algorithm ${alg} doesn't fit this key, it is for ${algorithms.join(", ")}`);
    }
    return alg;
  }

  function sign(payload, key, options = {}) {
    const where = "jwt.sign()";
    checkOptions(
      options,
      [
        "algorithm",
        "audience",
        "expiresIn",
        "header",
        "issuer",
        "jwtid",
        "keyid",
        "noTimestamp",
        "notBefore",
        "subject",
      ],
      where,
    );
    const { bytes, algorithms } = readKey(key, true, where);
    const alg = chooseAlgorithm(options.algorithm, algorithms, where);

    let claims = payload;
    if (typeof payload === "string") {
      claims = kit.fromJson(payload);
    } else if (payload instanceof ArrayBuffer || ArrayBuffer.isView(payload)) {
      claims = kit.fromJson(native.decodeText(toBytes(payload, where)));
    }
    if (claims === null || typeof claims !== "object" || Array.isArray(claims)) {
      throw new TypeError(`${where} needs an object as payload`);
    }
    claims = { ...claims };
    const now = Math.floor(Date.now() / 1000);
    if (!options.noTimestamp) {
      claims.iat ??= now;
    }
    const start = claims.iat ?? now;
    const claimsOfOptions = {
      exp: options.expiresIn === undefined ? undefined : Math.floor(start + seconds(options.expiresIn, "expiresIn")),
      nbf: options.notBefore === undefined ? undefined : Math.floor(start + seconds(options.notBefore, "notBefore")),
      aud: options.audience,
      iss: options.issuer,
      sub: options.subject,
      jti: options.jwtid,
    };
    for (const [name, value] of Object.entries(claimsOfOptions)) {
      if (value === undefined) {
        continue;
      }
      if (claims[name] !== undefined) {
        throw new Error(`${where}: "${name}" is in the payload and in the options`);
      }
      claims[name] = value;
    }

    const header = { alg, typ: "JWT", ...(options.header ?? {}), alg };
    if (options.keyid !== undefined) {
      header.kid = options.keyid;
    }
    const content = `${encodeJson(header)}.${encodeJson(claims)}`;
    return `${content}.${encodeSegment(calculateSignature(alg, bytes, encodeText(content)))}`;
  }

  function split(token, where) {
    const parts = text(token).split(".");
    const readPart = (part) => {
      const value = kit.fromJson(native.decodeText(native.fromBase64(part, true)));
      if (value === null || typeof value !== "object") {
        throw new Error("not an object");
      }
      return value;
    };
    try {
      if (parts.length !== 3) {
        throw new Error("a token has three parts");
      }
      return {
        header: readPart(parts[0]),
        payload: readPart(parts[1]),
        signature: parts[2],
        content: `${parts[0]}.${parts[1]}`,
      };
    } catch (error) {
      throw new Error(`${where}: this is not a JSON Web Token (${error.message})`);
    }
  }

  // Returns the payload. A token that isn't valid is an error.
  function verify(token, key, options = {}) {
    const where = "jwt.verify()";
    checkOptions(
      options,
      [
        "algorithm",
        "algorithms",
        "audience",
        "clockTolerance",
        "ignoreExpiration",
        "ignoreNotBefore",
        "issuer",
        "jwtid",
        "subject",
      ],
      where,
    );
    const { header, payload, signature, content } = split(token, where);
    const { bytes, algorithms } = readKey(key, false, where);
    const accepted = asList(options.algorithms ?? options.algorithm ?? algorithms).map(text);
    // The token names its algorithm, but only the key and the options decide what is accepted.
    if (!accepted.includes(header.alg) || !algorithms.includes(header.alg)) {
      throw new Error(`${where}: the algorithm ${text(header.alg)} of the token isn't accepted for this key`);
    }
    if (!isSignatureValid(header.alg, bytes, native.fromBase64(signature, true), encodeText(content))) {
      throw new Error(`${where}: the signature isn't valid`);
    }

    const now = Math.floor(Date.now() / 1000);
    const tolerance = Number(options.clockTolerance ?? 0);
    if (payload.nbf !== undefined && !options.ignoreNotBefore && !(payload.nbf <= now + tolerance)) {
      throw new Error(`${where}: the token isn't valid yet`);
    }
    if (payload.exp !== undefined && !options.ignoreExpiration && !(now < payload.exp + tolerance)) {
      throw new Error(`${where}: the token has expired`);
    }
    const checkClaim = (name, wanted, title) => {
      if (wanted === undefined) {
        return;
      }
      const matches = (value) =>
        asList(wanted).some((item) => (item instanceof RegExp ? item.test(value) : item === value));
      if (!asList(payload[name]).some(matches)) {
        throw new Error(`${where}: the ${title} doesn't match`);
      }
    };
    checkClaim("aud", options.audience, "audience");
    checkClaim("iss", options.issuer, "issuer");
    checkClaim("sub", options.subject, "subject");
    checkClaim("jti", options.jwtid, "id");
    return payload;
  }

  function decode(token) {
    const { header, payload, signature } = split(token, "jwt.decode()");
    return { header, payload, signature };
  }

  define("jwt", { sign, verify, decode });
});
