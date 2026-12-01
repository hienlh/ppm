//! A saved server connection's config, a port of the pinned `connection-config.ts`, `connection-endpoint-reset.ts`,
//! `connection-database.ts` and the listing half of `sanitizeConn`.
//!
//! The stored config is an *ordered* JSON object: the TypeScript server writes `{type, connectionString, ...settings}`
//! in insertion order and an export carries that text, so a sorted map would change the file users move between servers.
use super::url::{self, Engine, Parse, Parts};
use serde::{
    de::{MapAccess, SeqAccess, Visitor},
    ser::{SerializeMap, SerializeSeq},
    Deserialize, Deserializer, Serialize, Serializer,
};
use serde_json::{json, Number, Value};
use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum J {
    Null,
    Bool(bool),
    Num(Number),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}
impl J {
    pub(crate) fn str(s: impl Into<String>) -> J {
        J::Str(s.into())
    }
    pub(crate) fn as_str(&self) -> Option<&str> {
        if let J::Str(s) = self { Some(s) } else { None }
    }
    pub(crate) fn from_value(v: &Value) -> J {
        match v {
            Value::Null => J::Null,
            Value::Bool(b) => J::Bool(*b),
            Value::Number(n) => J::Num(n.clone()),
            Value::String(s) => J::Str(s.clone()),
            Value::Array(a) => J::Arr(a.iter().map(J::from_value).collect()),
            Value::Object(o) => J::Obj(o.iter().map(|(k, v)| (k.clone(), J::from_value(v))).collect()),
        }
    }
    pub(crate) fn to_value(&self) -> Value {
        match self {
            J::Null => Value::Null,
            J::Bool(b) => Value::Bool(*b),
            J::Num(n) => Value::Number(n.clone()),
            J::Str(s) => Value::String(s.clone()),
            J::Arr(a) => Value::Array(a.iter().map(J::to_value).collect()),
            J::Obj(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), v.to_value())).collect()),
        }
    }
    fn get(&self, key: &str) -> Option<&J> {
        if let J::Obj(o) = self { o.iter().find(|(k, _)| k == key).map(|(_, v)| v) } else { None }
    }
}
impl Serialize for J {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            J::Null => s.serialize_unit(),
            J::Bool(b) => s.serialize_bool(*b),
            J::Num(n) => n.serialize(s),
            J::Str(t) => s.serialize_str(t),
            J::Arr(a) => {
                let mut seq = s.serialize_seq(Some(a.len()))?;
                for v in a {
                    seq.serialize_element(v)?;
                }
                seq.end()
            }
            J::Obj(o) => {
                let mut map = s.serialize_map(Some(o.len()))?;
                for (k, v) in o {
                    map.serialize_entry(k, v)?;
                }
                map.end()
            }
        }
    }
}
impl<'de> Deserialize<'de> for J {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = J;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("JSON")
            }
            fn visit_unit<E>(self) -> Result<J, E> {
                Ok(J::Null)
            }
            fn visit_bool<E>(self, v: bool) -> Result<J, E> {
                Ok(J::Bool(v))
            }
            fn visit_i64<E>(self, v: i64) -> Result<J, E> {
                Ok(J::Num(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<J, E> {
                Ok(J::Num(v.into()))
            }
            fn visit_f64<E>(self, v: f64) -> Result<J, E> {
                Ok(Number::from_f64(v).map(J::Num).unwrap_or(J::Null))
            }
            fn visit_str<E>(self, v: &str) -> Result<J, E> {
                Ok(J::Str(v.to_string()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<J, A::Error> {
                let mut out = Vec::new();
                while let Some(v) = a.next_element()? {
                    out.push(v);
                }
                Ok(J::Arr(out))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<J, A::Error> {
                let mut out: Vec<(String, J)> = Vec::new();
                while let Some((k, v)) = a.next_entry::<String, J>()? {
                    // As JSON.parse: a repeated key keeps its first position and its last value.
                    match out.iter_mut().find(|(have, _)| *have == k) {
                        Some(slot) => slot.1 = v,
                        None => out.push((k, v)),
                    }
                }
                Ok(J::Obj(out))
            }
        }
        d.deserialize_any(V)
    }
}

/// A stored config: an ordered object.
#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct Cfg(pub Vec<(String, J)>);
impl Cfg {
    pub(crate) fn get(&self, key: &str) -> Option<&J> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    pub(crate) fn text(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(J::as_str)
    }
    fn set(&mut self, key: &str, v: J) {
        match self.0.iter_mut().find(|(k, _)| k == key) {
            Some(slot) => slot.1 = v,
            None => self.0.push((key.to_string(), v)),
        }
    }
    fn remove(&mut self, key: &str) {
        self.0.retain(|(k, _)| k != key);
    }
    pub(crate) fn kind(&self) -> &str {
        self.text("type").unwrap_or("")
    }
    pub(crate) fn is_server(&self) -> bool {
        self.kind() != "sqlite" && self.text("connectionString").is_some()
    }
    pub(crate) fn engine(&self) -> Option<Engine> {
        Engine::from_type(self.kind())
    }
    pub(crate) fn json(&self) -> String {
        serde_json::to_string(&J::Obj(self.0.clone())).expect("a config is JSON")
    }
    pub(crate) fn parse(text: &str) -> Result<Cfg, serde_json::Error> {
        match serde_json::from_str::<J>(text)? {
            J::Obj(o) => Ok(Cfg(o)),
            _ => Err(<serde_json::Error as serde::de::Error>::custom("a connection config is an object")),
        }
    }
    pub(crate) fn password_mode(&self) -> &str {
        self.text("passwordMode").unwrap_or("save")
    }
    pub(crate) fn asks_for_login(&self) -> bool {
        self.kind() != "sqlite" && matches!(self.password_mode(), "askPassword" | "askUser")
    }
    pub(crate) fn single_database_off(&self) -> bool {
        matches!(self.get("singleDatabase"), Some(J::Bool(false)))
    }
    pub(crate) fn allowed(&self) -> Vec<String> {
        match self.get("allowedDatabases") {
            Some(J::Arr(a)) => a.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
            _ => vec![],
        }
    }
    pub(crate) fn timeout_sec(&self) -> Option<u64> {
        match self.get("queryTimeoutSec") {
            Some(J::Num(n)) => n.as_u64(),
            _ => None,
        }
    }
    pub(crate) fn isolation(&self) -> Option<&str> {
        self.text("isolationLevel")
    }
}

#[derive(Debug)]
pub(crate) struct ConfigError {
    pub message: String,
    pub field: &'static str,
}
fn fail<T>(message: impl Into<String>, field: &'static str) -> Result<T, ConfigError> {
    Err(ConfigError { message: message.into(), field })
}

const PASSWORD_MODES: [&str; 3] = ["save", "askPassword", "askUser"];
const ISOLATION_LEVELS: [&str; 4] = ["READ UNCOMMITTED", "READ COMMITTED", "REPEATABLE READ", "SERIALIZABLE"];
const SSH_AUTH: [&str; 3] = ["password", "agent", "keyFile"];
pub(crate) const MAX_QUERY_TIMEOUT_SEC: u64 = 86_400;
const DEFAULT_SSH_PORT: u64 = 22;

/// `String(value)` for the one place the TS error text prints whatever a client sent.
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        Value::Object(_) => "[object Object]".into(),
        Value::Array(a) => a.iter().map(js_string).collect::<Vec<_>>().join(","),
        other => other.to_string(),
    }
}

fn is_record(v: &Value) -> bool {
    v.is_object()
}
fn present(v: Option<&Value>) -> Option<&Value> {
    v.filter(|v| !v.is_null())
}

fn query_timeout_problem(v: Option<&Value>) -> Option<String> {
    let message = format!("The query timeout is a whole number of seconds from 1 to {MAX_QUERY_TIMEOUT_SEC}, or empty for no limit");
    match present(v) {
        None => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s)) => {
            let t = s.trim();
            (t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) || t.parse::<f64>().map_or(true, |n| !(1.0..=MAX_QUERY_TIMEOUT_SEC as f64).contains(&n)))
                .then_some(message)
        }
        Some(Value::Number(n)) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && (1.0..=MAX_QUERY_TIMEOUT_SEC as f64).contains(&f) => None,
            _ => Some(message),
        },
        Some(_) => Some(message),
    }
}

