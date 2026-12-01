use axum::http::{HeaderMap, HeaderName, HeaderValue};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use url::Url;

const MAX_FRAMERS: usize = 16;

#[derive(Clone, Default)]
pub struct FrameAncestors {
    inner: Arc<Mutex<VecDeque<String>>>,
}

impl FrameAncestors {
    pub fn allow(&self, raw: &serde_json::Value) -> Option<String> {
        let origin = csp_origin(raw.as_str()?)?;
        let mut guard = self.inner.lock().unwrap();
        if let Some(pos) = guard.iter().position(|x| x == &origin) {
            guard.remove(pos);
        }
        guard.push_back(origin.clone());
        while guard.len() > MAX_FRAMERS {
            guard.pop_front();
        }
        Some(origin)
    }

    pub fn origins(&self) -> Vec<String> {
        self.inner.lock().unwrap().iter().cloned().collect()
    }
}

/// Validates `value` as an http(s) origin CSP source lists can name:
/// exact browser serialization, host made of lowercase ASCII alphanumerics/dots/dashes.
pub fn csp_origin(value: &str) -> Option<String> {
    let url = Url::parse(value).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let origin = url.origin().ascii_serialization();
    if origin != value {
        return None;
    }
    let host = url.host_str()?;
    if host.is_empty()
        || !host.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
    {
        return None;
    }
    Some(value.to_owned())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Restriction {
    None,
    SelfOnly,
    Deny,
}

fn xfo_restriction(raw: Option<&str>) -> Restriction {
    let Some(raw) = raw else {
        return Restriction::None;
    };
    let mut values = std::collections::HashSet::new();
    for part in raw.split(',') {
        values.insert(part.trim().to_ascii_lowercase());
    }
    if values.len() > 1 {
        return if ["deny", "sameorigin", "allowall"]
            .iter()
            .any(|v| values.contains(*v))
        {
            Restriction::Deny
        } else {
            Restriction::None
        };
    }
    if values.contains("deny") {
        return Restriction::Deny;
    }
    if values.contains("sameorigin") {
        return Restriction::SelfOnly;
    }
    Restriction::None
}

fn extend_frame_ancestors(policy: &str, origins: &[String]) -> Option<String> {
    let mut directives: Vec<String> = policy.split(';').map(|s| s.to_owned()).collect();
    let at = directives.iter().position(|d| {
        d.split_whitespace()
            .next()
            .is_some_and(|w| w.eq_ignore_ascii_case("frame-ancestors"))
    })?;
    let leading_ws: String = directives[at]
        .chars()
        .take_while(|c| c.is_whitespace())
        .collect();
    let sources: Vec<&str> = directives[at].split_whitespace().skip(1).collect();
    let mut kept: Vec<String> = sources
        .into_iter()
        .filter(|s| !s.eq_ignore_ascii_case("'none'"))
        .map(|s| s.to_owned())
        .collect();
    for o in origins {
        if !kept.iter().any(|k| k == o) {
            kept.push(o.clone());
        }
    }
    directives[at] = format!("{leading_ws}frame-ancestors {}", kept.join(" "));
    Some(directives.join(";"))
}

pub fn let_origins_frame(headers: &mut HeaderMap, origins: &[String]) {
    if origins.is_empty() {
        return;
    }
    let xfo_joined = {
        let vals: Vec<&str> = headers
            .get_all("x-frame-options")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        if vals.is_empty() {
            None
        } else {
            Some(vals.join(", "))
        }
    };
    let restriction = xfo_restriction(xfo_joined.as_deref());
    headers.remove("x-frame-options");

    let mut extended = false;
    let csp_vals: Vec<String> = headers
        .get_all("content-security-policy")
        .iter()
        .filter_map(|v| v.to_str().ok().map(|s| s.to_owned()))
        .collect();
    if !csp_vals.is_empty() {
        let joined = csp_vals.join(", ");
        let policies: Vec<String> = joined
            .split(',')
            .map(|policy| {
                if let Some(next) = extend_frame_ancestors(policy, origins) {
                    extended = true;
                    next
                } else {
                    policy.to_owned()
                }
            })
            .collect();
        if extended {
            if let Ok(val) = HeaderValue::from_str(&policies.join(",")) {
                headers.insert(HeaderName::from_static("content-security-policy"), val);
            }
        }
    }
    if extended || restriction == Restriction::None {
        return;
    }
    let mut sources = Vec::with_capacity(origins.len() + 1);
    if restriction == Restriction::SelfOnly {
        sources.push("'self'".to_owned());
    }
    sources.extend(origins.iter().cloned());
    if let Ok(val) = HeaderValue::from_str(&format!("frame-ancestors {}", sources.join(" "))) {
        headers.append(HeaderName::from_static("content-security-policy"), val);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_and_caps_csp_origins() {
        assert_eq!(
            csp_origin("https://ppm.example.com"),
            Some("https://ppm.example.com".into())
        );
        assert_eq!(
            csp_origin("http://127.0.0.1:3210"),
            Some("http://127.0.0.1:3210".into())
        );
        assert_eq!(csp_origin("http://[::1]:3210"), None);
        assert_eq!(csp_origin("https://ppm.example.com/"), None);
        assert_eq!(csp_origin("ftp://ppm.example.com"), None);

        let store = FrameAncestors::default();
        for i in 0..20 {
            store.allow(&json!(format!("http://host-{i}.local:8080")));
        }
        let all = store.origins();
        assert_eq!(all.len(), 16);
        assert_eq!(all[0], "http://host-4.local:8080");
        assert_eq!(all[15], "http://host-19.local:8080");
    }

    #[test]
    fn rewrites_xfo_and_csp() {
        let origins = vec!["https://ppm.test".to_owned()];
        let mut h = HeaderMap::new();
        h.insert("x-frame-options", HeaderValue::from_static("SAMEORIGIN"));
        let_origins_frame(&mut h, &origins);
        assert!(h.get("x-frame-options").is_none());
        assert_eq!(
            h.get("content-security-policy").unwrap().to_str().unwrap(),
            "frame-ancestors 'self' https://ppm.test"
        );

        let mut h2 = HeaderMap::new();
        h2.insert(
            "content-security-policy",
            HeaderValue::from_static("default-src 'self'; frame-ancestors 'none'"),
        );
        let_origins_frame(&mut h2, &origins);
        assert_eq!(
            h2.get("content-security-policy").unwrap().to_str().unwrap(),
            "default-src 'self'; frame-ancestors https://ppm.test"
        );
    }
}
