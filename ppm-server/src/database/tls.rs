//! Validated TLS for the server drivers. Every mode checks the certificate chain; none turns certificate checks off.
//!
//! The pinned TypeScript server maps `sslmode=require` / `no-verify` to "encrypted, certificate not checked". This
//! port deliberately does not: those modes verify the chain and the name like `verify-full`, and `verify-ca` verifies the
//! chain but not the name. A server with a self-signed certificate needs its CA given in the SSL tab.
use rustls::{
    client::{
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        WebPkiServerVerifier,
    },
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime},
    CertificateError, ClientConfig, DigitallySignedStruct, Error, RootCertStore, SignatureScheme,
};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Verify {
    /// Chain and host name.
    Full,
    /// Chain only.
    Chain,
}

#[derive(Default, Clone)]
pub(crate) struct Files {
    pub ca: Option<String>,
    pub cert: Option<String>,
    pub key: Option<String>,
}

#[derive(Debug)]
struct ChainOnly(Arc<WebPkiServerVerifier>);
impl ServerCertVerifier for ChainOnly {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        match self.0.verify_server_cert(end_entity, intermediates, server_name, ocsp, now) {
            Err(Error::InvalidCertificate(CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. })) => {
                Ok(ServerCertVerified::assertion())
            }
            other => other,
        }
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        self.0.verify_tls12_signature(m, c, d)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        self.0.verify_tls13_signature(m, c, d)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

fn read_host_file(path: &str, what: &str) -> Result<Vec<u8>, String> {
    let full = if let Some(rest) = path.strip_prefix("~/") {
        std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(rest)).unwrap_or_else(|| path.into())
    } else {
        path.into()
    };
    std::fs::read(&full).map_err(|e| format!("Cannot read the {what} {path}: {e}"))
}

/// A rustls client config for the mode and the SSL tab's files (read now, so a certificate replaced on disk is used by the next connection).
pub(crate) fn client_config(verify: Verify, files: &Files) -> Result<ClientConfig, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(ca) = &files.ca {
        let pem = read_host_file(ca, "CA certificate")?;
        let mut added = 0;
        for cert in rustls_pemfile::certs(&mut pem.as_slice()) {
            roots.add(cert.map_err(|e| format!("The CA certificate {ca} is not PEM: {e}"))?).map_err(|e| format!("The CA certificate {ca} was refused: {e}"))?;
            added += 1;
        }
        if added == 0 {
            return Err(format!("The CA certificate {ca} holds no certificate"));
        }
    }
    let roots = Arc::new(roots);
    let builder = ClientConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions().map_err(|e| e.to_string())?;
    let inner = WebPkiServerVerifier::builder_with_provider(roots, provider).build().map_err(|e| e.to_string())?;
    let verifier: Arc<dyn ServerCertVerifier> = match verify {
        Verify::Full => inner,
        Verify::Chain => Arc::new(ChainOnly(inner)),
    };
    let builder = builder.dangerous().with_custom_certificate_verifier(verifier);
    match (&files.cert, &files.key) {
        (Some(cert), Some(key)) => {
            let cert_pem = read_host_file(cert, "certificate")?;
            let chain: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut cert_pem.as_slice())
                .collect::<Result<_, _>>()
                .map_err(|e| format!("The certificate {cert} is not PEM: {e}"))?;
            let key_pem = read_host_file(key, "key file")?;
            let key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut key_pem.as_slice())
                .map_err(|e| format!("The key file {key} is not PEM: {e}"))?
                .ok_or_else(|| format!("The key file {key} holds no private key (a key protected by a password is not supported here)"))?;
            builder.with_client_auth_cert(chain, key).map_err(|e| e.to_string())
        }
        _ => Ok(builder.with_no_client_auth()),
    }
}
