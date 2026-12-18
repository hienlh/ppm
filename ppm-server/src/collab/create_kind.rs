//! `create_session`'s `kind`: what the creator says the new chat's work is, and the route it forces once the Codex
//! week is down to its reserve. Ordinary work (code, tests, review, ops) asked for on Codex goes to Claude when every
//! usable Codex account is at its reserve line, and is refused when no Claude account can take it either. Media,
//! scripts and "only Codex can do this" work, and a Design chat, are never moved.
use crate::accounts::{chat_work_kind, codex_reserve_route::{self, Route}};
use crate::{api, api::Failure, Server};
use serde_json::Value;

const KINDS: &str = "media, script, codex-only, code, test, review, ops";

/// The declared kind and its reason. An absent kind is `code`, or `media` for a Design chat (a visual mock-up is
/// image work). `codex-only` needs a reason: it is the one kind that cannot be checked, so it must be argued.
pub(super) fn parse_kind(args: &Value) -> Result<(String, Option<String>), Failure> {
    let kind = match args.get("kind") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_str()
                .and_then(chat_work_kind::parse)
                .ok_or_else(|| api::bad(format!("`kind` must be one of {KINDS}.")))?,
        ),
    };
    let reason = match args.get("kindReason") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_str()
                .map(str::trim)
                .filter(|r| !r.is_empty() && r.chars().count() <= 300)
                .ok_or_else(|| api::bad("`kindReason` must be one to 300 characters of text."))?
                .to_owned(),
        ),
    };
    if kind == Some("codex-only") && reason.is_none() {
        return Err(api::bad("`kind` codex-only needs `kindReason`: one sentence on what only Codex can do here."));
    }
    let declared = kind.unwrap_or(if args.get("design").is_some() { "media" } else { "code" });
    Ok((declared.to_owned(), reason))
}

/// `Some(reason)` when this create must run on Claude instead of the Codex it asked for (or inherits), `None` when it
/// stays as asked, and an error when it can run nowhere.
pub(super) async fn route_for_reserve(
    s: &Server,
    project: &str,
    caller: &str,
    preferred: Option<&Value>,
    declared: &str,
    claude_enabled: bool,
) -> Result<Option<String>, Failure> {
    if chat_work_kind::is_reserved(declared) {
        return Ok(None);
    }
    // A `provider` that is not text is the create's own error to report, not something to route around.
    if preferred.is_some_and(|p| !p.is_string()) {
        return Ok(None);
    }
    let asks_codex = match preferred.and_then(Value::as_str) {
        Some(provider) => provider == "codex", // provider-lint: allow(the reserve is a share of a Codex account's week; no other provider has one)
        None => {
            let (scope, who) = (project.to_owned(), caller.to_owned());
            api::db(s.clone(), move |db| {
                let ai = crate::chat::prepare::config(db)?;
                Ok(super::send::resolve_caller(db, &scope, &who, &ai)?.provider == "codex") // provider-lint: allow(the reserve is a share of a Codex account's week; no other provider has one)
            })
            .await
            .unwrap_or(false)
        }
    };
    if !asks_codex {
        return Ok(None);
    }
    match codex_reserve_route::for_ordinary_work(s, claude_enabled).await {
        Route::Stay => Ok(None),
        Route::Claude { reason } => Ok(Some(reason)),
        Route::Refuse { reason } => Err(api::bad(reason)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_absent_kind_is_code_or_media_for_a_design_chat() {
        assert_eq!(parse_kind(&json!({})).unwrap(), ("code".to_owned(), None));
        assert_eq!(parse_kind(&json!({"design":"home"})).unwrap().0, "media");
        assert_eq!(parse_kind(&json!({"design":"home","kind":"review"})).unwrap().0, "review", "a stated kind wins");
    }

    #[test]
    fn a_kind_is_one_of_the_seven_and_codex_only_needs_its_reason() {
        for kind in ["media", "script", "codex-only", "code", "test", "review", "ops"] {
            let args = json!({"kind": kind, "kindReason": "needs image generation"});
            assert_eq!(parse_kind(&args).unwrap().0, kind);
        }
        assert!(parse_kind(&json!({"kind":"research"})).unwrap_err().1.contains("must be one of"));
        assert!(parse_kind(&json!({"kind":5})).is_err());
        assert!(parse_kind(&json!({"kind":"codex-only"})).unwrap_err().1.contains("needs `kindReason`"));
        assert!(parse_kind(&json!({"kind":"codex-only","kindReason":"  "})).is_err());
        assert!(parse_kind(&json!({"kind":"code","kindReason":"x".repeat(301)})).is_err());
        assert_eq!(parse_kind(&json!({"kind":"code","kindReason":" why "})).unwrap().1.as_deref(), Some("why"));
    }
}
