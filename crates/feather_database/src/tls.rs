use crate::{DatabaseError, ErrorKind, TlsMode, TlsSettings, error::Result};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::CryptoProvider,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject as _},
};
use std::{path::Path, sync::Arc};

/// The TLS set-up of tokio-postgres, which takes what it verifies from here and not from its own
/// `SslMode`.
pub(crate) fn client_config(settings: &TlsSettings) -> Result<ClientConfig> {
    let provider = crypto_provider()?;
    if *settings == TlsSettings::new(TlsMode::VerifyFull) {
        return Ok(http_client_tls::tls_config());
    }
    let verifier: Arc<dyn ServerCertVerifier> = match settings.mode {
        TlsMode::Disable | TlsMode::Prefer | TlsMode::Require => Arc::new(AnyServer(provider)),
        TlsMode::VerifyFull if settings.authority_file.is_none() => Arc::new(
            rustls_platform_verifier::Verifier::new(provider).map_err(unusable_authorities)?,
        ),
        TlsMode::VerifyFull => web_pki_verifier(settings)?,
        TlsMode::VerifyAuthority => Arc::new(AnyHostOfAuthority(web_pki_verifier(settings)?)),
    };
    let builder = ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(verifier);
    match client_identity(settings)? {
        Some((certificates, key)) => {
            builder
                .with_client_auth_cert(certificates, key)
                .map_err(|error| {
                    DatabaseError::new(
                        ErrorKind::Tls,
                        "The client certificate and its key cannot be used together.",
                    )
                    .with_detail(error)
                })
        }
        None => Ok(builder.with_no_client_auth()),
    }
}

/// The TLS set-up of mysql_async, which builds its own `ClientConfig`. `None` stands for a
/// connection without TLS. `host` is the name the certificate must have.
pub(crate) fn mysql_options(
    settings: &TlsSettings,
    host: &str,
) -> Result<Option<mysql_async::SslOpts>> {
    // mysql_async uses the default provider, and rustls panics when there is none.
    crypto_provider()?;
    if settings.mode == TlsMode::Disable {
        return Ok(None);
    }
    let mut options =
        mysql_async::SslOpts::default().with_danger_tls_hostname_override(Some(host.to_string()));
    if settings.mode.verifies_server() {
        // One certificate that rustls cannot read would make mysql_async refuse the whole list.
        let mut store = RootCertStore::empty();
        let certificates: Vec<_> = authorities(settings)?
            .into_iter()
            .filter(|certificate| store.add(certificate.clone()).is_ok())
            .map(|certificate| certificate.to_vec().into())
            .collect();
        if certificates.is_empty() {
            return Err(no_authorities());
        }
        options = options
            .with_root_certs(certificates)
            .with_disable_built_in_roots(true);
    } else {
        options = options.with_danger_accept_invalid_certs(true);
    }
    if let (Some(certificate), Some(key)) =
        (&settings.client_certificate_file, &settings.client_key_file)
    {
        options = options.with_client_identity(Some(mysql_async::ClientIdentity::new(
            read(certificate)?.into(),
            read(key)?.into(),
        )));
    }
    Ok(Some(options))
}

/// A name from the certificate that `error` refused for its host name only, so for a certificate
/// whose authority was already found to be good. mysql_async means to accept such a certificate in
/// its "skip domain validation" mode, but looks for a text that rustls no longer writes.
pub(crate) fn name_in_refused_certificate(error: &rustls::Error) -> Option<String> {
    let rustls::Error::InvalidCertificate(CertificateError::NotValidForNameContext {
        presented,
        ..
    }) = error
    else {
        return None;
    };
    presented.iter().find_map(|name| {
        let name = name.strip_prefix("DnsName(\"")?.strip_suffix("\")")?;
        // A wildcard matches one label, whatever it says.
        Some(match name.strip_prefix("*.") {
            Some(domain) => format!("feather.{domain}"),
            None => name.to_string(),
        })
    })
}

fn crypto_provider() -> Result<Arc<CryptoProvider>> {
    // Installs the provider that the rest of Feather uses, when nothing did so before.
    http_client_tls::tls_config();
    CryptoProvider::get_default().cloned().ok_or_else(|| {
        DatabaseError::new(ErrorKind::Tls, "Feather has no TLS library to work with.")
    })
}

fn web_pki_verifier(settings: &TlsSettings) -> Result<Arc<WebPkiServerVerifier>> {
    let mut store = RootCertStore::empty();
    store.add_parsable_certificates(authorities(settings)?);
    if store.is_empty() {
        return Err(no_authorities());
    }
    WebPkiServerVerifier::builder(Arc::new(store))
        .build()
        .map_err(unusable_authorities)
}

fn authorities(settings: &TlsSettings) -> Result<Vec<CertificateDer<'static>>> {
    match &settings.authority_file {
        Some(file) => read_certificates(file),
        None => Ok(rustls_native_certs::load_native_certs().certs),
    }
}

