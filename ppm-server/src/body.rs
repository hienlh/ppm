//! A JSON request body read the way the reference's handlers read it, for the routes where that
//! differs from axum's `Json`: no Content-Type check (Hono's `c.req.json()` ignores it) and, when the
//! body does not parse, the answer the reference's handler gives (a 500 or 400 carrying
//! JavaScriptCore's wording, a bare 500 from the generic handler, or the handler's own validation
//! running on `{}`). Each route names which one with a policy type: `Body<Value, Caught500>`.
//!
//! The reference resolves a project in a middleware, before any handler reads its body, so an
//! unknown project is a 404 whatever the body is. A `Body` on a `/api/project/<name>/…` route does
//! the same before it reads a byte.
use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{FromRef, FromRequest, Request},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::marker::PhantomData;

/// What a route answers when its body does not parse.
pub trait Policy {
    /// `Some(response)` refuses with the JavaScriptCore `message` ("Unexpected EOF"); `None` lets the
    /// handler run on an empty object, as a `.catch(() => ({}))` does.
    fn refuse(message: &str) -> Option<Response>;
}

fn envelope(status: StatusCode, error: String) -> Response {
    (status, Json(json!({"ok": false, "error": error}))).into_response()
}

/// The handler has no catch: the generic handler's JSON 500 carries Bun's message.
pub struct Caught500;
impl Policy for Caught500 {
    fn refuse(message: &str) -> Option<Response> {
        Some(envelope(StatusCode::INTERNAL_SERVER_ERROR, format!("JSON Parse error: {message}")))
    }
}

/// `/api/fs/*`: the same 500, with the error code the filesystem routes add to every failure.
pub struct FsCaught500;
impl Policy for FsCaught500 {
    fn refuse(message: &str) -> Option<Response> {
        Some((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"ok": false, "error": format!("JSON Parse error: {message}"), "code": "EFAIL"})),
        )
            .into_response())
    }
}

/// The handler catches the parse error and answers 400 with Bun's message.
pub struct Caught400;
impl Policy for Caught400 {
    fn refuse(message: &str) -> Option<Response> {
        Some(envelope(StatusCode::BAD_REQUEST, format!("JSON Parse error: {message}")))
    }
}

/// The route's own words before Bun's, as `files/replace` has them.
pub struct Malformed400;
impl Policy for Malformed400 {
    fn refuse(message: &str) -> Option<Response> {
        Some(envelope(StatusCode::BAD_REQUEST, format!("Malformed replace request: JSON Parse error: {message}")))
    }
}