fn read_settings(input: &Value) -> Result<Vec<(String, J)>, ConfigError> {
    let mut out: Vec<(String, J)> = Vec::new();
    if let Some(mode) = present(input.get("passwordMode")) {
        match mode.as_str() {
            Some(m) if PASSWORD_MODES.contains(&m) => {
                if m != "save" {
                    out.push(("passwordMode".into(), J::str(m)));
                }
            }
            _ => return fail(format!("Password mode must be one of {}", PASSWORD_MODES.join(", ")), "passwordMode"),
        }
    }
    if let Some(entry) = present(input.get("entry")) {
        match entry.as_str() {
            Some(e @ ("fields" | "url")) => out.push(("entry".into(), J::str(e))),
            _ => return fail("entry must be \"fields\" or \"url\"", "entry"),
        }
    }
    if let Some(single) = present(input.get("singleDatabase")) {
        match single {
            Value::Bool(b) => out.push(("singleDatabase".into(), J::Bool(*b))),
            _ => return fail("singleDatabase must be true or false", "singleDatabase"),
        }
    }
    if let Some(allowed) = present(input.get("allowedDatabases")) {
        let Some(list) = allowed.as_array().filter(|a| a.iter().all(Value::is_string)) else {
            return fail("Allowed databases must be a list of names", "allowedDatabases");
        };
        let mut names: Vec<String> = Vec::new();
        for n in list.iter().filter_map(Value::as_str).map(|s| js_trim(s).to_string()).filter(|s| !s.is_empty()) {
            if !names.contains(&n) {
                names.push(n);
            }
        }
        if !names.is_empty() {
            out.push(("allowedDatabases".into(), J::Arr(names.into_iter().map(J::Str).collect())));
        }
    }
    if let Some(regex) = present(input.get("allowedDatabasesRegex")) {
        let Some(text) = regex.as_str() else {
            return fail("The allowed databases regular expression must be text", "allowedDatabasesRegex");
        };
        let pattern = js_trim(text);
        if !pattern.is_empty() {
            if let Err(e) = regex::RegexBuilder::new(pattern).case_insensitive(true).build() {
                let first = e.to_string().lines().last().unwrap_or("invalid").trim_start_matches("error: ").to_string();
                return fail(format!("Allowed databases regular expression: {first}"), "allowedDatabasesRegex");
            }
            out.push(("allowedDatabasesRegex".into(), J::str(pattern)));
        }
    }
    if let Some(level) = present(input.get("isolationLevel")).filter(|v| v.as_str() != Some("")) {
        let upper = level.as_str().map(str::to_uppercase).unwrap_or_default();
        if !ISOLATION_LEVELS.contains(&upper.as_str()) {
            return fail(format!("Isolation level must be one of {}", ISOLATION_LEVELS.join(", ")), "isolationLevel");
        }
        out.push(("isolationLevel".into(), J::Str(upper)));
    }
    let timeout = input.get("queryTimeoutSec");
    if let Some(problem) = query_timeout_problem(timeout) {
        return fail(problem, "queryTimeoutSec");
    }
    if let Some(t) = present(timeout).filter(|v| v.as_str() != Some("")) {
        let n = match t {
            Value::String(s) => s.trim().parse::<u64>().unwrap_or(0),
            other => other.as_f64().unwrap_or(0.0) as u64,
        };
        out.push(("queryTimeoutSec".into(), J::Num(n.into())));
    }
    Ok(out)
}

