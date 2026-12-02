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
            let encrypted = key_pem.split(|b| *b == b'\n').any(|line| {
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                line.starts_with(b"-----BEGIN ENCRYPTED PRIVATE KEY-----")
                    || line.starts_with(b"Proc-Type: 4,ENCRYPTED")
            });
            let key: PrivateKeyDer<'static> = if encrypted {
                let passphrase = files.key_password.as_deref().unwrap_or_default();
                decrypt_encrypted_pem_key(&key_pem, passphrase)?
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

const UNREADABLE_ENCRYPTED_KEY: &str = "Unable to read the encrypted certificate key file";
const MAX_PKCS8_SCRYPT_MEMORY_BYTES: u64 = 256 * 1024 * 1024;
const MAX_PKCS8_SCRYPT_WORK_BYTES: u64 = 256 * 1024 * 1024;
const MAX_PKCS8_PBKDF2_ITERATIONS: u32 = 2_000_000;

fn validate_pkcs8_scheme(scheme: &pkcs8::pkcs5::EncryptionScheme) -> Result<(), String> {
    use pkcs8::pkcs5::{pbes2::Kdf, EncryptionScheme};
    let EncryptionScheme::Pbes2(pbes2) = scheme else {
        return Err(UNREADABLE_ENCRYPTED_KEY.to_owned());
    };
    match &pbes2.kdf {
        Kdf::Scrypt(params) => {
            let n = params.cost_parameter;
            let r = u64::from(params.block_size);
            let p = u64::from(params.parallelization);
            if n < 2 || !n.is_power_of_two() || r == 0 || p == 0 {
                return Err(UNREADABLE_ENCRYPTED_KEY.to_owned());
            }
            let mem_v = 128u64
                .checked_mul(n)
                .and_then(|v| v.checked_mul(r))
                .ok_or_else(|| UNREADABLE_ENCRYPTED_KEY.to_owned())?;
            let mem_b = 128u64
                .checked_mul(r)
                .and_then(|v| v.checked_mul(p))
                .ok_or_else(|| UNREADABLE_ENCRYPTED_KEY.to_owned())?;
            let mem_xy = 256u64
                .checked_mul(r)
                .ok_or_else(|| UNREADABLE_ENCRYPTED_KEY.to_owned())?;
            let total_mem = mem_v
                .checked_add(mem_b)
                .and_then(|v| v.checked_add(mem_xy))
                .ok_or_else(|| UNREADABLE_ENCRYPTED_KEY.to_owned())?;
            let total_work = mem_v
                .checked_mul(p)
                .ok_or_else(|| UNREADABLE_ENCRYPTED_KEY.to_owned())?;
            if total_mem > MAX_PKCS8_SCRYPT_MEMORY_BYTES || total_work > MAX_PKCS8_SCRYPT_WORK_BYTES {
                return Err(UNREADABLE_ENCRYPTED_KEY.to_owned());
            }
            Ok(())
        }
        Kdf::Pbkdf2(params) => {
            if params.iteration_count == 0 || params.iteration_count > MAX_PKCS8_PBKDF2_ITERATIONS {
                return Err(UNREADABLE_ENCRYPTED_KEY.to_owned());
            }
            Ok(())
        }
        _ => Err(UNREADABLE_ENCRYPTED_KEY.to_owned()),
    }
}

fn decrypt_encrypted_pem_key(key_pem: &[u8], passphrase: &str) -> Result<PrivateKeyDer<'static>, String> {
    let pem_str = std::str::from_utf8(key_pem).map_err(|_| UNREADABLE_ENCRYPTED_KEY.to_owned())?;
    if pem_str
        .lines()
        .any(|line| line.trim() == "-----BEGIN ENCRYPTED PRIVATE KEY-----")
    {
        return decrypt_pkcs8_pem(pem_str, passphrase);
    }
    decrypt_legacy_pem(pem_str, passphrase)
}

