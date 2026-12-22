use pretty_assertions::assert_eq;

use super::{Project, error, log};

#[tokio::test]
async fn hashes_and_signs_with_secrets() {
    let project = Project::new().await;
    let report = project
        .before(
            r#"client.log(crypto.md5().updateWithText("a").updateWithHex("62").updateWithBase64("Yw==").digest().toHex());
client.log(crypto.sha1().updateWithText("abc").digest().toBase64(), crypto.sha1().updateWithText("abc").digest().toBase64(true));
client.log(crypto.sha224().updateWithText("abc").digest().toHex());
client.log(crypto.sha256().updateWithText("abc").digest().toHex());
client.log(crypto.sha384().updateWithText("abc").digest().toHex());
client.log(crypto.sha3("256").digest().toHex());
client.log(crypto.sha3("384").updateWithText("abc").digest().toHex());
client.log(crypto.sha256().updateWithText("é", "UTF-16LE").digest().toHex());
client.log(crypto.sha256().updateWithText("é", "ISO-8859-1").digest().toHex());
const fox = "The quick brown fox jumps over the lazy dog";
client.log(crypto.hmac.md5().withTextSecret("key").updateWithText(fox).digest().toHex());
client.log(crypto.hmac.sha256().withHexSecret("6b6579").updateWithText(fox).digest().toHex());
client.log(crypto.hmac.sha512().withTextSecret("k".repeat(200)).updateWithText(fox).digest().toHex());
client.log(crypto.hmac.sha3("256").withTextSecret("k".repeat(200)).updateWithText(fox).digest().toHex());
client.log(crypto.hmac.sha3("512").withBase64Secret("U2VjcmV0").updateWithText("Servus!").digest().toHex());"#,
        )
        .await;
    assert_eq!(
        log(&report),
        [
            "900150983cd24fb0d6963f7d28e17f72",
            "qZk+NkcGgWq6PiVxeFDCbJzQ2J0= qZk-NkcGgWq6PiVxeFDCbJzQ2J0=",
            "23097d223405d8228642a477bda255b32aadbce4bda0b3f7e36c9da7",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7",
            "a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a",
            "ec01498288516fc926459f58e2c6ad8df9b473cb0fc08c2596da7cf0e49be4b298d88cea927ac7f539f1edf228376d25",
            "63e3c807f93f669a2625f37ee673726c36ef3e99b6b7db02c910be25087e0f9c",
            "de2e331d891ae267a7009cb45b4e8830f170e0c937288ea2731a1941c7a53b0d",
            "80070713463e7749b90c2dc24911e275",
            "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8",
            "2ec850d56a434619da67d65f350b4a2caad666d274cf844ee9ac03f73e14d2012bc00387fc44ee2404aa91155181ae98ee75b0497788ca045997ef2462e82f91",
            "49c74846fe806e8e22acf078291b96e7c7f99904591265bd1931df7def169282",
            "dfa698d20a35e99d9cc365fb3b5ae776c34505844835e36f290cd0652606b9eb4dee36922efbd6bd9d27982b2dc6f93d3a69e9d8ac265d8c0dc21f72f104c568",
        ]
    );
}

#[tokio::test]
async fn wrong_input_for_a_hash_is_an_error() {
    let project = Project::new().await;
    for (script, expected) in [
        ("crypto.hmac.sha256().digest()", "needs a secret"),
        (
            "crypto.sha256().updateWithHex('x')",
            "not a hexadecimal text",
        ),
        ("crypto.sha256().updateWithBase64('$')", "not a Base64 text"),
        (
            "crypto.sha256().updateWithText('a', 'klingon')",
            "klingon is not known",
        ),
        (
            "crypto.sha256().updateWithText('漢', 'ISO-8859-1')",
            "does not have",
        ),
        ("crypto.sha3('224')", "isn't available in Feather"),
    ] {
        let report = project.before(script).await;
        assert!(
            error(&report).contains(expected),
            "{script}: {}",
            error(&report)
        );
    }
}

