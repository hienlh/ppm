use regex::{Captures, Regex};
use std::sync::LazyLock;

pub(super) fn clean(text: &str) -> (String, usize) {
    static RULES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
        r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
        r"\b(Bearer[ \t]+)([A-Za-z0-9._~+/=-]{8,})",
        r"\beyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}",
        r"(?:sk-[A-Za-z0-9_-]{16,}|gh[po]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})",
        r#"(?im)([A-Za-z0-9_.-]*(?:password|passwd|token|secret|api_key|apikey)["']?[ \t]*[:=][ \t]*)(?:"([^\s"']{8,})"|'([^\s"']{8,})'|([^\s"'\x60,;&)}\]>(=\[\/][^\s"'\x60,;&)}\]>(=]{7,}={0,2}))"#,
    ].into_iter().map(|s|Regex::new(s).unwrap()).collect()
    });
    let mut text = text.to_owned();
    let mut count = 0;
    for (i, rule) in RULES.iter().enumerate() {
        text = rule
            .replace_all(&text, |c: &Captures| {
                let m = c.get(0).unwrap();
                if i == 1 && !c[2].bytes().any(|b| b.is_ascii_digit()) {
                    return m.as_str().to_owned();
                }
                if i == 3
                    && text[..m.start()]
                        .bytes()
                        .next_back()
                        .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                {
                    return m.as_str().to_owned();
                }
                let value = match i {
                    1 => format!("{}[REDACTED]", &c[1]),
                    4 => {
                        let (v, q) = if let Some(v) = c.get(2) {
                            (v, "\"")
                        } else if let Some(v) = c.get(3) {
                            (v, "'")
                        } else {
                            (c.get(4).unwrap(), "")
                        };
                        if v.as_str() == "[REDACTED]" {
                            return m.as_str().into();
                        }
                        format!("{}{q}[REDACTED]{q}", &c[1])
                    }
                    _ => "[REDACTED]".into(),
                };
                count += 1;
                value
            })
            .into_owned();
    }
    (text, count)
}
