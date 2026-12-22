use aws_lc_rs::encoding::{AsDer as _, Pkcs8V1Der, PublicKeyX509Der};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::{
    KeySize, OAEP_SHA1_MGF1SHA1, OAEP_SHA256_MGF1SHA256, OAEP_SHA384_MGF1SHA384,
    OAEP_SHA512_MGF1SHA512, OaepAlgorithm, OaepPrivateDecryptingKey, OaepPublicEncryptingKey,
    PrivateDecryptingKey, PublicEncryptingKey,
};
use aws_lc_rs::signature::{
    self, EcdsaKeyPair, EcdsaSigningAlgorithm, KeyPair as _, RsaEncoding, RsaKeyPair,
    UnparsedPublicKey, VerificationAlgorithm,
};
use aws_lc_rs::{constant_time, digest};
use md5::{Digest as _, Md5};

type Result<T> = std::result::Result<T, String>;

pub(crate) fn hash(algorithm: &str, data: &[u8]) -> Result<Vec<u8>> {
    let algorithm = match algorithm {
        "MD5" => return Ok(Md5::digest(data).to_vec()),
        "SHA-1" => &digest::SHA1_FOR_LEGACY_USE_ONLY,
        "SHA-224" => &digest::SHA224,
        "SHA-256" => &digest::SHA256,
        "SHA-384" => &digest::SHA384,
        "SHA-512" => &digest::SHA512,
        "SHA3-256" => &digest::SHA3_256,
        "SHA3-384" => &digest::SHA3_384,
        "SHA3-512" => &digest::SHA3_512,
        _ => return Err(unavailable(algorithm)),
    };
    Ok(digest::digest(algorithm, data).as_ref().to_vec())
}

/// Written out because the library has HMAC neither for MD5 nor for SHA-3.
pub(crate) fn hmac(algorithm: &str, secret: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let block_length = match algorithm {
        "MD5" | "SHA-1" | "SHA-224" | "SHA-256" => 64,
        "SHA-384" | "SHA-512" => 128,
        "SHA3-256" => 136,
        "SHA3-384" => 104,
        "SHA3-512" => 72,
        _ => return Err(unavailable(algorithm)),
    };
    let mut key = if secret.len() > block_length {
        hash(algorithm, secret)?
    } else {
        secret.to_vec()
    };
    key.resize(block_length, 0);
    let padded = |padding: u8| key.iter().map(move |byte| byte ^ padding);
    let inner: Vec<u8> = padded(0x36).chain(data.iter().copied()).collect();
    let outer: Vec<u8> = padded(0x5c).chain(hash(algorithm, &inner)?).collect();
    hash(algorithm, &outer)
}

pub(crate) fn is_equal(left: &[u8], right: &[u8]) -> bool {
    constant_time::verify_slices_are_equal(left, right).is_ok()
}

/// A private key as PKCS #8 and its public key as SPKI.
pub(crate) type KeyPairBytes = (Vec<u8>, Vec<u8>);

pub(crate) fn generate_rsa_key(bits: f64) -> Result<KeyPairBytes> {
    let size = if bits == 2048.0 {
        KeySize::Rsa2048
    } else if bits == 3072.0 {
        KeySize::Rsa3072
    } else if bits == 4096.0 {
        KeySize::Rsa4096
    } else {
        return Err(format!(
            "an RSA key with {bits} bits isn't available in Feather, it makes keys with 2048, 3072 and 4096 bits"
        ));
    };
    let pair = RsaKeyPair::generate(size).map_err(|_| "the RSA key can't be made".to_string())?;
    let private: Pkcs8V1Der = pair.as_der().map_err(export_error)?;
    let public: PublicKeyX509Der = pair.public_key().as_der().map_err(export_error)?;
    Ok((private.as_ref().to_vec(), public.as_ref().to_vec()))
}

pub(crate) fn generate_ec_key(curve: &str) -> Result<KeyPairBytes> {
    let pair = EcdsaKeyPair::generate(curve_algorithm(curve)?)
        .map_err(|_| "the ECDSA key can't be made".to_string())?;
    let private = pair.to_pkcs8v1().map_err(export_error)?;
    let public: PublicKeyX509Der = pair.public_key().as_der().map_err(export_error)?;
    Ok((private.as_ref().to_vec(), public.as_ref().to_vec()))
}