#[tokio::test]
async fn signs_with_rsa_and_encrypts() {
    let project = Project::new().await;
    let report = project
        .before(
            r#"const data = string2byteArray("Hello"), other = string2byteArray("Hallo");
for (const name of ["RSA-PSS", "RSASSA-PKCS1-v1_5"]) {
    const pair = crypto.subtle.generateKey({ name, modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: "SHA-256" }, true, ["sign", "verify"]);
    const signature = crypto.subtle.sign({ name, saltLength: 32 }, pair.privateKey, data);
    client.log(signature.byteLength, crypto.subtle.verify({ name }, pair.publicKey, signature, data), crypto.subtle.verify({ name }, pair.publicKey, signature, other));
    const algorithm = { name, hash: { name: "SHA-256" } };
    const publicKey = crypto.subtle.importKey("spki", crypto.subtle.exportKey("spki", pair.publicKey), algorithm, true, ["verify"]);
    const privateKey = crypto.subtle.importKey("pkcs8", crypto.subtle.exportKey("pkcs8", pair.privateKey), algorithm, false, ["sign"]);
    client.log(crypto.subtle.verify({ name }, publicKey, crypto.subtle.sign(name, privateKey, data), data), publicKey.type, privateKey.extractable);
    try { crypto.subtle.exportKey("pkcs8", privateKey); } catch (error) { client.log(error.message.includes("extractable")); }
    try { crypto.subtle.sign(name, publicKey, data); } catch (error) { client.log(error.message.includes("needs a private key")); }
}
const pair = crypto.subtle.generateKey({ name: "RSA-OAEP", modulusLength: 2048, hash: "SHA-1" }, true, ["encrypt", "decrypt"]);
const label = new Uint8Array([9]);
const secret = crypto.subtle.encrypt({ name: "RSA-OAEP", label }, pair.publicKey, data);
client.log(new Uint8Array(crypto.subtle.decrypt({ name: "RSA-OAEP", label }, pair.privateKey, secret)).length);
for (const run of [() => crypto.subtle.decrypt({ name: "RSA-OAEP" }, pair.privateKey, secret), () => crypto.subtle.encrypt({ name: "RSA-OAEP" }, pair.publicKey, new Uint8Array(300)), () => crypto.subtle.generateKey({ name: "AES-GCM" }, true, []), () => crypto.subtle.importKey("jwk", {}, "RSA-PSS", true, []), () => crypto.subtle.importKey("spki", new Uint8Array(5), "RSA-PSS", true, []), () => crypto.subtle.digest("SHA-256", data)]) {
    try { run(); client.log("no error"); } catch (error) { client.log(error.message); }
}"#,
        )
        .await;
    let log = log(&report);
    let round = ["256 true false", "true public false", "true", "true"];
    assert_eq!(log[..4].to_vec(), round);
    assert_eq!(log[4..8].to_vec(), round);
    assert_eq!(log[8], "5");
    assert!(log[9].contains("can't be decrypted"), "{}", log[9]);
    assert!(log[10].contains("encrypts up to 214 bytes"), "{}", log[10]);
    assert!(log[11].contains("AES-GCM"), "{}", log[11]);
    assert!(log[12].contains("jwk"), "{}", log[12]);
    assert!(log[13].contains("not a public RSA key"), "{}", log[13]);
    assert_eq!(
        log[14],
        "crypto.subtle.digest() isn't available in Feather."
    );
}

#[tokio::test]
async fn signs_with_ecdsa() {
    let project = Project::new().await;
    let report = project
        .before(
            r#"const data = Uint8Array.from("Hello", (character) => character.charCodeAt(0));
for (const [namedCurve, hash] of [["P-256", "SHA-256"], ["P-384", "SHA-384"], ["P-521", "SHA-512"], ["P-521", "SHA-256"]]) {
    const pair = crypto.subtle.generateKey({ name: "ECDSA", namedCurve }, true, ["sign", "verify"]);
    const algorithm = { name: "ECDSA", hash };
    const signature = crypto.subtle.sign(algorithm, pair.privateKey, data);
    const publicKey = crypto.subtle.importKey("spki", crypto.subtle.exportKey("spki", pair.publicKey), { name: "ECDSA", namedCurve }, true, ["verify"]);
    client.log(signature.byteLength, crypto.subtle.verify(algorithm, publicKey, signature, data), crypto.subtle.verify(algorithm, publicKey, signature, new Uint8Array(1)));
}
const pair = crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign", "verify"]);
try { crypto.subtle.importKey("spki", crypto.subtle.exportKey("spki", pair.publicKey), { name: "ECDSA", namedCurve: "P-384" }, true, ["verify"]); } catch (error) { client.log(error.message.includes("P-384")); }
crypto.subtle.sign({ name: "ECDSA", hash: "SHA-512" }, pair.privateKey, data);"#,
        )
        .await;
    assert_eq!(
        report.log,
        [
            "64 true false",
            "96 true false",
            "132 true false",
            "132 true false",
            "true"
        ]
    );
    assert!(error(&report).contains("ECDSA with P-256 and SHA-512 isn't available in Feather"));
}

