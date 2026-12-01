//! TLS for the server drivers, matching the pinned TypeScript server mode by mode (manager ruling 2026-12-01):
//! PostgreSQL `require` / `no-verify` and MySQL `REQUIRED` encrypt and accept any peer certificate; `verify-ca` checks
//! the chain only; `verify-full` / `VERIFY_IDENTITY` check the chain and the host name. Handshake signatures are always
//! checked. A CA given in the SSL tab replaces the built-in roots, as Node's `ca` option does.
//!
//! A server certificate that is byte-for-byte one of the certificates in that CA file is trusted as OpenSSL trusts it
//! (a self-signed certificate handed over as its own CA), and only that: its validity dates, the host name
//! (`verify-full`) and the handshake signature are still checked. Verification failures carry the text and code Node
//! gives them (`NodeTlsError`), which `driver.rs` shows the way the pinned server's Details do.
use rustls::{
    client::{
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        WebPkiServerVerifier,
    },
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime},
    CertificateError, ClientConfig, DigitallySignedStruct, Error, RootCertStore, SignatureScheme,
};
use std::net::IpAddr;
use std::sync::Arc;
use x509_cert::{
    der::Decode,
    ext::pkix::{name::GeneralName, SubjectAltName},
    Certificate,
};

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
    pub key_password: Option<String>,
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

/// What Node (OpenSSL) says for a refused certificate: the message of the error and its `code`.
#[derive(Debug, Clone)]
pub(crate) struct NodeTlsError {
    pub message: String,
    pub code: &'static str,
}
impl std::fmt::Display for NodeTlsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for NodeTlsError {}

fn node_error(message: impl Into<String>, code: &'static str) -> Error {
    Error::InvalidCertificate(CertificateError::Other(rustls::OtherError(Arc::new(NodeTlsError { message: message.into(), code }))))
}

/// The Node-style failure somewhere in an error chain (a rustls error travels inside an `io::Error`).
pub(crate) fn node_tls_error(e: &(dyn std::error::Error + 'static)) -> Option<NodeTlsError> {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(err) = cur {
        if let Some(n) = err.downcast_ref::<NodeTlsError>() {
            return Some(n.clone());
        }
        if let Some(Error::InvalidCertificate(CertificateError::Other(o))) = err.downcast_ref::<Error>() {
            if let Some(n) = o.0.downcast_ref::<NodeTlsError>() {
                return Some(n.clone());
            }
        }
        if let Some(inner) = err.downcast_ref::<std::io::Error>().and_then(|io| io.get_ref()) {
            if let Some(n) = node_tls_error(inner) {
                return Some(n);
            }
        }
        cur = err.source();
    }
    None
}

/// The host names a certificate vouches for, the way Node reads them.
struct Names {
    dns: Vec<String>,
    ips: Vec<IpAddr>,
    cn: Option<String>,
    alt: Vec<String>,
}
impl Names {
    fn of(cert: &Certificate) -> Names {
        let mut n = Names { dns: vec![], ips: vec![], cn: None, alt: vec![] };
        if let Ok(Some((_, san))) = cert.tbs_certificate.get::<SubjectAltName>() {
            for g in san.0 {
                match g {
                    GeneralName::DnsName(d) => {
                        n.alt.push(format!("DNS:{d}"));
                        n.dns.push(d.to_string());
                    }
                    GeneralName::IpAddress(o) => {
                        let b = o.as_bytes();
                        let ip = match b.len() {
                            4 => Some(IpAddr::from(<[u8; 4]>::try_from(b).unwrap())),
                            16 => Some(IpAddr::from(<[u8; 16]>::try_from(b).unwrap())),
                            _ => None,
                        };
                        if let Some(ip) = ip {
                            n.alt.push(format!("IP Address:{ip}"));
                            n.ips.push(ip);
                        }
                    }
                    _ => {}
                }
            }
        }
        n.cn = cert.tbs_certificate.subject.to_string().split(',').find_map(|p| p.trim().strip_prefix("CN=").map(str::to_string));
        n
    }
    fn matches(&self, host: &ServerName<'_>) -> bool {
        match host {
            ServerName::IpAddress(ip) => self.ips.contains(&IpAddr::from(*ip)),
            other => {
                let host = other.to_str().to_ascii_lowercase();
                let pool: Vec<String> = if self.dns.is_empty() { self.cn.iter().cloned().collect() } else { self.dns.clone() };
                pool.iter().any(|p| dns_match(&p.to_ascii_lowercase(), &host))
            }
        }
    }
    /// Node's `checkServerIdentity` reason, then the error it raises.
    fn mismatch(&self, host: &ServerName<'_>) -> Error {
        let reason = match host {
            ServerName::IpAddress(ip) => format!(
                "IP: {} is not in the cert's list: {}",
                IpAddr::from(*ip),
                self.ips.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", ")
            ),
            other if !self.dns.is_empty() => format!("Host: {}. is not in the cert's altnames: {}", other.to_str(), self.alt.join(", ")),
            other if self.cn.is_some() => format!("Host: {}. is not cert's CN: {}", other.to_str(), self.cn.clone().unwrap_or_default()),
            _ => "Cert does not contain a DNS name".to_string(),
        };
        node_error(format!("Hostname/IP does not match certificate's altnames: {reason}"), "ERR_TLS_CERT_ALTNAME_INVALID")
    }
}

