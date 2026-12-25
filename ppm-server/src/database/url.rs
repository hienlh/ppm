//! Database URLs read and written by hand, a port of the pinned `src/shared/db-connection-url.ts`.
//! Not `url::Url`: a login with no host (`postgres://app@/shop?host=/var/run/postgresql`) names a Unix socket.
use regex::Regex;
use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Engine {
    Postgres,
    Mysql,
    Mariadb,
}
impl Engine {
    pub(crate) fn from_type(t: &str) -> Option<Self> {
        match t {
            "postgres" => Some(Self::Postgres),
            "mysql" => Some(Self::Mysql),
            "mariadb" => Some(Self::Mariadb),
            _ => None,
        }
    }
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::Mysql => "mysql",
            Self::Mariadb => "mariadb",
        }
    }
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Postgres => "PostgreSQL",
            Self::Mysql => "MySQL",
            Self::Mariadb => "MariaDB",
        }
    }
    pub(crate) fn default_port(self) -> u16 {
        if self == Self::Postgres { 5432 } else { 3306 }
    }
    pub(crate) fn default_user(self) -> &'static str {
        if self == Self::Postgres { "postgres" } else { "root" }
    }
    fn ssl_names(self) -> &'static [&'static str] {
        if self == Self::Postgres {
            &["sslmode", "ssl"]
        } else {
            &["ssl-mode", "sslmode", "sslMode", "ssl"]
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Parts {
    pub engine: Engine,
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    pub socket: String,
    pub user: String,
    pub password: String,
    pub database: String,
    pub ssl: Option<(String, String)>,
    pub params: Vec<(String, String)>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Parse {
    Empty,
    File(String),
    Error(String),
    Url(Parts),
}

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).unwrap())
}

fn looks_like_file_path(s: &str) -> bool {
    static START: OnceLock<Regex> = OnceLock::new();
    static END: OnceLock<Regex> = OnceLock::new();
    if crate::ascii_prefix::starts_with_ignore_ascii_case(s, "file:") {
        return true;
    }
    if s.contains("://") {
        return false;
    }
    re(&START, r"^(~|/|\.{1,2}[/\\]|[A-Za-z]:[\\/])").is_match(s) || re(&END, r"(?i)\.(db|sqlite3?|db3)$").is_match(s)
}

/// `decodeURIComponent`, keeping the text as it is when it holds a lone `%` or bytes that are not UTF-8.
pub(crate) fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
            match hex.and_then(|h| u8::from_str_radix(h, 16).ok()).filter(|_| hex.is_some_and(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))) {
                Some(b) => {
                    out.push(b);
                    i += 3;
                }
                None => return text.to_string(),
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

/// `encodeURIComponent`.
pub(crate) fn encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn invalid(error: &str) -> Parse {
    Parse::Error(error.to_string())
}

fn scheme_split(s: &str) -> Option<(&str, &str)> {
    let end = s.find("://")?;
    let scheme = &s[..end];
    let mut chars = scheme.chars();
    if !chars.next()?.is_ascii_alphabetic() || !chars.all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)) {
        return None;
    }
    Some((scheme, &s[end + 3..]))
}