#[tokio::test]
async fn makes_and_checks_json_web_tokens() {
    let project = Project::new().await;
    let report = project
        .before(
            r#"const token = jwt.sign({ other_claim: "some value", aud: ["jetbrains"] }, "secret", { issuer: "me", expiresIn: "2h" });
const { header, payload } = jwt.decode(token);
client.log(header, payload.aud, payload.iss, payload.exp - payload.iat);
client.log(jwt.verify(token, "secret", { audience: "jetbrains", issuer: "me", algorithm: "HS256" }).other_claim);
// The example of RFC 7515, A.1.
const known = ["eyJ0eXAiOiJKV1QiLA0KICJhbGciOiJIUzI1NiJ9", "eyJpc3MiOiJqb2UiLA0KICJleHAiOjEzMDA4MTkzODAsDQogImh0dHA6Ly9leGFtcGxlLmNvbS9pc19yb290Ijp0cnVlfQ", "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"].join(".");
const octets = Uint8Array.from(atob("AyM1SysPpbyDfgZld3umj1qzKObwVMkoqQ+EstJQLr/T+1qS0gZH75aKtMN3Yj0iPS4hcgUuTwjAzZr1Z9CAow=="), (character) => character.charCodeAt(0));
client.log(jwt.verify(known, octets, { ignoreExpiration: true }).iss);
for (const run of [() => jwt.verify(token, "wrong"), () => jwt.verify(token, "secret", { audience: "other" }), () => jwt.verify(known, octets), () => jwt.verify(jwt.sign({}, "secret", { notBefore: 60 }), "secret"), () => jwt.verify("eyJhbGciOiJub25lIn0.e30.", "secret"), () => jwt.verify("no token", "secret"), () => jwt.verify(token, "secret", { maxAge: 5 })]) {
    try { run(); client.log("no error"); } catch (error) { client.log(error.message); }
}"#,
        )
        .await;
    let log = log(&report);
    assert_eq!(
        log[0],
        "{\n  \"alg\": \"HS256\",\n  \"typ\": \"JWT\"\n} [\"jetbrains\"] me 7200"
    );
    assert_eq!(log[1], "some value");
    assert_eq!(log[2], "joe");
    for (index, expected) in [
        "the signature isn't valid",
        "the audience doesn't match",
        "has expired",
        "isn't valid yet",
        "the algorithm none",
        "not a JSON Web Token",
        "the option \"maxAge\"",
    ]
    .into_iter()
    .enumerate()
    {
        assert!(log[index + 3].contains(expected), "{}", log[index + 3]);
    }
}

#[tokio::test]
async fn signs_tokens_with_key_pairs() {
    let project = Project::new().await;
    let report = project
        .before(
            r#"const pem = (label, key, format) => `-----BEGIN ${label}-----\n${btoa(String.fromCharCode(...new Uint8Array(crypto.subtle.exportKey(format, key)))).match(/.{1,64}/g).join("\n")}\n-----END ${label}-----\n`;
const check = (algorithm, usedAlgorithm) => {
    const pair = crypto.subtle.generateKey(algorithm, true, ["sign", "verify"]);
    const token = jwt.sign({ a: 1 }, pair.privateKey, { algorithm: usedAlgorithm });
    const publicPem = pem("PUBLIC KEY", pair.publicKey, "spki"), privatePem = pem("PRIVATE KEY", pair.privateKey, "pkcs8");
    client.log(jwt.decode(token).header.alg, jwt.verify(token, pair.publicKey).a, jwt.verify(token, publicPem).a, jwt.verify(jwt.sign({ a: 2 }, privatePem, { algorithm: usedAlgorithm }), publicPem).a);
    return publicPem;
};
const rsaPem = check({ name: "RSASSA-PKCS1-v1_5", modulusLength: 2048, hash: "SHA-256" }, "RS384");
check({ name: "RSA-PSS", modulusLength: 2048, hash: "SHA-256" }, "PS256");
check({ name: "ECDSA", namedCurve: "P-256" }, "ES256");
check({ name: "ECDSA", namedCurve: "P-384" }, "ES384");
check({ name: "ECDSA", namedCurve: "P-521" }, "ES512");
// The public key must never be taken for the secret of HS256.
const forged = jwt.sign({ a: 1 }, new Uint8Array(string2byteArray(rsaPem)));
jwt.verify(forged, rsaPem);"#,
        )
        .await;
    assert_eq!(
        report.log,
        [
            "RS384 1 1 2",
            "PS256 1 1 2",
            "ES256 1 1 2",
            "ES384 1 1 2",
            "ES512 1 1 2",
        ]
    );
    assert!(
        error(&report).contains("the algorithm HS256 of the token isn't accepted for this key")
    );
}
