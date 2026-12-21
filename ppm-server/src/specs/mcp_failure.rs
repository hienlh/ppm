//! What `/api/sessions-mcp` and `/api/specs-mcp` say, and log, when a tool call fails inside PPM (a 5xx `Failure`, most
//! often a SQLite error). A 4xx `Failure` is the caller's mistake and is shown as it is; every other one used to become a
//! bare JSON-RPC "Internal error" with nothing in `ppm.log`, so neither the chat nor the user could tell a busy database
//! from a bug.
use crate::api::Failure;
use crate::storage::busy_wait::is_busy_message;

/// The longest reason written to the log.
const LOG_REASON_CHARS: usize = 160;

/// What a server failure is, in words a chat can act on.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// SQLite could not get the lock: a retry in a few seconds usually works.
    DatabaseBusy,
    /// A write the database refused (a unique or foreign-key rule).
    DatabaseConstraint,
    /// Any other server-side failure.
    Server,
}

pub(crate) fn classify(failure: &Failure) -> Kind {
    if is_busy_message(&failure.1) {
        Kind::DatabaseBusy
    } else if failure.1.contains("constraint failed") {
        Kind::DatabaseConstraint
    } else {
        Kind::Server
    }
}

/// The reason without anything a caller sent: parsers (serde) quote the offending value after a `"`, so the text is
/// cut there, then shortened. SQLite's own messages name a table or column, never a row's content.
pub(crate) fn safe_reason(failure: &Failure) -> String {
    let reason = failure.1.split('"').next().unwrap_or_default().trim();
    reason.chars().take(LOG_REASON_CHARS).collect()
}

/// The text the chat gets as an error result.
pub(crate) fn chat_text(tool: &str, failure: &Failure) -> String {
    match classify(failure) {
        Kind::DatabaseBusy => "PPM is busy (its database is locked). Nothing was lost: try the same call again in a few seconds.".into(),
        Kind::DatabaseConstraint => format!("PPM's database refused {tool}: {}. The call was logged in ppm.log.", safe_reason(failure)),
        Kind::Server => format!("PPM failed inside {tool} (server error {}). The call was logged in ppm.log.", failure.0.as_u16()),
    }
}

/// Writes the warn line (tool, kind, status, reason; never the arguments) and returns the chat's text.
pub(crate) fn report(tool: &str, failure: &Failure) -> String {
    log_warn!(
        "mcp",
        "tool {tool} failed: {:?}, status {}, reason: {}",
        classify(failure),
        failure.0.as_u16(),
        safe_reason(failure)
    );
    chat_text(tool, failure)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    fn failure(message: &str) -> Failure {
        Failure(StatusCode::INTERNAL_SERVER_ERROR, message.into())
    }

    #[test]
    fn a_locked_database_says_ppm_is_busy_and_to_retry() {
        for message in ["database is locked", "database table is locked", "database is busy"] {
            let f = failure(message);
            assert_eq!(classify(&f), Kind::DatabaseBusy, "{message}");
            let text = chat_text("report_reply", &f);
            assert!(text.contains("busy") && text.contains("again in a few seconds"), "{text}");
        }
    }

    #[test]
    fn a_constraint_names_the_column_and_any_other_failure_names_the_tool() {
        let constraint = failure("UNIQUE constraint failed: assistant_card_replies.id");
        assert_eq!(classify(&constraint), Kind::DatabaseConstraint);
        assert!(chat_text("report_reply", &constraint).contains("assistant_card_replies.id"));
        let other = failure("no such table: assistant_card_replies");
        assert_eq!(classify(&other), Kind::Server);
        let text = chat_text("report_reply", &other);
        assert!(text.contains("report_reply") && text.contains("500") && !text.contains("Internal error"), "{text}");
    }

    #[test]
    fn the_logged_reason_never_carries_a_quoted_value() {
        let f = failure("invalid type: string \"my secret message\", expected a map at line 1");
        assert_eq!(safe_reason(&f), "invalid type: string");
        assert!(!chat_text("report_reply", &f).contains("secret"));
        assert!(safe_reason(&failure(&"x".repeat(1000))).chars().count() <= LOG_REASON_CHARS);
    }
}