pub(crate) fn parse(raw: &str) -> Parse {
    let s = raw.trim();
    if s.is_empty() {
        return Parse::Empty;
    }
    if looks_like_file_path(s) {
        let path = if crate::ascii_prefix::starts_with_ignore_ascii_case(s, "file:") {
            let rest = &s[5..];
            rest.strip_prefix("//").unwrap_or(rest)
        } else {
            s
        };
        return Parse::File(path.to_string());
    }
    let Some((scheme, rest)) = scheme_split(s) else {
        return invalid("PPM cannot read this as a URL.");
    };
    let engine = match scheme.to_ascii_lowercase().as_str() {
        "postgres" | "postgresql" => Engine::Postgres,
        "mysql" => Engine::Mysql,
        "mariadb" => Engine::Mariadb,
        _ => return Parse::Error(format!("{scheme}:// is not a database PPM supports yet.")),
    };
    let mut rest = rest;
    if let Some(h) = rest.find('#') {
        rest = &rest[..h];
    }
    let mut query = "";
    if let Some(q) = rest.find('?') {
        query = &rest[q + 1..];
        rest = &rest[..q];
    }
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, ""),
    };
    let (login, host_port) = match authority.rfind('@') {
        Some(at) => (&authority[..at], &authority[at + 1..]),
        None => ("", authority),
    };
    let (user, password) = match login.find(':') {
        Some(c) => (decode(&login[..c]), decode(&login[c + 1..])),
        None => (decode(login), String::new()),
    };
    let mut host = host_port.to_string();
    let mut port_text = String::new();
    if let Some(inner) = host_port.strip_prefix('[') {
        let Some(close) = inner.find(']') else { return invalid("PPM cannot read this as a URL.") };
        host = inner[..close].to_string();
        let after = &inner[close + 1..];
        if !after.is_empty() && !after.starts_with(':') {
            return invalid("PPM cannot read this as a URL.");
        }
        port_text = after.get(1..).unwrap_or("").to_string();
    } else if !host_port.contains(',') {
        if let Some(c) = host_port.rfind(':') {
            host = host_port[..c].to_string();
            port_text = host_port[c + 1..].to_string();
        }
        if host.contains(':') {
            return invalid("The server name has a colon in it. An IPv6 address goes in brackets, like [::1]:5432.");
        }
    }
    let mut port = None;
    if !port_text.is_empty() {
        let n = (port_text.len() <= 5 && port_text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| port_text.parse::<u32>().ok())
            .flatten();
        match n {
            Some(n) if (1..=65535).contains(&n) => port = Some(n as u16),
            _ => return invalid("The port must be a number from 1 to 65535."),
        }
    }
    host = decode(&host);
    let mut socket = String::new();
    if host.starts_with('/') {
        socket = std::mem::take(&mut host);
    }
    let mut ssl = None;
    let mut params = Vec::new();
    for piece in query.split('&') {
        if piece.is_empty() {
            continue;
        }
        let (name, value) = match piece.find('=') {
            Some(eq) => (decode(&piece[..eq]), decode(&piece[eq + 1..])),
            None => (decode(piece), String::new()),
        };
        let is_socket = if engine == Engine::Postgres {
            name == "host" && value.starts_with('/')
        } else {
            name == "socket" || name == "socketPath"
        };
        if is_socket && socket.is_empty() {
            socket = value;
        } else if is_socket {
            continue;
        } else if ssl.is_none() && engine.ssl_names().contains(&name.as_str()) {
            ssl = Some((name, value));
        } else {
            params.push((name, value));
        }
    }
    if !socket.is_empty() {
        host.clear();
    }
    let database = decode(path.split('/').next().unwrap_or(""));
    Parse::Url(Parts { engine, scheme: scheme.to_string(), host, port, socket, user, password, database, ssl, params })
}

pub(crate) fn problem(parts: &Parts) -> Option<&'static str> {
    (parts.host.is_empty() && parts.socket.is_empty()).then_some("The URL has no server name.")
}

fn encode_query(text: &str) -> String {
    encode(text).replace("%2F", "/").replace("%2f", "/").replace("%3A", ":").replace("%3a", ":")
}

pub(crate) fn build(parts: &Parts, with_password: bool) -> String {
    let password = if with_password { parts.password.as_str() } else { "" };
    let login = if !parts.user.is_empty() || !password.is_empty() {
        format!("{}{}@", encode(&parts.user), if password.is_empty() { String::new() } else { format!(":{}", encode(password)) })
    } else {
        String::new()
    };
    let host = if parts.host.contains(':') && !parts.host.contains(',') && !parts.host.starts_with('[') {
        format!("[{}]", parts.host)
    } else {
        parts.host.clone()
    };
    let where_ = if parts.socket.is_empty() {
        format!("{host}{}", parts.port.map(|p| format!(":{p}")).unwrap_or_default())
    } else {
        String::new()
    };
    let mut query: Vec<(String, String)> = Vec::new();
    if !parts.socket.is_empty() {
        query.push((if parts.engine == Engine::Postgres { "host" } else { "socket" }.into(), parts.socket.clone()));
    }
    if let Some((k, v)) = &parts.ssl {
        query.push((k.clone(), v.clone()));
    }
    query.extend(parts.params.iter().cloned());
    let qs = if query.is_empty() {
        String::new()
    } else {
        format!("?{}", query.iter().map(|(k, v)| format!("{}={}", encode_query(k), encode_query(v))).collect::<Vec<_>>().join("&"))
    };
    format!("{}://{login}{where_}/{}{qs}", parts.scheme, encode(&parts.database))
}