/// Uncaught: Hono's `onError` answers a bare text/plain 500, with no JSON envelope.
pub struct Uncaught500;
impl Policy for Uncaught500 {
    fn refuse(_: &str) -> Option<Response> {
        Some((StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response())
    }
}

/// `.catch(() => ({}))`: the handler's own validation answers for an empty object.
pub struct AsEmpty;
impl Policy for AsEmpty {
    fn refuse(_: &str) -> Option<Response> {
        None
    }
}

pub struct Body<T, P>(pub T, pub PhantomData<P>);

/// Bun.serve's default `maxRequestBodySize`: a larger body is refused with a 413 before any handler.
const BODY_LIMIT: usize = 128 * 1024 * 1024;

/// A request's body, read only when the handler asks for it (after its project check) and bounded by
/// the reference server's limit rather than axum's 2 MiB default, which would answer 413 where the
/// reference reads the body and answers for it.
pub async fn read(req: Request) -> Result<Bytes, api::Failure> {
    axum::body::to_bytes(req.into_body(), BODY_LIMIT)
        .await
        .map_err(|_| api::Failure(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large".into()))
}

/// A body as the reference parses it: JavaScriptCore's wording for what it refuses. An empty body, a
/// bare word and a truncated document are worded as JSC words them (checked against the pinned
/// reference); other malformed input gets the nearest match, `Unrecognized token`, or `Expected '}'`
/// for an object whose key is not a string.
pub fn parse_reference(body: &[u8]) -> Result<Value, String> {
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim_start();
    let Some(first) = trimmed.chars().next() else {
        return Err("Unexpected EOF".into());
    };
    match serde_json::from_slice::<Value>(body) {
        Ok(v) => Ok(v),
        Err(e) if e.is_eof() => Err("Unexpected EOF".into()),
        Err(_) if first.is_ascii_alphabetic() || first == '_' || first == '$' => {
            let word: String =
                trimmed.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$').collect();
            // JavaScriptCore quotes at most 200 characters of the word, then "...".
            let word = if word.chars().count() > 200 { format!("{}...", word.chars().take(200).collect::<String>()) } else { word };
            Err(format!("Unexpected identifier \"{word}\""))
        }
        Err(e) if e.to_string().starts_with("key must be a string") => Err("Expected '}'".into()),
        Err(e) => {
            let at = e.column().saturating_sub(1);
            let bad = text.lines().nth(e.line().saturating_sub(1)).and_then(|l| l.chars().nth(at)).unwrap_or(first);
            Err(format!("Unrecognized token '{bad}'"))
        }
    }
}

/// The lazy form, for a handler that has to do something before it reads its body (a route whose
/// action reads none, or one whose own check comes first): take `Bytes`, then call this.
pub fn parse<P: Policy>(bytes: &[u8]) -> Result<Value, Response> {
    match parse_reference(bytes) {
        Ok(v) => Ok(v),
        Err(message) => P::refuse(&message).map_or_else(|| Ok(json!({})), Err),
    }
}

/// The same words as `Caught400`/`Caught500`, for a handler that answers with an `api::Failure`.
pub fn parse_or_failure(bytes: &[u8], status: StatusCode) -> Result<Value, api::Failure> {
    parse_reference(bytes).map_err(|m| api::Failure(status, format!("JSON Parse error: {m}")))
}

/// The project a `/api/project/<name>/…` request names, decoded.
fn project_of(path: &str) -> Option<String> {
    let mut segments = path.trim_start_matches('/').split('/');
    if (segments.next()?, segments.next()?) != ("api", "project") {
        return None;
    }
    let name = segments.next().filter(|n| !n.is_empty())?;
    let name = percent_encoding::percent_decode_str(name).decode_utf8_lossy().into_owned();
    // The assistant's own project is not in `projects`; the chat routes resolve it themselves.
    (name != crate::assistant::ASSISTANT_PROJECT).then_some(name)
}

impl<S, T, P> FromRequest<S> for Body<T, P>
where
    S: Send + Sync,
    Server: FromRef<S>,
    T: DeserializeOwned,
    P: Policy,
{
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Response> {
        if let Some(name) = project_of(req.uri().path()) {
            let server = Server::from_ref(state);
            if let Err(refused) = api::db(server, move |db| api::project_path(db, &name).map(drop)).await {
                return Err(refused.into_response());
            }
        }
        let bytes = read(req).await.map_err(IntoResponse::into_response)?;
        let value = parse::<P>(&bytes)?;
        match serde_json::from_value::<T>(value) {
            Ok(v) => Ok(Body(v, PhantomData)),
            Err(e) => match P::refuse(&e.to_string()) {
                Some(response) => Err(response),
                None => Err(envelope(StatusCode::BAD_REQUEST, e.to_string())),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wording_of_a_body_that_does_not_parse() {
        assert_eq!(parse_reference(b"").unwrap_err(), "Unexpected EOF");
        assert_eq!(parse_reference(b"  ").unwrap_err(), "Unexpected EOF");
        assert_eq!(parse_reference(br#"{"path":"#).unwrap_err(), "Unexpected EOF");
        assert_eq!(parse_reference(b"{nope").unwrap_err(), "Expected '}'");
        assert_eq!(parse_reference(b"path=/x").unwrap_err(), "Unexpected identifier \"path\"");
        let long = parse_reference("x".repeat(300).as_bytes()).unwrap_err();
        assert_eq!(long, format!("Unexpected identifier \"{}...\"", "x".repeat(200)));
        assert_eq!(parse_reference(b"[1]").unwrap(), json!([1]));
        assert_eq!(parse_reference(b"null").unwrap(), Value::Null);
    }

    #[test]
    fn a_project_is_named_only_by_the_project_scoped_routes() {
        assert_eq!(project_of("/api/project/demo/git/stage").as_deref(), Some("demo"));
        assert_eq!(project_of("/api/project/my%20app/files/create").as_deref(), Some("my app"));
        assert_eq!(project_of("/api/projects/demo/settings"), None);
        assert_eq!(project_of("/api/fs/copy"), None);
    }
}