fn dns_match(pattern: &str, host: &str) -> bool {
    match pattern.strip_prefix("*.") {
        Some(rest) => host.split_once('.').is_some_and(|(label, tail)| !label.is_empty() && tail == rest),
        None => pattern == host,
    }
}

/// The checks that stay when a certificate is trusted because the CA file lists it: its dates and, for `verify-full`, the
/// host name (the handshake signature is checked by the verifier's own methods). The pinned server's TLS stack does not look
/// at the extended key usage of a certificate it trusts that way, so neither does this.
fn check_trusted_leaf(cert: &Certificate, host: &ServerName<'_>, now: UnixTime, full: bool) -> Result<(), Error> {
    let v = &cert.tbs_certificate.validity;
    let now = now.as_secs();
    if now < v.not_before.to_unix_duration().as_secs() {
        return Err(node_error("certificate is not yet valid", "CERT_NOT_YET_VALID"));
    }
    if now > v.not_after.to_unix_duration().as_secs() {
        return Err(node_error("certificate has expired", "CERT_HAS_EXPIRED"));
    }
    let names = Names::of(cert);
    if full && !names.matches(host) {
        return Err(names.mismatch(host));
    }
    Ok(())
}

/// Chain (and, for `Full`, host name) verification with the pinned server's trust rules and error texts.
#[derive(Debug)]
struct PpmVerifier {
    inner: Arc<WebPkiServerVerifier>,
    /// The certificates of the SSL tab's CA file, as sent on the wire.
    anchors: Vec<Vec<u8>>,
    full: bool,
}
impl PpmVerifier {
    fn translate(&self, e: Error, leaf: Option<&Certificate>, intermediates: &[CertificateDer<'_>], host: &ServerName<'_>) -> Error {
        let Error::InvalidCertificate(c) = &e else { return e };
        // webpki refuses a CA certificate used as the server's own and says so instead of "unknown issuer"; for a
        // certificate nobody listed that is the same story OpenSSL tells.
        let ca_as_leaf = matches!(c, CertificateError::Other(o) if format!("{o:?}").contains("CaUsedAsEndEntity"));
        match if ca_as_leaf { &CertificateError::UnknownIssuer } else { c } {
            CertificateError::Expired | CertificateError::ExpiredContext { .. } => node_error("certificate has expired", "CERT_HAS_EXPIRED"),
            CertificateError::InvalidPurpose | CertificateError::InvalidPurposeContext { .. } => node_error("unsupported certificate purpose", "INVALID_PURPOSE"),
            CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => node_error("certificate is not yet valid", "CERT_NOT_YET_VALID"),
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => match leaf {
                Some(l) => Names::of(l).mismatch(host),
                None => e,
            },
            CertificateError::UnknownIssuer => {
                let self_issued = |c: &Certificate| c.tbs_certificate.subject == c.tbs_certificate.issuer;
                if leaf.is_some_and(self_issued) {
                    return node_error("self signed certificate", "DEPTH_ZERO_SELF_SIGNED_CERT");
                }
                match intermediates.last() {
                    None => node_error("unable to verify the first certificate", "UNABLE_TO_VERIFY_LEAF_SIGNATURE"),
                    Some(last) if Certificate::from_der(last.as_ref()).is_ok_and(|c| self_issued(&c)) => {
                        node_error("self signed certificate in certificate chain", "SELF_SIGNED_CERT_IN_CHAIN")
                    }
                    Some(_) => node_error("unable to get local issuer certificate", "UNABLE_TO_GET_ISSUER_CERT_LOCALLY"),
                }
            }
            _ => e,
        }
    }
}
impl ServerCertVerifier for PpmVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let leaf = Certificate::from_der(end_entity.as_ref()).ok();
        if let Some(cert) = &leaf {
            if self.anchors.iter().any(|a| a.as_slice() == end_entity.as_ref()) {
                return check_trusted_leaf(cert, server_name, now, self.full).map(|_| ServerCertVerified::assertion());
            }
        }
        match self.inner.verify_server_cert(end_entity, intermediates, server_name, ocsp, now) {
            Ok(v) => Ok(v),
            // webpki checks the chain before the name, so a name error means the chain was good.
            Err(Error::InvalidCertificate(CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. })) if !self.full => {
                Ok(ServerCertVerified::assertion())
            }
            Err(e) => Err(self.translate(e, leaf.as_ref(), intermediates, server_name)),
        }
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        self.inner.verify_tls12_signature(m, c, d)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        self.inner.verify_tls13_signature(m, c, d)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