fn decrypt_pkcs8_pem(pem_str: &str, passphrase: &str) -> Result<PrivateKeyDer<'static>, String> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    const BEGIN: &str = "-----BEGIN ENCRYPTED PRIVATE KEY-----";
    const END: &str = "-----END ENCRYPTED PRIVATE KEY-----";

    let mut lines = pem_str.lines();
    let mut found_begin = false;
    for raw in lines.by_ref() {
        if raw.trim() == BEGIN {
            found_begin = true;
            break;
        }
    }
    if !found_begin {
        return Err(UNREADABLE_ENCRYPTED_KEY.to_owned());
    }
    let mut body_b64 = String::new();
    let mut saw_end = false;
    for raw in lines {
        let line = raw.trim();
        if line == END {
            saw_end = true;
            break;
        }
        if !line.is_empty() {
            body_b64.push_str(line);
        }
    }
    if !saw_end || body_b64.is_empty() {
        return Err(UNREADABLE_ENCRYPTED_KEY.to_owned());
    }
    let der = STANDARD
        .decode(body_b64.as_bytes())
        .map_err(|_| UNREADABLE_ENCRYPTED_KEY.to_owned())?;
    let info = pkcs8::EncryptedPrivateKeyInfoRef::try_from(der.as_slice())
        .map_err(|_| UNREADABLE_ENCRYPTED_KEY.to_owned())?;
    validate_pkcs8_scheme(&info.encryption_algorithm)?;
    let doc = info.decrypt(passphrase.as_bytes()).map_err(|err| match err {
        pkcs8::Error::EncryptedPrivateKey(pkcs8::pkcs5::Error::DecryptFailed)
        | pkcs8::Error::Asn1(_) => BAD_DECRYPT.to_owned(),
        _ => UNREADABLE_ENCRYPTED_KEY.to_owned(),
    })?;
    pkcs8::PrivateKeyInfoRef::try_from(doc.as_bytes()).map_err(|_| BAD_DECRYPT.to_owned())?;
    Ok(PrivateKeyDer::Pkcs8(doc.as_bytes().to_vec().into()))
}