/// JS `String.prototype.trim`: Unicode White_Space plus the BOM (Rust's `trim` has no BOM).
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

fn is_full_path(file: &str) -> bool {
    file.starts_with('/') || file == "~" || file.starts_with("~/") || file.starts_with("~\\")
}

fn text_field(record: &Value, key: &str, field: &'static str, label: &str) -> Result<String, ConfigError> {
    match record.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => fail(format!("{label} must be text"), field),
    }
}

fn path_field(record: &Value, key: &str, field: &'static str, label: &str, check: bool) -> Result<String, ConfigError> {
    let file = js_trim(&text_field(record, key, field, &format!("The {label}"))?).to_string();
    if check && !file.is_empty() && !is_full_path(&file) {
        return fail(format!("Give the {label} as a full path on the PPM host, not {file}."), field);
    }
    Ok(file)
}

/// `[user@]host[:port]`: Ok((user, host, port)) or the problem.
pub(crate) fn parse_ssh_address(text: &str) -> Result<(String, String, u64), String> {
    let s = js_trim(text);
    let scheme = s.find("://").is_some_and(|i| {
        let head = &s[..i];
        head.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && head.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    });
    if scheme {
        return Err("Write the bastion as host or user@host:port, without ssh://.".into());
    }
    let (user, rest) = match s.rfind('@') {
        Some(at) => (&s[..at], &s[at + 1..]),
        None => ("", s),
    };
    let v6 = "Write an IPv6 address in brackets, like [::1]:22.";
    let (host, port_text): (String, Option<String>) = if let Some(inner) = rest.strip_prefix('[') {
        let Some(close) = inner.find(']') else { return Err(v6.into()) };
        let after = &inner[close + 1..];
        if !after.is_empty() && !after.starts_with(':') {
            return Err(v6.into());
        }
        (inner[..close].to_string(), (!after.is_empty()).then(|| after[1..].to_string()))
    } else if let Some(colon) = rest.find(':') {
        if rest[colon + 1..].contains(':') {
            return Err(v6.into());
        }
        (rest[..colon].to_string(), Some(rest[colon + 1..].to_string()))
    } else {
        (rest.to_string(), None)
    };
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c == '/') {
        return Err("Enter the bastion's host name, like jump.example.com or deploy@jump.example.com:22.".into());
    }
    let mut port = DEFAULT_SSH_PORT;
    if let Some(p) = port_text {
        match (p.len() <= 5 && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())).then(|| p.parse::<u64>().ok()).flatten() {
            Some(n) if (1..=65535).contains(&n) => port = n,
            _ => return Err("The bastion's port must be a number from 1 to 65535.".into()),
        }
    }
    Ok((user.to_string(), host, port))
}