pub(crate) const BAD_DECRYPT: &str = "BoringSSL error:1e000065:Cipher functions:OPENSSL_internal:BAD_DECRYPT";
pub(crate) const NO_PEM_BLOCK: &str = "BoringSSL error:0900006e:PEM routines:OPENSSL_internal:NO_START_LINE";

fn read_host_file(path: &str, what: &str) -> Result<Vec<u8>, String> {
    let full = if let Some(rest) = path.strip_prefix("~/") {
        std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(rest)).unwrap_or_else(|| path.into())
    } else {
        path.into()
    };
    std::fs::read(&full).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("Cannot read the {what} {path}: no such file on the PPM host"),
        _ => format!("Cannot read the {what} {path}: {e}"),
    })
}

/// A rustls client config for the mode and the SSL tab's files (read now, so a certificate replaced on disk is used by the next connection).
pub(crate) fn client_config(verify: Verify, files: &Files) -> Result<ClientConfig, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = RootCertStore::empty();
    let mut anchors: Vec<Vec<u8>> = vec![];
    if files.ca.is_none() {
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }
    if let Some(ca) = &files.ca {
        let pem = read_host_file(ca, "CA certificate")?;
        let mut added = 0;
        for cert in rustls_pemfile::certs(&mut pem.as_slice()) {
            let cert = cert.map_err(|e| format!("The CA certificate {ca} is not PEM: {e}"))?;
            anchors.push(cert.as_ref().to_vec());
            roots.add(cert).map_err(|e| format!("The CA certificate {ca} was refused: {e}"))?;
            added += 1;
        }
        if added == 0 {
            // The text (and, in driver.rs, the code) the pinned server's TLS stack gives a file with no PEM block in it.
            return Err(NO_PEM_BLOCK.to_string());
        }
    }
    let roots = Arc::new(roots);
    let builder = ClientConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions().map_err(|e| e.to_string())?;
    let verifier: Arc<dyn ServerCertVerifier> = match verify {
        Verify::None => Arc::new(Unchecked(provider)),
        Verify::Full | Verify::Chain => Arc::new(PpmVerifier {
            inner: WebPkiServerVerifier::builder_with_provider(roots, provider).build().map_err(|e| e.to_string())?,
            anchors,
            full: verify == Verify::Full,
        }),
    };
    let builder = builder.dangerous().with_custom_certificate_verifier(verifier);
    match (&files.cert, &files.key) {
        (Some(cert), Some(key)) => {
            let cert_pem = read_host_file(cert, "certificate")?;
            let chain: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut cert_pem.as_slice())
                .collect::<Result<_, _>>()
                .map_err(|e| format!("The certificate {cert} is not PEM: {e}"))?;
            let key_pem = read_host_file(key, "key file")?;
            let encrypted = key_pem.split(|b| *b == b'\n').any(|line| line.starts_with(b"-----BEGIN ENCRYPTED PRIVATE KEY-----") || line.starts_with(b"Proc-Type: 4,ENCRYPTED"));
            let key: PrivateKeyDer<'static> = if encrypted {
                let passphrase = files.key_password.as_deref().unwrap_or_default();
                let private = openssl::pkey::PKey::private_key_from_pem_passphrase(&key_pem, passphrase.as_bytes())
                    .map_err(|err| {
                        if err.errors().iter().any(|e| e.reason() == Some("bad decrypt")) {
                            BAD_DECRYPT.to_owned()
                        } else {
                            "Unable to read the encrypted certificate key file".to_owned()
                        }
                    })?;
                PrivateKeyDer::Pkcs8(private.private_key_to_pkcs8().map_err(|e| e.to_string())?.into())
            } else {
                rustls_pemfile::private_key(&mut key_pem.as_slice())
                    .map_err(|e| format!("The key file {key} is not PEM: {e}"))?
                    .ok_or_else(|| format!("The key file {key} holds no private key"))?
            };
            builder.with_client_auth_cert(chain, key).map_err(|e| e.to_string())
        }
        _ => Ok(builder.with_no_client_auth()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_covers_exactly_one_leftmost_label() {
        assert!(dns_match("*.example.com", "db.example.com"));
        assert!(!dns_match("*.example.com", "example.com"));
        assert!(!dns_match("*.example.com", "a.b.example.com"));
        assert!(dns_match("localhost", "localhost"));
        assert!(!dns_match("localhost", "localhost.evil"));
    }

    #[test]
    fn a_node_failure_is_found_inside_an_io_error() {
        let rustls_error = node_error("certificate has expired", "CERT_HAS_EXPIRED");
        let io = std::io::Error::new(std::io::ErrorKind::InvalidData, rustls_error);
        let found = node_tls_error(&io).expect("found");
        assert_eq!((found.message.as_str(), found.code), ("certificate has expired", "CERT_HAS_EXPIRED"));
        assert!(node_tls_error(&std::io::Error::other("plain")).is_none());
    }
}