fn evp_bytes_to_key_md5(passphrase: &[u8], salt: &[u8], key_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(key_len + 16);
    let mut prev: Option<[u8; 16]> = None;
    while out.len() < key_len {
        let mut ctx = md5::Context::new();
        if let Some(p) = prev {
            ctx.consume(p);
        }
        ctx.consume(passphrase);
        ctx.consume(salt);
        let digest: [u8; 16] = ctx.finalize().into();
        out.extend_from_slice(&digest);
        prev = Some(digest);
    }
    out.truncate(key_len);
    out
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    let bytes = hex.trim().as_bytes();
    if bytes.is_empty() || bytes.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

fn decrypt_legacy_pem(pem_str: &str, passphrase: &str) -> Result<PrivateKeyDer<'static>, String> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use cbc::cipher::{block_padding::Pkcs7, BlockModeDecrypt, KeyIvInit};
    use pkcs8::der::{Decode, Tagged};

    let mut lines = pem_str.lines();
    let label = loop {
        let line = lines
            .next()
            .ok_or_else(|| UNREADABLE_ENCRYPTED_KEY.to_owned())?
            .trim();
        if let Some(rest) = line.strip_prefix("-----BEGIN ").and_then(|s| s.strip_suffix("-----")) {
            if rest.ends_with("PRIVATE KEY") {
                break rest;
            }
        }
    };
    let end_marker = format!("-----END {label}-----");
    let mut proc_encrypted = false;
    let mut dek_info: Option<(String, Vec<u8>)> = None;
    let mut body_b64 = String::new();
    let mut in_headers = true;
    let mut saw_end = false;
    for raw in lines {
        let line = raw.trim();
        if line == end_marker {
            saw_end = true;
            break;
        }
        if in_headers {
            if line.is_empty() {
                in_headers = false;
                continue;
            }
            if let Some((k, v)) = line.split_once(':') {
                let k = k.trim();
                let v = v.trim();
                if k.eq_ignore_ascii_case("Proc-Type") && v.eq_ignore_ascii_case("4,ENCRYPTED") {
                    proc_encrypted = true;
                } else if k.eq_ignore_ascii_case("DEK-Info") {
                    if let Some((algo, iv_hex)) = v.split_once(',') {
                        if let Some(iv) = decode_hex(iv_hex) {
                            dek_info = Some((algo.trim().to_ascii_uppercase(), iv));
                        }
                    }
                }
                continue;
            }
            in_headers = false;
        }
        if !line.is_empty() {
            body_b64.push_str(line);
        }
    }
    let (algo, iv) = dek_info.ok_or_else(|| UNREADABLE_ENCRYPTED_KEY.to_owned())?;
    if !saw_end || !proc_encrypted || iv.len() < 8 || body_b64.is_empty() {
        return Err(UNREADABLE_ENCRYPTED_KEY.to_owned());
    }
    let ciphertext = STANDARD
        .decode(body_b64.as_bytes())
        .map_err(|_| UNREADABLE_ENCRYPTED_KEY.to_owned())?;
    let salt = &iv[..8];
    let plain = match algo.as_str() {
        "AES-128-CBC" => {
            let key = evp_bytes_to_key_md5(passphrase.as_bytes(), salt, 16);
            cbc::Decryptor::<aes::Aes128>::new_from_slices(&key, &iv)
                .map_err(|_| UNREADABLE_ENCRYPTED_KEY.to_owned())?
                .decrypt_padded_vec::<Pkcs7>(&ciphertext)
                .map_err(|_| BAD_DECRYPT.to_owned())?
        }
        "AES-192-CBC" => {
            let key = evp_bytes_to_key_md5(passphrase.as_bytes(), salt, 24);
            cbc::Decryptor::<aes::Aes192>::new_from_slices(&key, &iv)
                .map_err(|_| UNREADABLE_ENCRYPTED_KEY.to_owned())?
                .decrypt_padded_vec::<Pkcs7>(&ciphertext)
                .map_err(|_| BAD_DECRYPT.to_owned())?
        }
        "AES-256-CBC" => {
            let key = evp_bytes_to_key_md5(passphrase.as_bytes(), salt, 32);
            cbc::Decryptor::<aes::Aes256>::new_from_slices(&key, &iv)
                .map_err(|_| UNREADABLE_ENCRYPTED_KEY.to_owned())?
                .decrypt_padded_vec::<Pkcs7>(&ciphertext)
                .map_err(|_| BAD_DECRYPT.to_owned())?
        }
        "DES-EDE3-CBC" => {
            let key = evp_bytes_to_key_md5(passphrase.as_bytes(), salt, 24);
            cbc::Decryptor::<des::TdesEde3>::new_from_slices(&key, &iv)
                .map_err(|_| UNREADABLE_ENCRYPTED_KEY.to_owned())?
                .decrypt_padded_vec::<Pkcs7>(&ciphertext)
                .map_err(|_| BAD_DECRYPT.to_owned())?
        }
        _ => return Err(UNREADABLE_ENCRYPTED_KEY.to_owned()),
    };
    let any = pkcs8::der::AnyRef::from_der(&plain).map_err(|_| BAD_DECRYPT.to_owned())?;
    if any.tag() != pkcs8::der::Tag::Sequence {
        return Err(BAD_DECRYPT.to_owned());
    }
    match label {
        "RSA PRIVATE KEY" => Ok(PrivateKeyDer::Pkcs1(plain.into())),
        "EC PRIVATE KEY" => Ok(PrivateKeyDer::Sec1(plain.into())),
        "PRIVATE KEY" => Ok(PrivateKeyDer::Pkcs8(plain.into())),
        _ => Err(UNREADABLE_ENCRYPTED_KEY.to_owned()),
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

    #[test]
    fn decrypts_pkcs8_and_legacy_encrypted_private_keys_and_maps_errors() {
        // Throwaway EC P-256 key encrypted with OpenSSL:
        // `openssl pkcs8 -topk8 -v2 aes-256-cbc -passout pass:fixture-key`
        let pkcs8_pem = b"-----BEGIN ENCRYPTED PRIVATE KEY-----
MIH0MF8GCSqGSIb3DQEFDTBSMDEGCSqGSIb3DQEFDDAkBBD5ckzQj1GXf9WfN5l9
cVUgAgIIADAMBggqhkiG9w0CCQUAMB0GCWCGSAFlAwQBKgQQ9K2DjImLdsQMPqBJ
0YwiLQSBkPDZq8Rkq5x+4f9Qt1kmZ7kbUhaGXXAqko857cghpYsPoJZXYA82yxBV
urLHlXttNciootb/Q8m2AibBAU31xXrhrN3rHTwUDSTl2obcJVMewDA3P0uixYMU
Sl8N0Bo7ToDaj25CaKl1P98lTybgBZXEEt5/zaj5MX16ALVLuZ8exHkdwchDfmFe
s4LnTRJ/Tw==
-----END ENCRYPTED PRIVATE KEY-----";
        // Same throwaway key in legacy OpenSSL PEM encryption:
        // `openssl ec -aes256 -passout pass:legacy-key`
        let legacy_pem = b"-----BEGIN EC PRIVATE KEY-----
Proc-Type: 4,ENCRYPTED
DEK-Info: AES-256-CBC,D25A46BCA1B740BEDE110B04F5E6B7A0

htUKNWzCaY7BwQHe/q6GRf8L6Tm5/ptwnIWvLt1cMHJwM2nW4rc+8O+nW7HXPVUw
VsJ1Gcmtj7dQSF2tw/gSS9ryu5+I3ncEm7mvpMqOfmjLE4gBv9tLCoIagTPuB3U+
EJ9YGN2xJ6mqH3yMPkzqThoDIy9RGkwtmUquI2yK3cE=
-----END EC PRIVATE KEY-----";

        let provider = rustls::crypto::ring::default_provider();

        let k1 = decrypt_encrypted_pem_key(pkcs8_pem, "fixture-key").expect("decrypt pkcs8 key");
        assert!(matches!(k1, PrivateKeyDer::Pkcs8(_)));
        provider.key_provider.load_private_key(k1).expect("rustls loads decrypted pkcs8 key");

        assert_eq!(decrypt_encrypted_pem_key(pkcs8_pem, "wrong-pass").unwrap_err(), BAD_DECRYPT);
        assert_eq!(decrypt_encrypted_pem_key(pkcs8_pem, "").unwrap_err(), BAD_DECRYPT);

        let k2 = decrypt_encrypted_pem_key(legacy_pem, "legacy-key").expect("decrypt legacy key");
        assert!(matches!(k2, PrivateKeyDer::Sec1(_)));
        provider.key_provider.load_private_key(k2).expect("rustls loads decrypted legacy key");

        assert_eq!(decrypt_encrypted_pem_key(legacy_pem, "wrong-pass").unwrap_err(), BAD_DECRYPT);

        // Throwaway RSA-2048 key in legacy OpenSSL DES-EDE3-CBC PEM encryption
        // (`openssl genrsa 2048 | openssl rsa -traditional -des3 -passout pass:des3-key`),
        // verified accepted by Bun/Node crypto.createPrivateKey.
        let legacy_des3_pem = b"-----BEGIN RSA PRIVATE KEY-----
Proc-Type: 4,ENCRYPTED
DEK-Info: DES-EDE3-CBC,F2A181CEDF53036E

ZTS7/sK9UcCyy/w2VKjJknMm0sjV+EhaD+OR5tzOW5+CPUxuWCblLD3M8cUsrQfN
6s0gpvBLMR+9hLMCvVFhQcbyh+y2yS9OBe5ko9TMlwf8iQ6DeCOwjnCKg/4OXYqZ
7DuWWi2drbd07kJmfKZbNUz7NGrzDtVlE840h2SOOMTpf4yc3JGp5IwdzN0PIayB
/z4yLt5z/RT5u5Qwx78pi8v3227e32q9IU8uv3m+skWTvIriegKaA23pTlrzkBKM
gwqxQ3/bWfPAb4XvHRFcq6o2QR+kssQbUwV8W9PFXv8kuYljUGAYpYh+xvIBQzs7
X/IGj6dbP+WkDTrobFL5Tq+UEGCNpq4BiEZsIkSNCvpRnw91BILgusWnbrdZEvsU
qYZDMQJOaDkn/8QWIoDApxGW25wj4wGBWT9RDMn6htm7SR7MskiG3LhdxS7vyP7U
MiFiP5mE2PQNVm/cwqBP46I7RVlWebwlbpT6YbIYOVfeni7weu5NMBDuxOjZ+tWf
CQT3NRujlEYnQSYBvFQCmrbf8tzBT2dyWvW3yuWcNHY3gyD98yD6QcPT47w4eQJf
+kVuUK+8Dr6xb9NqbiLFPEkIWd6+k4rNGzJlKJgFoDXcbc501Z3KciaGPzis8Y0L
NycWXU6m4dBzLsSlnLnQPAVW2nMpUTEVLAK5BOd3HajsjKHaE4Q9XulXFMcZX767
B3/WBdH4r98i2OY3Us8PkE4/DI4vU+yWbf5M5IORQzkUzoQddW7lCLdtXuU3CyGv
tNheH4F0pUxt203TCT4XLNgD6mTPbzW8rfgtLY7uXV2UktRARqhdSdEeBPxXDbXK
clHfPGswxU4EpuE/+z1NzXY08KwyOA5iAEMN8zlF5nhFTWai3USmDVb9q5wjOlxn
mTitNB4bOahI4ILQV4zZkx3K0arK+VbWa/OnDdmC1YnWyNwXPizZYEuSjjhT7sk9
NH4CY1s9C5+LPQAqBgLJRSX/QKaTM6OoGgPTluVgLwVr5YsN+x+9usD2ze+RZdJ+
D9bVP7dMgEGauqqG3b9cHBRm+UHNCNQzlyGV7FJAB581JHveprT41VhifVKiZUFt
13I4xcA85TYedcRfVLiraTJXNP5vkBh6VE2VputV+cceWFL64vx+Vm16d0P8SvwV
4QICZDahslJWrAIK80bQF8iLLBxjhv+595xX3SUc/zMXamUSo6Zj/SS1+RV2pZ+m
vY9m/tcsEpX8hgVTfHEv6cmGhDPvbR9AAuJ9eq+FnkRbKD4x6JIdC0YEIL6fJbH3
klurXp9InxKlugRbq9Z0LtTuRukaHCvdP5jM8kngC+MgbG+OzYUOadnfvjQiapCt
771bv41/Kxy8UOXl6PPR0EJPMlZICGA6IKlOIRBI1Y2nhc5ggGbTTZPp/iYJqDF3
SWJzUXzbSpfis7OwViDhYb89YlGW0qZogdpSALllDHRUJAeFvWNDSjO4iaquuwxC
vKxBpnV7uTYwNQ+GWGLkw9WCMpyxcYVtzQqoOPZpu5CSKX+kpB41l3T89baUuKqj
bhZbYBQdIzNuJZ495IDvWs7uJkoyTxrVua3tqgWD9w9InPvgW/DyHA==
-----END RSA PRIVATE KEY-----";
        let k3 = decrypt_encrypted_pem_key(legacy_des3_pem, "des3-key").expect("decrypt legacy DES-EDE3-CBC RSA key");
        assert!(matches!(k3, PrivateKeyDer::Pkcs1(_)));
        provider.key_provider.load_private_key(k3).expect("rustls loads decrypted DES-EDE3-CBC RSA key");
        assert_eq!(decrypt_encrypted_pem_key(legacy_des3_pem, "wrong-pass").unwrap_err(), BAD_DECRYPT);

        let corrupt = b"-----BEGIN ENCRYPTED PRIVATE KEY-----\nnot-valid-base64!!!\n-----END ENCRYPTED PRIVATE KEY-----";
        assert_eq!(
            decrypt_encrypted_pem_key(corrupt, "fixture-key").unwrap_err(),
            UNREADABLE_ENCRYPTED_KEY
        );

        // Throwaway EC P-256 key encrypted with OpenSSL PBES2 + scrypt (N=16384, r=8, p=1):
        // `openssl ecparam -name prime256v1 -genkey -noout | openssl pkcs8 -topk8 -v2 aes-256-cbc -scrypt -passout pass:scrypt-key`
        let pkcs8_scrypt_pem = b"-----BEGIN ENCRYPTED PRIVATE KEY-----
MIHsMFcGCSqGSIb3DQEFDTBKMCkGCSsGAQQB2kcECzAcBBCqVvoxfY2Ts34bdwNn
URXzAgJAAAIBCAIBATAdBglghkgBZQMEASoEECQfPY+PTcWtfjck8uyNfN0EgZDQ
eBxxoXpTxA6+iE7lO8mKYHPZPYzop7Nm3NVn1oigEDlZ9Cl42Va1rbXuZ3OjsXaD
VJ3PrMO0Y7p1e5LGb3yhM4ntL/pzYFDOn+jErvCT32RWIbKe5DiYGOXzOuaXIEyb
dSH7zKGZui+drwoZMhAsfgzOsG1jtAqz546MLCMquzmzshqjPqv/6/WmqIxrlPo=
-----END ENCRYPTED PRIVATE KEY-----";
        let k4 = decrypt_encrypted_pem_key(pkcs8_scrypt_pem, "scrypt-key").expect("decrypt pkcs8 scrypt key");
        assert!(matches!(k4, PrivateKeyDer::Pkcs8(_)));
        provider.key_provider.load_private_key(k4).expect("rustls loads decrypted pkcs8 scrypt key");
        assert_eq!(decrypt_encrypted_pem_key(pkcs8_scrypt_pem, "wrong-pass").unwrap_err(), BAD_DECRYPT);
    }

    #[test]
    fn rejects_unbounded_or_malformed_pkcs8_kdf_params_before_decrypt() {
        use base64::{engine::general_purpose::STANDARD, Engine};
        use pkcs8::der::{asn1::OctetStringRef, Encode};
        use pkcs8::pkcs5::{
            pbes2::{EncryptionScheme as Pbes2Enc, Kdf, Parameters, Pbkdf2Params, Pbkdf2Prf, Salt, ScryptParams},
            EncryptionScheme,
        };

        let wrap_pem = |kdf: Kdf| -> Vec<u8> {
            let info = pkcs8::EncryptedPrivateKeyInfoRef {
                encryption_algorithm: EncryptionScheme::Pbes2(Parameters {
                    kdf,
                    encryption: Pbes2Enc::Aes256Cbc { iv: [0u8; 16] },
                }),
                encrypted_data: OctetStringRef::new(&[0u8; 32]).unwrap(),
            };
            let der = info.to_der().expect("encode crafted PKCS#8 DER");
            format!(
                "-----BEGIN ENCRYPTED PRIVATE KEY-----\n{}\n-----END ENCRYPTED PRIVATE KEY-----\n",
                STANDARD.encode(der)
            )
            .into_bytes()
        };

        let salt = Salt::new([1u8; 16]).unwrap();
        let bad_cases = [
            // Zero / malformed scrypt cost (cost=0 would panic in pkcs5 TryFrom<ScryptParams>)
            Kdf::Scrypt(ScryptParams { salt, cost_parameter: 0, block_size: 8, parallelization: 1, key_length: None }),
            Kdf::Scrypt(ScryptParams { salt, cost_parameter: 1, block_size: 8, parallelization: 1, key_length: None }),
            Kdf::Scrypt(ScryptParams { salt, cost_parameter: 12, block_size: 8, parallelization: 1, key_length: None }),
            Kdf::Scrypt(ScryptParams { salt, cost_parameter: 16384, block_size: 0, parallelization: 1, key_length: None }),
            Kdf::Scrypt(ScryptParams { salt, cost_parameter: 16384, block_size: 8, parallelization: 0, key_length: None }),
            // Memory-cap & work-cap DoS + checked-arithmetic overflow
            Kdf::Scrypt(ScryptParams { salt, cost_parameter: 1 << 24, block_size: 8, parallelization: 1, key_length: None }),
            Kdf::Scrypt(ScryptParams { salt, cost_parameter: 16384, block_size: 8, parallelization: 65535, key_length: None }),
            Kdf::Scrypt(ScryptParams { salt, cost_parameter: 1 << 62, block_size: 65535, parallelization: 65535, key_length: None }),
            // PBKDF2 zero or huge iteration count DoS
            Kdf::Pbkdf2(Pbkdf2Params { salt, iteration_count: 0, key_length: None, prf: Pbkdf2Prf::HmacWithSha256 }),
            Kdf::Pbkdf2(Pbkdf2Params { salt, iteration_count: 100_000_000, key_length: None, prf: Pbkdf2Prf::HmacWithSha256 }),
        ];

        let started = std::time::Instant::now();
        for kdf in bad_cases {
            let pem = wrap_pem(kdf);
            assert_eq!(
                decrypt_encrypted_pem_key(&pem, "passphrase").unwrap_err(),
                UNREADABLE_ENCRYPTED_KEY
            );
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "rejected crafted KDF params without executing costly derivations"
        );
    }
}
