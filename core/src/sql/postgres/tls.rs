use std::sync::Arc;

use rustls::{
    ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use tokio_postgres::config::SslMode;
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::{
    model::{SqlConfig, TlsMode},
    sql::{Result, SqlError, tls::trusted_roots},
};

pub(super) fn ssl_mode(mode: TlsMode) -> SslMode {
    match mode {
        TlsMode::Disable => SslMode::Disable,
        TlsMode::Prefer => SslMode::Prefer,
        // tokio-postgres leaves the certificate to the connector.
        TlsMode::Require | TlsMode::VerifyFull => SslMode::Require,
    }
}

#[expect(
    deprecated,
    reason = "ring lacks post-quantum key exchange, but the workspace already builds it and aws-lc-rs needs CMake and NASM on Windows"
)]
pub(super) fn connector(
    config: &SqlConfig,
    tls_host_override: Option<&str>,
) -> Result<MakeRustlsConnect> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions");
    let builder = match config.tls {
        TlsMode::VerifyFull => {
            let mut roots = RootCertStore::empty();
            roots.add_parsable_certificates(trusted_roots(config.ca_file.as_deref())?);
            match tls_host_override {
                Some(target_host) => {
                    let server_name =
                        ServerName::try_from(target_host.to_owned()).map_err(|err| {
                            SqlError::Connection(format!(
                                "invalid TLS host name {target_host:?}: {err}"
                            ))
                        })?;
                    let inner =
                        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
                            .build()
                            .map_err(|err| {
                                SqlError::Connection(format!(
                                    "could not build TLS certificate verifier: {err}"
                                ))
                            })?;
                    builder
                        .dangerous()
                        .with_custom_certificate_verifier(Arc::new(TargetHostVerifier {
                            inner,
                            server_name,
                        }))
                }
                None => builder.with_root_certificates(roots),
            }
        }
        TlsMode::Disable | TlsMode::Prefer | TlsMode::Require => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCertificate(provider))),
    };
    Ok(MakeRustlsConnect::new(builder.with_no_client_auth()))
}

/// Verifies the server certificate against the real remote host name instead of
/// the local loopback address used by an SSH tunnel.
#[derive(Debug)]
struct TargetHostVerifier {
    inner: Arc<WebPkiServerVerifier>,
    server_name: ServerName<'static>,
}

impl ServerCertVerifier for TargetHostVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.inner.verify_server_cert(
            end_entity,
            intermediates,
            &self.server_name,
            ocsp_response,
            now,
        )
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// Skips the certificate check but still checks the handshake signatures, so
/// the server must hold the key for the certificate it sends.
#[derive(Debug)]
struct AnyCertificate(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyCertificate {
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
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verify_full_config(host: &str) -> SqlConfig {
        SqlConfig {
            host: host.into(),
            port: 5432,
            user: "krust".into(),
            database: Some("krust".into()),
            tls: TlsMode::VerifyFull,
            ca_file: None,
            ssh: None,
            shown_schemas: None,
        }
    }

    #[test]
    fn verify_full_with_tunnel_host_override_checks_server_name_syntax() {
        let valid = verify_full_config("db.internal");
        assert!(connector(&valid, Some("db.internal")).is_ok());
        assert!(connector(&valid, Some("10.0.0.5")).is_ok());

        let invalid = verify_full_config("not a valid host!");
        let err = connector(&invalid, Some("not a valid host!"))
            .err()
            .expect("invalid TLS host name should fail");
        assert!(
            matches!(&err, SqlError::Connection(msg) if msg.contains("invalid TLS host name")),
            "{err:?}"
        );
    }
}
