//! Whether the chat a paper names could ever use it: a paper some other guard always stops (or one PPM never asks
//! for) is refused when it is proposed, so the user never signs a paper that can do nothing.
//!
//! What is checked, against what is true when the paper is proposed:
//! - a Settings action runs only from a PPM Assistant chat (`settings_run` is the Assistant's tool);
//! - a message must reach a chat the holder may message at all (not itself, not another project's chat from a project
//!   chat, not an Assistant chat), and the Assistant's messages to a project's manager chat never ask, so no paper;
//! - a shell command is checked against a paper only in a Claude or Codex chat, and a Codex chat can use a merge paper
//!   only when the signed command pins its commit (`--match-head-commit`).
//!
//! A message whose text looks like a secret is refused earlier, by [`super::target`]: no paper may allow one.
use super::{target::Target, target_shell};
use rusqlite::Connection;

/// The chat that would present the paper.
pub(crate) struct Holder<'a> {
    pub chat: &'a str,
    /// A PPM Assistant chat (the one proposing), rather than a chat of a project.
    pub assistant: bool,
    /// The project of a project chat; ignored for the Assistant.
    pub project: &'a str,
}

/// Why `holder` could never use a paper for `target`, or None when it could.
pub(crate) fn never_usable(db: &Connection, holder: &Holder, target: &Target) -> rusqlite::Result<Option<String>> {
    let who = if holder.assistant { "this Assistant chat".to_owned() } else { format!("chat {}", short(holder.chat)) };
    match target.kind {
        "settings_action" if !holder.assistant => Ok(Some(format!(
            "Only a PPM Assistant chat runs Settings actions (settings_run), so {who} could never use this paper."
        ))),
        "session_message" => message(db, holder, target, &who),
        _ if target.locked["tool"] == target_shell::SHELL => shell(db, holder, target, &who),
        _ => Ok(None),
    }
}

fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

fn message(db: &Connection, holder: &Holder, target: &Target, who: &str) -> rusqlite::Result<Option<String>> {
    let to = target.locked["target"].as_str().unwrap_or("");
    let project = if holder.assistant { crate::assistant::sessions::PROJECT } else { holder.project };
    let (ids, manager) = match crate::collab::send::paper_message_target(db, project, to) {
        Ok(found) => found,
        Err(why) => return Ok(Some(format!("A message from {who} to chat {} could never be sent: {why}", short(to)))),
    };
    let own = super::gate::chat_aliases(db, holder.chat)?;
    if ids.iter().any(|id| id == holder.chat || own.contains(id)) {
        return Ok(Some("A chat cannot message itself, so this paper could never be used.".into()));
    }
    if manager {
        return Ok(Some(
            "The PPM Assistant's messages to a project's manager chat never ask the user (even in a turn PPM opened on its own), so a paper for one would never be used."
                .into(),
        ));
    }
    Ok(None)
}

fn shell(db: &Connection, holder: &Holder, target: &Target, who: &str) -> rusqlite::Result<Option<String>> {
    let provider = crate::basic::sessions::chat_provider(db, holder.chat);
    match provider {
        Some("claude") => Ok(None),
        Some("codex") => {
            let command = target.locked["command"].as_str().unwrap_or("");
            let powershell = target.locked["shell"] == "powershell";
            let pinned = target_shell::parse_merge(command, powershell).is_some_and(|m| m.commit.is_some());
            Ok((target.locked["kind"] == "merge" && !pinned).then(|| {
                format!("{who} is a Codex chat: PPM cannot pin a Codex merge to the commit it checked, so it uses a merge paper there only when the signed command names --match-head-commit <sha>. Sign the command with it, or name a Claude chat.")
            }))
        }
        Some(other) => Ok(Some(format!(
            "Only a Claude or Codex chat's commands are checked against a paper, so {who} (a {other} chat) could never use this paper."
        ))),
        // The proposing Assistant chat itself, before PPM wrote down its provider: nothing known stops it.
        None if holder.assistant => Ok(None),
        None => Ok(Some(format!("PPM knows no chat {}, so this paper could never be used.", short(holder.chat)))),
    }
}