/// Whether the bytes are a key that can be used. `kind` is `RSA` or `EC`.
pub(crate) fn check_key(kind: &str, curve: &str, is_private: bool, key: &[u8]) -> Result<()> {
    match (kind, is_private) {
        ("RSA", true) => read_rsa_key(key).map(|_| ()),
        ("RSA", false) => PublicEncryptingKey::from_der(key)
            .map(|_| ())
            .map_err(|error| format!("this is not a public RSA key that can be used ({error})")),
        (_, true) => read_ec_key(curve_algorithm(curve)?, key).map(|_| ()),
        (_, false) => {
            let algorithm = verification_algorithm("ECDSA", curve_hash(curve)?, curve)?;
            UnparsedPublicKey::new(algorithm, key)
                .parse()
                .map(|_| ())
                .map_err(|error| {
                    format!("this is not a public key for the curve {curve} ({error})")
                })
        }
    }
}

/// `RSA` or the curve of a key from a PEM text.
pub(crate) fn key_kind(is_private: bool, key: &[u8]) -> Result<&'static str> {
    for curve in ["P-256", "P-384", "P-521"] {
        if check_key("EC", curve, is_private, key).is_ok() {
            return Ok(curve);
        }
    }
    let is_rsa = if is_private {
        read_rsa_key(key).is_ok()
    } else {
        // Both forms of a public RSA key, and not only SPKI.
        UnparsedPublicKey::new(&signature::RSA_PKCS1_2048_8192_SHA256, key)
            .parse()
            .is_ok()
    };
    if is_rsa {
        Ok("RSA")
    } else {
        Err(
            "this is not an RSA key with 2048 to 8192 bits and not a key for P-256, P-384 or P-521"
                .to_string(),
        )
    }
}

/// `scheme` is the name of the algorithm in the Web Crypto API.
pub(crate) fn sign(
    scheme: &str,
    hash: &str,
    curve: &str,
    key: &[u8],
    data: &[u8],
) -> Result<Vec<u8>> {
    let random = SystemRandom::new();
    if scheme == "ECDSA" {
        let algorithm = match (curve, hash) {
            ("P-256", "SHA-256") => &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            ("P-384", "SHA-384") => &signature::ECDSA_P384_SHA384_FIXED_SIGNING,
            ("P-521", "SHA-256") => &signature::ECDSA_P521_SHA256_FIXED_SIGNING,
            ("P-521", "SHA-384") => &signature::ECDSA_P521_SHA384_FIXED_SIGNING,
            ("P-521", "SHA-512") => &signature::ECDSA_P521_SHA512_FIXED_SIGNING,
            _ => return Err(unavailable(&format!("ECDSA with {curve} and {hash}"))),
        };
        let signature = read_ec_key(algorithm, key)?
            .sign(&random, data)
            .map_err(|_| "the signature can't be made".to_string())?;
        return Ok(signature.as_ref().to_vec());
    }
    let encoding: &'static dyn RsaEncoding = match (scheme, hash) {
        ("RSASSA-PKCS1-v1_5", "SHA-256") => &signature::RSA_PKCS1_SHA256,
        ("RSASSA-PKCS1-v1_5", "SHA-384") => &signature::RSA_PKCS1_SHA384,
        ("RSASSA-PKCS1-v1_5", "SHA-512") => &signature::RSA_PKCS1_SHA512,
        ("RSA-PSS", "SHA-256") => &signature::RSA_PSS_SHA256,
        ("RSA-PSS", "SHA-384") => &signature::RSA_PSS_SHA384,
        ("RSA-PSS", "SHA-512") => &signature::RSA_PSS_SHA512,
        _ => return Err(unavailable(&format!("{scheme} with {hash}"))),
    };
    let key = read_rsa_key(key)?;
    let mut signature = vec![0; key.public_modulus_len()];
    key.sign(encoding, &random, data, &mut signature)
        .map_err(|_| "the signature can't be made".to_string())?;
    Ok(signature)
}

pub(crate) fn verify(
    scheme: &str,
    hash: &str,
    curve: &str,
    key: &[u8],
    signature: &[u8],
    data: &[u8],
) -> Result<bool> {
    let algorithm = verification_algorithm(scheme, hash, curve)?;
    Ok(UnparsedPublicKey::new(algorithm, key)
        .verify(data, signature)
        .is_ok())
}

pub(crate) fn encrypt(hash: &str, key: &[u8], label: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let algorithm = oaep_algorithm(hash)?;
    let key = PublicEncryptingKey::from_der(key)
        .map_err(|error| format!("the public RSA key can't be used ({error})"))?;
    let key = OaepPublicEncryptingKey::new(key)
        .map_err(|_| "the public RSA key can't be used".to_string())?;
    let longest = key.max_plaintext_size(algorithm);
    if data.len() > longest {
        return Err(format!(
            "this key encrypts up to {longest} bytes, and there are {}",
            data.len()
        ));
    }
    let mut encrypted = vec![0; key.ciphertext_size()];
    let written = key
        .encrypt(algorithm, data, &mut encrypted, Some(label))
        .map_err(|_| "the data can't be encrypted".to_string())?;
    Ok(written.to_vec())
}