fn client_identity(
    settings: &TlsSettings,
) -> Result<Option<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>> {
    let (certificate, key) = match (&settings.client_certificate_file, &settings.client_key_file) {
        (Some(certificate), Some(key)) => (certificate, key),
        (None, None) => return Ok(None),
        _ => {
            return Err(DatabaseError::new(
                ErrorKind::Settings,
                "A client certificate needs both the certificate file and the key file.",
            ));
        }
    };
    let data = read(key)?;
    let key = PrivateKeyDer::from_pem_slice(&data).or_else(|_| {
        PrivateKeyDer::try_from(data).map_err(|_| {
            DatabaseError::new(
                ErrorKind::Tls,
                format!(
                    "{} holds no private key that Feather can read. A key with a password has to be saved without one.",
                    key.display()
                ),
            )
        })
    })?;
    Ok(Some((read_certificates(certificate)?, key)))
}

fn read_certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    let data = read(path)?;
    let certificates: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&data)
        .collect::<Result<_, _>>()
        .map_err(|error| {
            DatabaseError::new(
                ErrorKind::Tls,
                format!("{} is not a certificate file.", path.display()),
            )
            .with_detail(error)
        })?;
    Ok(if certificates.is_empty() {
        vec![CertificateDer::from(data)]
    } else {
        certificates
    })
}

fn read(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).map_err(|error| {
        DatabaseError::new(
            ErrorKind::Tls,
            format!("The certificate file {} cannot be read.", path.display()),
        )
        .with_detail(error)
    })
}

fn no_authorities() -> DatabaseError {
    DatabaseError::new(
        ErrorKind::Tls,
        "There is no certificate authority to check the server with. Choose the certificate file of the authority.",
    )
}

fn unusable_authorities(error: impl std::fmt::Display) -> DatabaseError {
    DatabaseError::new(
        ErrorKind::Tls,
        "The certificate authorities of this computer cannot be used.",
    )
    .with_detail(error)
}

/// Accepts every certificate: what `sslmode=require` means.
#[derive(Debug)]
struct AnyServer(Arc<CryptoProvider>);

/// Accepts every certificate that an authority vouches for: what `sslmode=verify-ca` means.
#[derive(Debug)]
struct AnyHostOfAuthority(Arc<WebPkiServerVerifier>);

impl ServerCertVerifier for AnyServer {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            certificate,
            signature,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            certificate,
            signature,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

impl ServerCertVerifier for AnyHostOfAuthority {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match self
            .0
            .verify_server_cert(certificate, intermediates, name, ocsp_response, now)
        {
            // This verifier looks at the name last, after everything else was found to be good.
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) => Ok(ServerCertVerified::assertion()),
            result => result,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0
            .verify_tls12_signature(message, certificate, signature)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0
            .verify_tls13_signature(message, certificate, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_for_every_mode() {
        for mode in [TlsMode::Prefer, TlsMode::Require, TlsMode::VerifyFull] {
            client_config(&TlsSettings::new(mode)).unwrap();
        }
        assert!(
            mysql_options(&TlsSettings::new(TlsMode::Disable), "h")
                .unwrap()
                .is_none()
        );
        let options = mysql_options(&TlsSettings::new(TlsMode::Require), "h")
            .unwrap()
            .unwrap();
        assert!(options.accept_invalid_certs());
        assert_eq!(options.tls_hostname_override(), Some("h"));
    }

    #[test]
    fn files_that_cannot_be_used_are_named() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing.pem");
        let mut settings = TlsSettings::new(TlsMode::VerifyFull);
        settings.authority_file = Some(missing);
        let error = client_config(&settings).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Tls);
        assert!(error.message.contains("missing.pem"));

        let empty = directory.path().join("empty.pem");
        std::fs::write(&empty, "nothing").unwrap();
        settings.authority_file = Some(empty.clone());
        assert_eq!(client_config(&settings).unwrap_err().kind, ErrorKind::Tls);
        assert!(mysql_options(&settings, "h").is_err());

        let mut settings = TlsSettings::new(TlsMode::Require);
        settings.client_certificate_file = Some(empty.clone());
        assert_eq!(
            client_config(&settings).unwrap_err().kind,
            ErrorKind::Settings
        );
        settings.client_key_file = Some(empty);
        assert!(
            client_config(&settings)
                .unwrap_err()
                .message
                .contains("no private key")
        );
    }

    #[test]
    fn the_name_of_a_refused_certificate() {
        let error = |presented: &str| {
            rustls::Error::InvalidCertificate(CertificateError::NotValidForNameContext {
                expected: ServerName::try_from("db.example.com").unwrap(),
                presented: vec![presented.to_string()],
            })
        };
        assert_eq!(
            name_in_refused_certificate(&error("DnsName(\"*.internal\")")).as_deref(),
            Some("feather.internal")
        );
        assert_eq!(
            name_in_refused_certificate(&error("DnsName(\"db\")")).as_deref(),
            Some("db")
        );
        assert_eq!(
            name_in_refused_certificate(&rustls::Error::InvalidCertificate(
                CertificateError::UnknownIssuer
            )),
            None
        );
    }
}
