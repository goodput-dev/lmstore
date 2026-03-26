//! TLS configuration and certificate loading for LMQL server.
//!
//! Supports:
//! - Server-side TLS for HTTP and gRPC
//! - Optional mTLS (mutual TLS) with client certificates
//! - PEM-encoded certificates and keys

use lmql_core::TlsConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::Arc;
use thiserror::Error;
use tokio_rustls::TlsAcceptor;
use tracing::info;

/// TLS-related errors
#[derive(Error, Debug)]
pub enum TlsError {
    #[error("Failed to read certificate file: {0}")]
    CertRead(#[from] std::io::Error),

    #[error("No certificates found in certificate file")]
    NoCertificates,

    #[error("No private keys found in key file")]
    NoPrivateKeys,

    #[error("Invalid private key format")]
    InvalidPrivateKey,

    #[error("TLS configuration error: {0}")]
    Config(#[from] rustls::Error),

    #[error("Client verifier configuration error: {0}")]
    VerifierBuilder(String),

    #[error("Certificate path does not exist: {0}")]
    CertNotFound(String),

    #[error("Key path does not exist: {0}")]
    KeyNotFound(String),
}

/// Result type for TLS operations
pub type TlsResult<T> = Result<T, TlsError>;

/// Load certificates from a PEM file
fn load_certs(path: &Path) -> TlsResult<Vec<CertificateDer<'static>>> {
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()?;

    if certs.is_empty() {
        return Err(TlsError::NoCertificates);
    }

    Ok(certs)
}

/// Load a private key from a PEM file
fn load_private_key(path: &Path) -> TlsResult<PrivateKeyDer<'static>> {
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);

    // Try to read as PKCS#8 first, then RSA, then EC
    for item in rustls_pemfile::read_all(&mut reader) {
        match item? {
            rustls_pemfile::Item::Pkcs1Key(key) => {
                return Ok(PrivateKeyDer::Pkcs1(key));
            }
            rustls_pemfile::Item::Pkcs8Key(key) => {
                return Ok(PrivateKeyDer::Pkcs8(key));
            }
            rustls_pemfile::Item::Sec1Key(key) => {
                return Ok(PrivateKeyDer::Sec1(key));
            }
            _ => continue,
        }
    }

    Err(TlsError::NoPrivateKeys)
}

/// Build a rustls ServerConfig from LMQL TlsConfig
pub fn build_server_config(config: &TlsConfig) -> TlsResult<ServerConfig> {
    // Validate paths exist
    if !config.cert_path.exists() {
        return Err(TlsError::CertNotFound(
            config.cert_path.display().to_string(),
        ));
    }
    if !config.key_path.exists() {
        return Err(TlsError::KeyNotFound(config.key_path.display().to_string()));
    }

    info!(
        cert_path = %config.cert_path.display(),
        key_path = %config.key_path.display(),
        "Loading TLS certificates"
    );

    let certs = load_certs(&config.cert_path)?;
    let key = load_private_key(&config.key_path)?;

    let builder = if config.require_client_cert {
        // mTLS: require and validate client certificates
        let ca_cert_path = config.ca_cert_path.as_ref().ok_or_else(|| {
            TlsError::Config(rustls::Error::General(
                "CA certificate required for mTLS".to_string(),
            ))
        })?;

        let ca_certs = load_certs(ca_cert_path)?;
        let mut root_store = rustls::RootCertStore::empty();
        for cert in ca_certs {
            root_store.add(cert)?;
        }

        let client_verifier =
            rustls::server::WebPkiClientVerifier::builder(Arc::new(root_store))
                .build()
                .map_err(|e| TlsError::VerifierBuilder(e.to_string()))?;

        ServerConfig::builder()
            .with_client_cert_verifier(client_verifier)
            .with_single_cert(certs, key)?
    } else {
        // Standard TLS: no client certificate required
        ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(certs, key)?
    };

    Ok(builder)
}

/// Create a TLS acceptor for accepting incoming connections
pub fn build_tls_acceptor(config: &TlsConfig) -> TlsResult<TlsAcceptor> {
    let server_config = build_server_config(config)?;
    Ok(TlsAcceptor::from(Arc::new(server_config)))
}

/// Build a tonic ServerTlsConfig for gRPC TLS
pub fn build_grpc_tls_config(config: &TlsConfig) -> TlsResult<tonic::transport::ServerTlsConfig> {
    use tonic::transport::{Certificate, Identity, ServerTlsConfig};

    // Read cert and key files
    let cert_pem = std::fs::read_to_string(&config.cert_path)?;
    let key_pem = std::fs::read_to_string(&config.key_path)?;

    let identity = Identity::from_pem(&cert_pem, &key_pem);
    let mut tls_config = ServerTlsConfig::new().identity(identity);

    // Add CA cert for client verification if mTLS is enabled
    if config.require_client_cert {
        if let Some(ca_path) = &config.ca_cert_path {
            let ca_pem = std::fs::read_to_string(ca_path)?;
            let ca_cert = Certificate::from_pem(&ca_pem);
            tls_config = tls_config.client_ca_root(ca_cert);
        }
    }

    Ok(tls_config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_tls_config_validation() {
        let config = TlsConfig {
            enabled: true,
            cert_path: PathBuf::from("/nonexistent/cert.pem"),
            key_path: PathBuf::from("/nonexistent/key.pem"),
            ca_cert_path: None,
            require_client_cert: false,
        };

        let result = build_server_config(&config);
        assert!(result.is_err());

        match result.unwrap_err() {
            TlsError::CertNotFound(path) => {
                assert!(path.contains("nonexistent"));
            }
            other => panic!("Unexpected error: {other:?}"),
        }
    }
}