fn read_ssh(value: &Value, previous: Option<&J>, keep: bool) -> Result<Option<J>, ConfigError> {
    if value.is_null() {
        return Ok(None);
    }
    if !is_record(value) {
        return fail("The SSH tunnel settings must be an object", "sshEnabled");
    }
    let enabled = match value.get("enabled") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return fail("Use SSH tunnel must be on or off", "sshEnabled"),
    };
    let host = js_trim(&text_field(value, "host", "sshHost", "The SSH host")?).to_string();
    let user = js_trim(&text_field(value, "user", "sshUser", "The SSH login")?).to_string();
    let bastion = js_trim(&text_field(value, "bastionHost", "sshBastionHost", "The bastion host")?).to_string();
    let password = text_field(value, "password", "sshPassword", "The SSH password")?;
    let passphrase = text_field(value, "passphrase", "sshPassphrase", "The key file passphrase")?;
    let key_file = js_trim(&text_field(value, "keyFile", "sshKeyFile", "The key file")?).to_string();
    let auth = match present(value.get("auth")) {
        None => "password".to_string(),
        Some(Value::String(s)) if SSH_AUTH.contains(&s.as_str()) => s.clone(),
        Some(_) => return fail(format!("SSH authentication must be one of {}", SSH_AUTH.join(", ")), "sshAuth"),
    };
    let mut port: Option<u64> = None;
    if let Some(raw) = present(value.get("port")).filter(|v| v.as_str() != Some("")) {
        let n = match raw {
            Value::Number(n) => n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64),
            Value::String(s) if js_trim(s).len() <= 5 && !js_trim(s).is_empty() && js_trim(s).bytes().all(|b| b.is_ascii_digit()) => js_trim(s).parse().ok(),
            _ => None,
        };
        match n {
            Some(n) if (1..=65535).contains(&n) => port = Some(n as u64),
            _ if enabled => return fail("The SSH port must be a number from 1 to 65535.", "sshPort"),
            _ => (),
        }
    }
    if enabled {
        if host.is_empty() {
            return fail("Enter the SSH host.", "sshHost");
        }
        if host.chars().any(|c| c.is_whitespace() || c == '/' || c == '@') {
            return fail("Enter the SSH host's name or address, like ssh.example.com. The login goes in its own field.", "sshHost");
        }
        if !bastion.is_empty() {
            if let Err(e) = parse_ssh_address(&bastion) {
                return fail(e, "sshBastionHost");
            }
        }
        if auth == "keyFile" {
            if key_file.is_empty() {
                return fail("Pick the private key file.", "sshKeyFile");
            }
            if !is_full_path(&key_file) {
                return fail(format!("Give the key file as a full path on the PPM host, not {key_file}."), "sshKeyFile");
            }
        }
    }
    let mut s = Cfg(vec![
        ("enabled".into(), J::Bool(enabled)),
        ("host".into(), J::Str(host.clone())),
        ("auth".into(), J::Str(auth.clone())),
        ("user".into(), J::Str(user.clone())),
    ]);
    if let Some(p) = port.filter(|p| *p != DEFAULT_SSH_PORT) {
        s.set("port", J::Num(p.into()));
    }
    if !bastion.is_empty() {
        s.set("bastionHost", J::Str(bastion.clone()));
    }
    if !key_file.is_empty() {
        s.set("keyFile", J::Str(key_file.clone()));
    }
    let same_method = keep && previous.and_then(|p| p.get("auth")).and_then(J::as_str) == Some(auth.as_str());
    let carried = |key: &str| previous.and_then(|p| p.get(key)).and_then(J::as_str).filter(|s| !s.is_empty()).map(String::from);
    if auth == "password" {
        let secret = if !password.is_empty() { Some(password) } else if same_method { carried("password") } else { None };
        if let Some(secret) = secret {
            s.set("password", J::Str(secret));
        }
    }
    if auth == "keyFile" {
        let secret = if !passphrase.is_empty() { Some(passphrase) } else if same_method { carried("passphrase") } else { None };
        if let Some(secret) = secret {
            s.set("passphrase", J::Str(secret));
        }
    }
    let blank = host.is_empty()
        && user.is_empty()
        && bastion.is_empty()
        && key_file.is_empty()
        && s.get("password").is_none()
        && s.get("passphrase").is_none()
        && port.is_none()
        && auth == "password";
    Ok(if !enabled && blank { None } else { Some(J::Obj(s.0)) })
}

fn read_ssl(value: &Value, previous: Option<&J>, keep: bool, used: bool) -> Result<Option<J>, ConfigError> {
    if value.is_null() {
        return Ok(None);
    }
    if !is_record(value) {
        return fail("The SSL settings must be an object", "sslCa");
    }
    let ca = path_field(value, "ca", "sslCa", "CA certificate", used)?;
    let cert = path_field(value, "cert", "sslCert", "certificate", used)?;
    let key = path_field(value, "key", "sslKey", "key file", used)?;
    let key_password = text_field(value, "keyPassword", "sslKeyPassword", "The certificate key file password")?;
    let mut s = Cfg::default();
    if !ca.is_empty() {
        s.set("ca", J::Str(ca));
    }
    if !cert.is_empty() {
        s.set("cert", J::Str(cert));
    }
    if !key.is_empty() {
        s.set("key", J::Str(key));
        let secret = if !key_password.is_empty() {
            Some(key_password)
        } else if keep {
            previous.and_then(|p| p.get("keyPassword")).and_then(J::as_str).filter(|s| !s.is_empty()).map(String::from)
        } else {
            None
        };
        if let Some(secret) = secret {
            s.set("keyPassword", J::Str(secret));
        }
    }
    Ok((!s.0.is_empty()).then(|| J::Obj(s.0)))
}

