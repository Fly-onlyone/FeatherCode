use std::path::Path;
use std::sync::Arc;

use rustls::client::Resumption;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, aws_lc_rs, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};

use crate::client::RootCertificates;
use crate::environment::{CertificateFile, SslConfiguration};
use crate::error::HttpError;

/// How to talk to the host that a request names. The exception from checking and the client
/// certificate are never used for another host, for example after a redirect.
#[derive(Clone, Debug, Default)]
pub(crate) struct TlsChoice {
    pub skip_verification: bool,
    pub client_certificate: Option<Arc<CertifiedKey>>,
}

pub(crate) fn client_config(
    roots: &RootCertificates,
    choice: &TlsChoice,
    protocols: &[&str],
) -> Result<ClientConfig, HttpError> {
    let mut config = match roots {
        RootCertificates::System => http_client_tls::tls_config(),
        RootCertificates::Only(certificates) => {
            let mut store = RootCertStore::empty();
            for certificate in certificates {
                store
                    .add(CertificateDer::from(certificate.clone()))
                    .map_err(|error| {
                        HttpError::Request(format!("A root certificate can't be used: {error}"))
                    })?;
            }
            ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                .with_safe_default_protocol_versions()
                .map_err(|error| HttpError::Request(error.to_string()))?
                .with_root_certificates(store)
                .with_no_client_auth()
        }
    };
    // Sessions must not pass from a request without checks to one with them.
    config.resumption = Resumption::disabled();
    config.alpn_protocols = protocols
        .iter()
        .map(|protocol| protocol.as_bytes().to_vec())
        .collect();
    if choice.skip_verification {
        let verifier = AcceptAnyCertificate {
            provider: config.crypto_provider().clone(),
        };
        config
            .dangerous()
            .set_certificate_verifier(Arc::new(verifier));
    }
    if let Some(certificate) = &choice.client_certificate {
        config.client_auth_cert_resolver = Arc::new(SingleCertAndKey::from(certificate.clone()));
    }
    Ok(config)
}

/// For the host that the private environment file excepts from the check.
#[derive(Debug)]
struct AcceptAnyCertificate {
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for AcceptAnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            certificate,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            certificate,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Pem,
    Der,
    Pkcs12,
}

impl Format {
    fn of(file: &CertificateFile) -> Result<Self, HttpError> {
        let extension = file
            .path
            .extension()
            .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        match (file.format.as_deref(), extension.as_str()) {
            (Some("PEM"), _) | (None, "pem" | "crt" | "key") => Ok(Self::Pem),
            (Some("DER"), _) | (None, "der" | "cer") => Ok(Self::Der),
            (Some("P12"), _) | (None, "p12" | "pkcs12" | "pfx") => Ok(Self::Pkcs12),
            _ => Err(HttpError::file(
                &file.path,
                "The format of this certificate file is unknown. Write \"format\" with PEM, DER or P12",
            )),
        }
    }
}

/// Reads the client certificate of an environment.
pub(crate) fn load_client_certificate(
    configuration: &SslConfiguration,
    passphrase: Option<&str>,
) -> Result<Option<Arc<CertifiedKey>>, HttpError> {
    let Some(certificate_file) = &configuration.client_certificate else {
        return Ok(None);
    };
    let path = certificate_file.path.as_path();
    let content = read(path)?;
    let (chain, key) = match Format::of(certificate_file)? {
        Format::Pkcs12 => read_pkcs12(path, &content, passphrase)?,
        format => {
            let chain = if format == Format::Pem {
                CertificateDer::pem_slice_iter(&content)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|error| {
                        HttpError::file(path, format!("The certificate can't be read ({error})"))
                    })?
            } else {
                vec![CertificateDer::from(content.clone())]
            };
            let key = match &configuration.client_certificate_key {
                Some(key_file) => read_key(
                    &key_file.path,
                    &read(&key_file.path)?,
                    Format::of(key_file)?,
                    passphrase,
                )?,
                None => read_key(path, &content, format, passphrase)?,
            };
            (chain, key)
        }
    };
    if chain.is_empty() {
        return Err(HttpError::file(path, "There is no certificate in the file"));
    }
    let certificate =
        CertifiedKey::from_der(chain, key, &aws_lc_rs::default_provider()).map_err(|error| {
            HttpError::file(
                path,
                format!("The client certificate can't be used with its key ({error})"),
            )
        })?;
    Ok(Some(Arc::new(certificate)))
}

fn read(path: &Path) -> Result<Vec<u8>, HttpError> {
    std::fs::read(path).map_err(|error| {
        HttpError::file(
            path,
            format!("The certificate file can't be read ({error})"),
        )
    })
}

type Identity = (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>);

fn read_pkcs12(
    path: &Path,
    content: &[u8],
    passphrase: Option<&str>,
) -> Result<Identity, HttpError> {
    let store = p12_keystore::KeyStore::from_pkcs12(
        content,
        passphrase.unwrap_or_default(),
        p12_keystore::Pkcs12ImportPolicy::Relaxed,
    )
    .map_err(|error| {
        HttpError::file(
            path,
            format!("The certificate can't be opened with this passphrase ({error})"),
        )
    })?;
    let (_, entry) = store
        .private_key_chain()
        .ok_or_else(|| HttpError::file(path, "There is no private key in the file"))?;
    let chain = entry
        .certs()
        .iter()
        .map(|certificate| CertificateDer::from(certificate.as_der().to_vec()))
        .collect();
    let key = PrivateKeyDer::try_from(entry.key().as_der().to_vec())
        .map_err(|error| HttpError::file(path, format!("The key can't be read ({error})")))?;
    Ok((chain, key))
}

fn read_key(
    path: &Path,
    content: &[u8],
    format: Format,
    passphrase: Option<&str>,
) -> Result<PrivateKeyDer<'static>, HttpError> {
    const ENCRYPTED: &str = "ENCRYPTED PRIVATE KEY";
    let unreadable = |reason: String| {
        HttpError::file(
            path,
            format!("The key of the certificate can't be read ({reason})"),
        )
    };
    let encrypted = match format {
        Format::Pem => match std::str::from_utf8(content).ok().and_then(|text| {
            let start = text.find(&format!("-----BEGIN {ENCRYPTED}-----"))?;
            let end_marker = format!("-----END {ENCRYPTED}-----");
            let end = text[start..].find(&end_marker)? + start + end_marker.len();
            Some(&text[start..end])
        }) {
            Some(text) => {
                let (_, document) = pkcs8::SecretDocument::from_pem(text)
                    .map_err(|error| unreadable(error.to_string()))?;
                document.as_bytes().to_vec()
            }
            None => {
                return PrivateKeyDer::from_pem_slice(content)
                    .map_err(|error| unreadable(error.to_string()));
            }
        },
        _ => {
            if let Ok(key) = PrivateKeyDer::try_from(content.to_vec()) {
                return Ok(key);
            }
            content.to_vec()
        }
    };
    let passphrase = passphrase.ok_or_else(|| unreadable("it needs its passphrase".to_string()))?;
    let information = pkcs8::EncryptedPrivateKeyInfoRef::try_from(encrypted.as_slice())
        .map_err(|error| unreadable(error.to_string()))?;
    let document = information
        .decrypt(passphrase)
        .map_err(|error| unreadable(error.to_string()))?;
    PrivateKeyDer::try_from(document.as_bytes().to_vec())
        .map_err(|error| unreadable(error.to_string()))
}
