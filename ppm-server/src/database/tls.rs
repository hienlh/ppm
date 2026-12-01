//! TLS for the server drivers, matching the pinned TypeScript server mode by mode (manager ruling 2026-12-01):
//! PostgreSQL `require` / `no-verify` and MySQL `REQUIRED` encrypt and accept any peer certificate; `verify-ca` checks
//! the chain only; `verify-full` / `VERIFY_IDENTITY` check the chain and the host name. Handshake signatures are always
//! checked. A CA given in the SSL tab replaces the built-in roots, as Node's `ca` option does.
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
    /// Encrypted, the certificate is not checked (`require`, `no-verify`, `REQUIRED`).
    None,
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
struct Unchecked(Arc<rustls::crypto::CryptoProvider>);
impl ServerCertVerifier for Unchecked {
    fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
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
    if files.ca.is_none() {
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }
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
    let verifier: Arc<dyn ServerCertVerifier> = match verify {
        Verify::None => Arc::new(Unchecked(provider)),
        Verify::Full => WebPkiServerVerifier::builder_with_provider(roots, provider).build().map_err(|e| e.to_string())?,
        Verify::Chain => Arc::new(ChainOnly(WebPkiServerVerifier::builder_with_provider(roots, provider).build().map_err(|e| e.to_string())?)),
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