fn same_family(a: Engine, b: Engine) -> bool {
    (a == Engine::Postgres) == (b == Engine::Postgres)
}

/// What is stored for `input` on a connection of `engine`. `previous` is the saved config when editing.
pub(crate) fn normalize(engine: Engine, input: &Value, previous: Option<&Cfg>) -> Result<Cfg, ConfigError> {
    if !is_record(input) {
        return fail("connectionConfig must be an object", "type");
    }
    if let Some(t) = input.get("type") {
        if t.as_str() != Some(engine.name()) {
            let named = match t.as_str() {
                Some(s) if ["postgres", "mysql", "mariadb", "sqlite"].contains(&s) => s.to_string(),
                _ => js_string(t),
            };
            return fail(format!("connectionConfig.type is \"{named}\" but the connection is \"{}\"", engine.name()), "type");
        }
    }
    let mut settings = read_settings(input)?;
    let given = input.get("connectionString");
    let saved_server = previous.filter(|p| p.is_server());
    let saved = saved_server.and_then(|p| p.text("connectionString"));
    let keep = input.get("keepPassword") == Some(&Value::Bool(true));
    let ssh = if input.get("ssh").is_some() {
        read_ssh(&input["ssh"], saved_server.and_then(|p| p.get("ssh")), keep)?
    } else {
        saved_server.and_then(|p| p.get("ssh")).cloned()
    };
    if let Some(ssh) = &ssh {
        settings.push(("ssh".into(), ssh.clone()));
    }
    if let Some(g) = given {
        if !g.is_null() && !g.is_string() {
            return fail("connectionString must be text", "connectionString");
        }
    }
    let given_text = given.and_then(Value::as_str);
    let Some(raw) = given_text.or(saved) else {
        return fail("Enter the server, or a database URL", "connectionString");
    };
    let from_saved = given_text.is_none();
    let parsed = url::parse(raw);
    match &parsed {
        Parse::Empty => return fail("Enter the server, or a database URL", "connectionString"),
        Parse::File(_) => return fail("This is a file path. Choose SQLite to open a database file.", "connectionString"),
        _ => (),
    }
    let tls_on = match &parsed {
        Parse::Url(p) => url::ssl_flags(p).0,
        _ => true,
    };
    let ssl = if input.get("ssl").is_some() {
        read_ssl(&input["ssl"], saved_server.and_then(|p| p.get("ssl")), keep, tls_on)?
    } else {
        saved_server.and_then(|p| p.get("ssl")).cloned()
    };
    if let Some(ssl) = &ssl {
        settings.push(("ssl".into(), ssl.clone()));
    }
    let mode = settings.iter().find(|(k, _)| k == "passwordMode").and_then(|(_, v)| v.as_str()).unwrap_or("save").to_string();
    let asks = matches!(mode.as_str(), "askPassword" | "askUser");
    let ssh_enabled = ssh.as_ref().and_then(|s| s.get("enabled")) == Some(&J::Bool(true));
    let build = |connection_string: String, settings: Vec<(String, J)>| {
        let mut out = vec![("type".to_string(), J::str(engine.name())), ("connectionString".to_string(), J::Str(connection_string))];
        out.extend(settings);
        Cfg(out)
    };
    let mut parts = match parsed {
        Parse::Error(error) => {
            if !from_saved {
                return fail(error, "connectionString");
            }
            if ssh_enabled {
                return fail(format!("PPM cannot read the saved URL ({error}) to send it through the SSH tunnel. Enter the URL again."), "connectionString");
            }
            if asks {
                return fail(format!("PPM cannot read the saved URL ({error}) to take its password out. Enter the URL again."), "connectionString");
            }
            return Ok(build(raw.to_string(), settings));
        }
        Parse::Url(p) => p,
        _ => unreachable!(),
    };
    if !same_family(parts.engine, engine) {
        return fail(format!("This is a {} URL, and the connection is {}.", parts.engine.label(), engine.label()), "connectionString");
    }
    if !from_saved {
        if let Some(problem) = url::problem(&parts) {
            return fail(problem, "connectionString");
        }
        if let Some((name, _)) = parts.params.iter().find(|(n, _)| n.to_lowercase().starts_with("ppm-")) {
            return fail(format!("{name} is a parameter PPM adds itself. Take it out of the URL."), "connectionString");
        }
    }
    if ssh_enabled && !parts.socket.is_empty() {
        return fail(
            "An SSH tunnel reaches the database by host and port. Enter the host as the SSH server sees it (often localhost), or turn the tunnel off.",
            "connectionString",
        );
    }
    let mut changed = false;
    if keep && !from_saved && parts.password.is_empty() && !asks {
        if let Some(Parse::Url(before)) = saved.map(url::parse) {
            if !before.password.is_empty() {
                parts.password = before.password;
                changed = true;
            }
        }
    }
    if asks && !parts.password.is_empty() {
        parts.password.clear();
        changed = true;
    }
    if mode == "askUser" && !parts.user.is_empty() {
        parts.user.clear();
        changed = true;
    }
    let cs = if changed { url::build(&parts, true) } else { js_trim(raw).to_string() };
    Ok(build(cs, settings))
}

