//! What is taken out of a turn before any of it goes to a model, and the scan that drops a turn still holding a secret.

use crate::assistant::telegram::ports::BoxFut;
use crate::Server;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// A run of key-like characters this long is cut whatever it is.
const LONG_RUN: usize = 120;
const SCAN_TIMEOUT: Duration = Duration::from_secs(20);
const FOUND: i32 = 42;

/// Cuts armoured blocks (PEM, age) and long encoded runs.
pub(crate) fn cut_blocks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("-----BEGIN") {
        out.push_str(&rest[..at]);
        out.push_str("[cut]");
        // An unclosed block takes the rest of the text with it.
        rest = match rest[at..].find("-----END") {
            Some(end) => {
                let tail = &rest[at + end + "-----END".len()..];
                tail.find("-----").map_or("", |close| &tail[close + 5..])
            }
            None => "",
        };
    }
    out.push_str(rest);
    let encoded = |c: char| c.is_ascii_alphanumeric() || "+/=_-".contains(c);
    let mut cut = String::with_capacity(out.len());
    let mut run = String::new();
    for c in out.chars().chain(std::iter::once('\0')) {
        if encoded(c) {
            run.push(c);
            continue;
        }
        cut.push_str(if run.len() >= LONG_RUN { "[cut]" } else { &run });
        run.clear();
        if c != '\0' {
            cut.push(c);
        }
    }
    cut
}

/// The same cleaning every text of a turn gets: blocks, the vault's values, then anything shaped like a secret.
pub(crate) fn clean(s: &Server, session: &str, text: &str) -> String {
    crate::logs::redact::redact_log_text_keep_chats(&s.vault.scrubber.scrub(&cut_blocks(text), Some(session)))
}

/// What the person typed in a message: nothing when another chat or PPM sent part of it, and without what they pasted.
pub(crate) fn typed(raw: &str) -> Option<String> {
    let (_, blocks) = crate::chat::rollout::decode_message_blocks(raw);
    if blocks.any() {
        return None;
    }
    let mut out = String::new();
    let mut rest = crate::suggestions::context_buffer::person_text(raw);
    while let Some(at) = rest.find("<pasted_content") {
        out.push_str(&rest[..at]);
        // An unclosed paste takes the rest of the message with it.
        rest = match rest[at..].find("</pasted_content") {
            Some(end) => {
                let tail = &rest[at + end..];
                tail.find('>').map_or_else(String::new, |close| tail[close + 1..].to_owned())
            }
            None => String::new(),
        };
    }
    out.push_str(&rest);
    Some(out.trim().to_owned()).filter(|t| !t.is_empty())
}

/// Looks for secrets the cleaning missed.
pub(crate) trait Scanner: Send + Sync {
    /// Why the job cannot run, when it cannot.
    fn available(&self) -> BoxFut<Result<(), String>>;
    fn has_secret(&self, text: String) -> BoxFut<Result<bool, String>>;
}

pub(crate) struct Gitleaks(pub String);

impl Default for Gitleaks {
    fn default() -> Self {
        Gitleaks("gitleaks".into())
    }
}

fn missing() -> String {
    "gitleaks is not installed. The job reads nothing without it.".into()
}

impl Scanner for Gitleaks {
    fn available(&self) -> BoxFut<Result<(), String>> {
        let program = self.0.clone();
        Box::pin(async move {
            let mut command = tokio::process::Command::new(program);
            command.arg("version").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
            match tokio::time::timeout(SCAN_TIMEOUT, command.status()).await {
                Ok(Ok(status)) if status.success() => Ok(()),
                _ => Err(missing()),
            }
        })
    }

    fn has_secret(&self, text: String) -> BoxFut<Result<bool, String>> {
        let program = self.0.clone();
        Box::pin(async move {
            let scan = async move {
                // Its output could quote the secret, so none of it is read.
                let mut child = tokio::process::Command::new(program)
                    .args(["stdin", "--redact", "--no-banner", "--exit-code", "42"])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .spawn()
                    .map_err(|e| e.to_string())?;
                let mut stdin = child.stdin.take().ok_or("no stdin")?;
                stdin.write_all(text.as_bytes()).await.map_err(|e| e.to_string())?;
                drop(stdin);
                match child.wait().await.map_err(|e| e.to_string())?.code() {
                    Some(0) => Ok(false),
                    Some(FOUND) => Ok(true),
                    code => Err(format!("gitleaks ended with {code:?}")),
                }
            };
            tokio::time::timeout(SCAN_TIMEOUT, scan).await.map_err(|_| "gitleaks took too long".to_owned())?
        })
    }
}