/// What the SSL tab reads from a URL's TLS parameter: (use TLS, verify the certificate).
pub(crate) fn ssl_flags(parts: &Parts) -> (bool, bool) {
    let value = parts.ssl.as_ref().map(|(_, v)| v.to_ascii_lowercase()).unwrap_or_default();
    let on = matches!(
        value.as_str(),
        "require" | "required" | "verify-ca" | "verify_ca" | "verify-full" | "verify-identity" | "verify_identity" | "no-verify" | "true" | "1"
    );
    (on, on && value.starts_with("verify"))
}

pub(crate) fn target(parts: &Parts) -> String {
    if !parts.socket.is_empty() {
        return format!("socket {}", parts.socket);
    }
    format!(
        "{}:{}",
        if parts.host.is_empty() { "localhost" } else { &parts.host },
        parts.port.unwrap_or(parts.engine.default_port())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_with_a_multibyte_character_across_byte_five_is_no_file_prefix() {
        assert!(looks_like_file_path("FILE:///tmp/x.db"));
        for text in ["abcdế", "tiếng.db", "ab😀cd", "abc中文", "đường/dẫn.sqlite"] {
            // Only that it does not panic: whether such a name looks like a path is the regexes' business.
            let _ = looks_like_file_path(text);
            let _ = parse(text);
        }
    }
    fn url(s: &str) -> Parts {
        match parse(s) {
            Parse::Url(p) => p,
            other => panic!("{other:?}"),
        }
    }
    #[test]
    fn reads_a_full_url() {
        let p = url("postgresql://us%40er:p@ss:w@db.example.com:5433/shop?sslmode=verify-full&application_name=a%20b");
        assert_eq!((p.user.as_str(), p.password.as_str(), p.host.as_str(), p.port), ("us@er", "p@ss:w", "db.example.com", Some(5433)));
        assert_eq!(p.database, "shop");
        assert_eq!(p.ssl, Some(("sslmode".into(), "verify-full".into())));
        assert_eq!(p.params, vec![("application_name".to_string(), "a b".to_string())]);
        assert_eq!(p.scheme, "postgresql");
    }
    #[test]
    fn reads_sockets_ipv6_and_errors() {
        let p = url("postgres://app@/shop?host=/var/run/postgresql");
        assert_eq!((p.host.as_str(), p.socket.as_str(), p.user.as_str()), ("", "/var/run/postgresql", "app"));
        assert_eq!(url("mysql://u@%2Frun%2Fm.sock/d").socket, "/run/m.sock");
        assert_eq!(url("mysql://u@/d?socket=/run/m.sock").socket, "/run/m.sock");
        let v6 = url("mysql://u@[::1]:3307/d");
        assert_eq!((v6.host.as_str(), v6.port), ("::1", Some(3307)));
        assert_eq!(parse(""), Parse::Empty);
        assert_eq!(parse("/tmp/x.db"), Parse::File("/tmp/x.db".into()));
        assert_eq!(parse("file://tmp/a"), Parse::File("tmp/a".into()));
        assert!(matches!(parse("mongodb://h/d"), Parse::Error(e) if e == "mongodb:// is not a database PPM supports yet."));
        assert!(matches!(parse("postgres://h:70000/d"), Parse::Error(e) if e.contains("1 to 65535")));
        assert!(matches!(parse("postgres://a:1:2/d"), Parse::Error(e) if e.contains("colon")));
        assert!(matches!(parse("nonsense"), Parse::Error(_)));
        assert_eq!(decode("100%"), "100%");
        assert_eq!(decode("%zz%41"), "%zz%41");
        assert_eq!(decode("%E2%82%AC"), "€");
    }
    #[test]
    fn builds_what_it_parsed() {
        let p = url("postgres://u:p%2Fw@h:5/d?sslmode=require&x=a/b");
        assert_eq!(build(&p, true), "postgres://u:p%2Fw@h:5/d?sslmode=require&x=a/b");
        assert_eq!(build(&p, false), "postgres://u@h:5/d?sslmode=require&x=a/b");
        assert_eq!(ssl_flags(&p), (true, false));
        assert_eq!(target(&url("mysql://u@h/d")), "h:3306");
    }
}