/// A stored config as the edit form may see it: no password or passphrase anywhere in it.
pub(crate) fn editable(cfg: &Cfg) -> Value {
    let mut out = serde_json::Map::new();
    out.insert("type".into(), json!(cfg.kind()));
    let parsed = url::parse(cfg.text("connectionString").unwrap_or(""));
    for (k, v) in &cfg.0 {
        match k.as_str() {
            "type" | "connectionString" => (),
            "ssh" => {
                let mut ssh = serde_json::Map::new();
                if let J::Obj(o) = v {
                    for (sk, sv) in o {
                        if sk != "password" && sk != "passphrase" {
                            ssh.insert(sk.clone(), sv.to_value());
                        }
                    }
                }
                ssh.insert("hasPassword".into(), json!(v.get("password").is_some_and(|p| p.as_str() != Some(""))));
                ssh.insert("hasPassphrase".into(), json!(v.get("passphrase").is_some_and(|p| p.as_str() != Some(""))));
                out.insert("ssh".into(), Value::Object(ssh));
            }
            "ssl" => {
                let mut ssl = serde_json::Map::new();
                if let J::Obj(o) = v {
                    for (sk, sv) in o {
                        if sk != "keyPassword" {
                            ssl.insert(sk.clone(), sv.to_value());
                        }
                    }
                }
                ssl.insert("hasKeyPassword".into(), json!(v.get("keyPassword").is_some_and(|p| p.as_str() != Some(""))));
                out.insert("ssl".into(), Value::Object(ssl));
            }
            _ => {
                out.insert(k.clone(), v.to_value());
            }
        }
    }
    match parsed {
        Parse::Url(p) => {
            out.insert("connectionString".into(), json!(url::build(&p, false)));
            out.insert("hasPassword".into(), json!(!p.password.is_empty()));
        }
        _ => {
            out.insert("connectionString".into(), Value::Null);
            out.insert("hasPassword".into(), json!(false));
        }
    }
    Value::Object(out)
}

/// The config with a typed login in it. A connection that asks only for its password keeps its saved user.
pub(crate) fn with_login(cfg: &Cfg, user: Option<&str>, password: Option<&str>) -> Result<Cfg, ConfigError> {
    let Parse::Url(mut parts) = url::parse(cfg.text("connectionString").unwrap_or("")) else {
        return fail("PPM cannot read the saved URL to log in with it.", "connectionString");
    };
    parts.password = password.unwrap_or("").to_string();
    if cfg.password_mode() == "askUser" {
        parts.user = js_trim(user.unwrap_or("")).to_string();
    }
    let mut out = cfg.clone();
    out.set("connectionString", J::Str(url::build(&parts, true)));
    Ok(out)
}

pub(crate) fn saved_login_user(cfg: &Cfg) -> String {
    match url::parse(cfg.text("connectionString").unwrap_or("")) {
        Parse::Url(p) => p.user,
        _ => String::new(),
    }
}

// ---- carried secrets -------------------------------------------------------------------------------------------

fn is_password_param(name: &str) -> bool {
    name.eq_ignore_ascii_case("pass") || name.eq_ignore_ascii_case("password")
}
pub(crate) fn has_password(raw: &str) -> bool {
    match url::parse(raw) {
        Parse::Url(p) => !p.password.is_empty() || p.params.iter().any(|(n, v)| is_password_param(n) && !v.is_empty()),
        Parse::Error(_) => {
            // `scheme://user:secret@`: anything shaped like it is a password.
            let Some(i) = raw.find("://") else { return false };
            let rest = &raw[i + 3..];
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            authority.contains(':') && authority.contains('@') && authority.find(':') < authority.rfind('@')
        }
        _ => false,
    }
}
fn without_passwords(mut p: Parts) -> Parts {
    p.password.clear();
    p.params.retain(|(n, _)| !is_password_param(n));
    p
}
fn url_endpoint(raw: &str) -> String {
    match url::parse(raw) {
        Parse::Url(p) => format!("{}|{}", url::target(&p), p.user),
        _ => format!("unread:{}", js_trim(raw)),
    }
}
fn ssh_endpoint(cfg: &Cfg) -> String {
    let Some(ssh) = cfg.get("ssh").filter(|s| s.get("enabled") == Some(&J::Bool(true))) else { return String::new() };
    let port = match ssh.get("port") {
        Some(J::Num(n)) => n.to_string(),
        _ => "22".into(),
    };
    format!(
        "{}:{port}|{}|{}",
        ssh.get("host").and_then(J::as_str).unwrap_or(""),
        ssh.get("user").and_then(J::as_str).unwrap_or(""),
        ssh.get("bastionHost").and_then(J::as_str).unwrap_or("")
    )
}
fn typed(record: Option<&Value>, key: &str) -> bool {
    record.and_then(|r| r.get(key)).and_then(Value::as_str).is_some_and(|s| !s.is_empty())
}