pub(crate) fn decrypt(hash: &str, key: &[u8], label: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let algorithm = oaep_algorithm(hash)?;
    let key = PrivateDecryptingKey::from_pkcs8(key)
        .map_err(|error| format!("the private RSA key can't be used ({error})"))?;
    let key = OaepPrivateDecryptingKey::new(key)
        .map_err(|_| "the private RSA key can't be used".to_string())?;
    let mut decrypted = vec![0; key.min_output_size()];
    let written = key
        .decrypt(algorithm, data, &mut decrypted, Some(label))
        .map_err(|_| "the data can't be decrypted with this key".to_string())?;
    Ok(written.to_vec())
}

fn read_rsa_key(key: &[u8]) -> Result<RsaKeyPair> {
    RsaKeyPair::from_pkcs8(key)
        .or_else(|_| RsaKeyPair::from_der(key))
        .map_err(|error| format!("this is not a private RSA key that can be used ({error})"))
}

fn read_ec_key(algorithm: &'static EcdsaSigningAlgorithm, key: &[u8]) -> Result<EcdsaKeyPair> {
    EcdsaKeyPair::from_private_key_der(algorithm, key)
        .map_err(|error| format!("this is not a private key for this curve ({error})"))
}

fn curve_hash(curve: &str) -> Result<&'static str> {
    match curve {
        "P-256" => Ok("SHA-256"),
        "P-384" => Ok("SHA-384"),
        "P-521" => Ok("SHA-512"),
        _ => Err(unavailable(&format!("the curve {curve}"))),
    }
}

fn curve_algorithm(curve: &str) -> Result<&'static EcdsaSigningAlgorithm> {
    match curve {
        "P-256" => Ok(&signature::ECDSA_P256_SHA256_FIXED_SIGNING),
        "P-384" => Ok(&signature::ECDSA_P384_SHA384_FIXED_SIGNING),
        "P-521" => Ok(&signature::ECDSA_P521_SHA512_FIXED_SIGNING),
        _ => Err(unavailable(&format!("the curve {curve}"))),
    }
}

fn verification_algorithm(
    scheme: &str,
    hash: &str,
    curve: &str,
) -> Result<&'static dyn VerificationAlgorithm> {
    let algorithm: &'static dyn VerificationAlgorithm = match (scheme, hash, curve) {
        ("ECDSA", "SHA-256", "P-256") => &signature::ECDSA_P256_SHA256_FIXED,
        ("ECDSA", "SHA-384", "P-384") => &signature::ECDSA_P384_SHA384_FIXED,
        ("ECDSA", "SHA-256", "P-521") => &signature::ECDSA_P521_SHA256_FIXED,
        ("ECDSA", "SHA-384", "P-521") => &signature::ECDSA_P521_SHA384_FIXED,
        ("ECDSA", "SHA-512", "P-521") => &signature::ECDSA_P521_SHA512_FIXED,
        ("ECDSA", _, _) => return Err(unavailable(&format!("ECDSA with {curve} and {hash}"))),
        ("RSASSA-PKCS1-v1_5", "SHA-256", _) => &signature::RSA_PKCS1_2048_8192_SHA256,
        ("RSASSA-PKCS1-v1_5", "SHA-384", _) => &signature::RSA_PKCS1_2048_8192_SHA384,
        ("RSASSA-PKCS1-v1_5", "SHA-512", _) => &signature::RSA_PKCS1_2048_8192_SHA512,
        ("RSA-PSS", "SHA-256", _) => &signature::RSA_PSS_2048_8192_SHA256,
        ("RSA-PSS", "SHA-384", _) => &signature::RSA_PSS_2048_8192_SHA384,
        ("RSA-PSS", "SHA-512", _) => &signature::RSA_PSS_2048_8192_SHA512,
        _ => return Err(unavailable(&format!("{scheme} with {hash}"))),
    };
    Ok(algorithm)
}

fn oaep_algorithm(hash: &str) -> Result<&'static OaepAlgorithm> {
    match hash {
        "SHA-1" => Ok(&OAEP_SHA1_MGF1SHA1),
        "SHA-256" => Ok(&OAEP_SHA256_MGF1SHA256),
        "SHA-384" => Ok(&OAEP_SHA384_MGF1SHA384),
        "SHA-512" => Ok(&OAEP_SHA512_MGF1SHA512),
        _ => Err(unavailable(&format!("RSA-OAEP with {hash}"))),
    }
}

fn unavailable(what: &str) -> String {
    format!("{what} isn't available in Feather")
}

fn export_error(_: aws_lc_rs::error::Unspecified) -> String {
    "the key can't be exported".to_string()
}
