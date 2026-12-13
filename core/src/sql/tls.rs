//! TLS for every driver: the certificates that [`TlsMode::VerifyFull`]
//! trusts, and connection errors in plain words.
//!
//! [`TlsMode::VerifyFull`]: crate::model::TlsMode::VerifyFull

use std::{error::Error, io, path::Path};

use rustls::{
    CertificateError, RootCertStore,
    pki_types::{CertificateDer, pem::PemObject as _},
};

use super::{Result, SqlError};

/// The certificates in `ca_file`, or the system's trusted roots when there
/// is none. A CA file replaces the system's roots, as `libpq`'s
/// `sslrootcert` does.
pub(super) fn trusted_roots(ca_file: Option<&Path>) -> Result<Vec<CertificateDer<'static>>> {
    let (certs, source) = match ca_file {
        Some(path) => {
            let certs = CertificateDer::pem_file_iter(path)
                .and_then(|certs| certs.collect::<Result<Vec<_>, _>>())
                .map_err(|error| {
                    SqlError::Connection(format!(
                        "could not read the CA file {}: {error}",
                        path.display()
                    ))
                })?;
            (certs, format!("the CA file {}", path.display()))
        }
        None => (
            rustls_native_certs::load_native_certs().certs,
            "the system's certificate store".to_owned(),
        ),
    };
    // The system's store may hold a root that rustls cannot use; leave it out.
    let usable: Vec<_> = certs
        .into_iter()
        .filter(|cert| RootCertStore::empty().add(cert.clone()).is_ok())
        .collect();
    if usable.is_empty() {
        return Err(SqlError::Connection(format!(
            "no usable CA certificate in {source}"
        )));
    }
    Ok(usable)
}

/// A connection error with its causes, as one line. A failed certificate
/// check says so in plain words.
pub(super) fn connection_error(error: &(dyn Error + 'static)) -> SqlError {
    let mut parts: Vec<String> = Vec::new();
    let mut next = Some(error);
    while let Some(error) = next {
        if let Some(rustls::Error::InvalidCertificate(problem)) = error.downcast_ref() {
            return SqlError::Connection(match problem {
                CertificateError::UnknownIssuer => {
                    "the server's certificate is not signed by a trusted authority".into()
                }
                problem => format!("the server's certificate failed the check: {problem}"),
            });
        }
        // An `io::Error` prints the error it wraps, so skip the repeat.
        let text = error.to_string();
        if parts.last() != Some(&text) {
            parts.push(text);
        }
        next = match error.downcast_ref::<io::Error>() {
            // `io::Error::source` skips the error it wraps.
            Some(io) => io.get_ref().map(|inner| inner as &(dyn Error + 'static)),
            None => error.source(),
        };
    }
    SqlError::Connection(parts.join(": "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_certificate_check_reads_in_plain_words() {
        let unknown = io::Error::new(
            io::ErrorKind::InvalidData,
            rustls::Error::InvalidCertificate(CertificateError::UnknownIssuer),
        );
        assert_eq!(
            connection_error(&unknown),
            SqlError::Connection(
                "the server's certificate is not signed by a trusted authority".into()
            )
        );
        let expired = io::Error::new(
            io::ErrorKind::InvalidData,
            rustls::Error::InvalidCertificate(CertificateError::Expired),
        );
        assert_eq!(
            connection_error(&expired),
            SqlError::Connection("the server's certificate failed the check: Expired".into())
        );
        let refused = io::Error::new(io::ErrorKind::ConnectionRefused, "refused");
        assert_eq!(
            connection_error(&refused),
            SqlError::Connection("refused".into())
        );
    }

    #[test]
    fn a_ca_file_must_hold_a_certificate() {
        let SqlError::Connection(missing) =
            trusted_roots(Some(Path::new("no-such-ca.pem"))).unwrap_err()
        else {
            panic!("a connection error");
        };
        assert!(
            missing.starts_with("could not read the CA file no-such-ca.pem"),
            "{missing}"
        );
        let empty = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(empty.path(), "not a certificate").unwrap();
        assert_eq!(
            trusted_roots(Some(empty.path())),
            Err(SqlError::Connection(format!(
                "no usable CA certificate in the CA file {}",
                empty.path().display()
            )))
        );
    }

    #[test]
    fn without_a_ca_file_the_system_roots_apply() {
        assert!(!trusted_roots(None).unwrap().is_empty());
    }
}