/// `after` with every secret kept from `before` taken out when the endpoint changed; `cleared` names what went.
pub(crate) fn drop_carried_secrets(before: &Cfg, after: Cfg, input: &Value) -> (Cfg, Vec<&'static str>) {
    let moved = url_endpoint(before.text("connectionString").unwrap_or("")) != url_endpoint(after.text("connectionString").unwrap_or(""))
        || ssh_endpoint(before) != ssh_endpoint(&after);
    if !after.is_server() || !moved {
        return (after, vec![]);
    }
    let sent_url = input.get("connectionString").and_then(Value::as_str).is_some_and(has_password);
    let mut cleared = Vec::new();
    let mut config = after;
    let cs = config.text("connectionString").unwrap_or("").to_string();
    if !sent_url && has_password(&cs) {
        if let Parse::Url(p) = url::parse(&cs) {
            config.set("connectionString", J::Str(url::build(&without_passwords(p), true)));
            cleared.push("password");
        }
    }
    if let Some(J::Obj(ssh)) = config.get("ssh").cloned() {
        let mut ssh = Cfg(ssh);
        if ssh.text("password").is_some_and(|s| !s.is_empty()) && !typed(input.get("ssh"), "password") {
            ssh.remove("password");
            cleared.push("SSH password");
        }
        if ssh.text("passphrase").is_some_and(|s| !s.is_empty()) && !typed(input.get("ssh"), "passphrase") {
            ssh.remove("passphrase");
            cleared.push("SSH key passphrase");
        }
        config.set("ssh", J::Obj(ssh.0));
    }
    if let Some(J::Obj(ssl)) = config.get("ssl").cloned() {
        let mut ssl = Cfg(ssl);
        if ssl.text("keyPassword").is_some_and(|s| !s.is_empty()) && !typed(input.get("ssl"), "keyPassword") {
            ssl.remove("keyPassword");
            config.set("ssl", J::Obj(ssl.0));
            cleared.push("SSL key password");
        }
    }
    (config, cleared)
}

// ---- the listing -----------------------------------------------------------------------------------------------

pub(crate) struct Listing {
    pub password_mode: String,
    pub allowed_databases: Vec<String>,
    pub allowed_regex: Option<String>,
    pub default_database: Option<String>,
    pub single_database: bool,
    pub server: Option<String>,
    pub user: Option<String>,
}
pub(crate) fn own_database(cfg: &Cfg) -> Option<String> {
    match url::parse(cfg.text("connectionString")?) {
        Parse::Url(p) if !p.database.is_empty() => Some(p.database),
        _ => None,
    }
}
pub(crate) fn listing(cfg: &Cfg) -> Listing {
    let default_database = own_database(cfg);
    let mut l = Listing {
        password_mode: cfg.password_mode().to_string(),
        allowed_databases: cfg.allowed(),
        allowed_regex: cfg.text("allowedDatabasesRegex").map(String::from),
        single_database: default_database.is_some() && !cfg.single_database_off(),
        default_database,
        server: None,
        user: None,
    };
    if let Some(Parse::Url(p)) = cfg.text("connectionString").map(url::parse) {
        let server = if !p.socket.is_empty() {
            p.socket.clone()
        } else {
            match p.port {
                None => p.host.clone(),
                Some(port) => format!("{}:{port}", p.host),
            }
        };
        l.server = (!server.is_empty()).then_some(server);
        l.user = (!p.user.is_empty()).then_some(p.user);
    }
    l
}

// ---- ?database= ------------------------------------------------------------------------------------------------

pub(crate) fn read_database_param(raw: Option<&str>) -> Result<Option<String>, String> {
    match raw {
        None | Some("") => Ok(None),
        Some(r) if r.encode_utf16().count() > 256 => Err("That database name is too long.".into()),
        Some(r) if r.contains('\0') => Err("A database name cannot contain a NUL character.".into()),
        Some(r) => Ok(Some(r.to_string())),
    }
}

/// The config pointed at `database`, or the request's own mistake.
pub(crate) fn with_database(cfg: &Cfg, database: &str) -> Result<Cfg, String> {
    let Parse::Url(mut parts) = url::parse(cfg.text("connectionString").unwrap_or("")) else {
        return Err("PPM cannot read this connection's URL, so it cannot open another database on it. Edit the connection.".into());
    };
    let own = parts.database.clone();
    if !own.is_empty() && own != database && !cfg.single_database_off() {
        return Err(format!("This connection uses only database \"{own}\"."));
    }
    let allowed: Vec<String> = cfg.allowed().iter().map(|d| js_trim(d).to_lowercase()).filter(|d| !d.is_empty()).collect();
    if own != database && !allowed.is_empty() && !allowed.contains(&database.to_lowercase()) {
        return Err(format!("\"{database}\" is not one of this connection's allowed databases."));
    }
    let mut out = cfg.clone();
    if cfg.kind() != "postgres" {
        out.set("singleDatabase", J::Bool(true));
    }
    if own != database {
        parts.database = database.to_string();
        out.set("connectionString", J::Str(url::build(&parts, true)));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn cfg(engine: Engine, input: Value) -> Cfg {
        normalize(engine, &input, None).unwrap_or_else(|e| panic!("{e:?}"))
    }
    #[test]
    fn stores_keys_in_the_order_the_typescript_server_does() {
        let c = cfg(
            Engine::Postgres,
            json!({"connectionString":"postgres://u:p@h/d","queryTimeoutSec":30,"isolationLevel":"read committed","allowedDatabases":["a"," ","a"],"singleDatabase":false}),
        );
        assert_eq!(
            c.json(),
            r#"{"type":"postgres","connectionString":"postgres://u:p@h/d","singleDatabase":false,"allowedDatabases":["a"],"isolationLevel":"READ COMMITTED","queryTimeoutSec":30}"#
        );
        assert_eq!(Cfg::parse(&c.json()).unwrap(), c);
    }
    #[test]
    fn refuses_what_the_typescript_server_refuses() {
        let err = |e: Result<Cfg, ConfigError>| e.unwrap_err();
        let n = |engine, v: Value| normalize(engine, &v, None);
        assert_eq!(err(n(Engine::Postgres, json!({"connectionString":"mysql://u@h/d"}))).message, "This is a MySQL URL, and the connection is PostgreSQL.");
        assert_eq!(err(n(Engine::Mysql, json!({"connectionString":"/tmp/x.db"}))).message, "This is a file path. Choose SQLite to open a database file.");
        assert_eq!(err(n(Engine::Mysql, json!({"connectionString":""}))).field, "connectionString");
        assert_eq!(err(n(Engine::Mysql, json!({"connectionString":"mysql://h/d","passwordMode":"never"}))).field, "passwordMode");
        assert_eq!(err(n(Engine::Mysql, json!({"connectionString":"mysql://h/d","isolationLevel":"CHAOS"}))).field, "isolationLevel");
        assert_eq!(err(n(Engine::Mysql, json!({"connectionString":"mysql://h/d","queryTimeoutSec":-1}))).field, "queryTimeoutSec");
        assert_eq!(err(n(Engine::Mysql, json!({"connectionString":"mysql://h/d?ppm-endpoint=x"}))).field, "connectionString");
        assert_eq!(err(n(Engine::Mysql, json!({"type":"postgres","connectionString":"mysql://h/d"}))).message, "connectionConfig.type is \"postgres\" but the connection is \"mysql\"");
        assert!(normalize(Engine::Mariadb, &json!({"connectionString":"mysql://h/d"}), None).is_ok());
    }
    #[test]
    fn asking_for_a_password_stores_none_and_keep_password_keeps_the_saved_one() {
        let c = cfg(Engine::Postgres, json!({"connectionString":"postgres://u:p@h/d","passwordMode":"askUser"}));
        assert_eq!(c.text("connectionString"), Some("postgres://h/d"));
        let saved = cfg(Engine::Postgres, json!({"connectionString":"postgres://u:p@h/d"}));
        let edited = normalize(Engine::Postgres, &json!({"connectionString":"postgres://u@h/d2","keepPassword":true}), Some(&saved)).unwrap();
        assert_eq!(edited.text("connectionString"), Some("postgres://u:p@h/d2"));
        let (moved, cleared) = drop_carried_secrets(&saved, normalize(Engine::Postgres, &json!({"connectionString":"postgres://u@other/d","keepPassword":true}), Some(&saved)).unwrap(), &json!({"connectionString":"postgres://u@other/d"}));
        assert_eq!(cleared, vec!["password"]);
        assert_eq!(moved.text("connectionString"), Some("postgres://u@other/d"));
        assert_eq!(editable(&saved)["hasPassword"], json!(true));
        assert_eq!(editable(&saved)["connectionString"], json!("postgres://u@h/d"));
    }
    #[test]
    fn a_database_in_the_url_makes_it_single() {
        let c = cfg(Engine::Mysql, json!({"connectionString":"mysql://u@h/shop"}));
        assert_eq!(with_database(&c, "other").unwrap_err(), "This connection uses only database \"shop\".");
        let server = cfg(Engine::Mysql, json!({"connectionString":"mysql://u@h/shop","singleDatabase":false,"allowedDatabases":["Shop"]}));
        assert!(with_database(&server, "other").unwrap_err().contains("is not one of this connection's allowed databases."));
        assert_eq!(with_database(&server, "shop").unwrap().text("connectionString"), Some("mysql://u@h/shop"));
    }
}
