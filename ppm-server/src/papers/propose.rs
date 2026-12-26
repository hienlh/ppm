//! Working out a proposal before its card (`paper_propose`): what the paper would lock, for which chat, when and how
//! often, and what the card shows the user. Reading GitHub (a merge's branches) and the draft file (a message's text)
//! happens here, before anything is asked; the user signs what PPM read, not what the AI said.
use super::{conditions, store, target, target_shell};
use crate::{api, Server};
use serde_json::{json, Value};

/// The terms of a proposal: the target, the chat that may present it, the window and the uses.
#[derive(Debug)]
pub(crate) struct Terms {
    pub target: target::Target,
    pub chat: String,
    pub from: i64,
    pub until: i64,
    pub uses: i64,
    pub reason: String,
}

/// What the card shows beyond the terms.
#[derive(Default)]
pub(crate) struct Card {
    facts: Vec<Value>,
    body: Option<Value>,
    warning: Option<String>,
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v[key].as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

/// The window, uses and reason of a proposal, with the target `tool` locks for `call` (already read: a merge's branches,
/// a message's draft hash). Pure.
pub(crate) fn terms(args: &Value, tool: &str, call: &Value, chat: &str, now: i64) -> Result<Terms, String> {
    let target = target::for_paper(tool, call)?;
    let from = super::tools::parse_time(&args["validFrom"], "validFrom")?.unwrap_or(now).max(now);
    let until = super::tools::parse_time(&args["validUntil"], "validUntil")?.ok_or("`validUntil` is required: when the paper stops being usable (at most 7 days).")?;
    let uses = match &args["uses"] {
        Value::Null => 1,
        v => v.as_i64().ok_or("`uses` must be a whole number from 1 to 5.")?,
    };
    if let Some(why) = store::invalid_terms(from, until, uses, now) {
        return Err(why);
    }
    let reason = text(args, "reason").ok_or("`reason` is required: why the user should sign it, in one line.")?;
    Ok(Terms { target, chat: chat.to_owned(), from, until, uses, reason: reason.chars().take(300).collect() })
}

/// The line that says so loudly when a merge needs no blind check only because its project declares no money or rules
/// paths: worded for Nxsys's own repos, whose payroll code is exactly that.
pub(crate) fn undeclared_warning(repo: &str) -> String {
    if conditions::is_nxsys_repo(repo) {
        "The Nxsys project has not declared its money and rules paths yet, so this merge needs no blind check.".into()
    } else {
        format!("This project declares no money or rules paths ({}), so this merge needs no blind check.", conditions::PROJECT_FILE)
    }
}

/// Reads what the proposal names from GitHub and the draft file, and returns the call to lock with what the card shows.
async fn resolve(s: &Server, tool: &str, call: &Value, chat: &str) -> Result<(Value, Card), String> {
    let bare = target::bare_tool(tool);
    let mut card = Card::default();
    if target_shell::is_shell_tool(bare) || bare == target_shell::SHELL {
        let command = text(call, "command").ok_or("`call.command` is required: the exact command the paper allows.")?.to_owned();
        let powershell = bare == "PowerShell" || call["shell"] == "powershell";
        let mut out = json!({"command": command, "shell": if powershell { "powershell" } else { "bash" }});
        card.body = Some(json!({"label": "Command, exactly", "text": command, "format": "code"}));
        if let Some(m) = target_shell::parse_merge(&command, powershell) {
            let view = conditions::fetch_pr(&m.repo, m.pr).await?;
            let (Some(base), Some(head)) = (view["baseRefName"].as_str(), view["headRefName"].as_str()) else {
                return Err("GitHub did not name the PR's branches.".into());
            };
            out["base"] = json!(base);
            out["head"] = json!(head);
            let blind = call["blindCheck"] == true;
            out["blindCheck"] = json!(blind);
            let path = {
                let chat = chat.to_owned();
                api::db(s.clone(), move |db| Ok(conditions::project_path_of_chat(db, &chat)?)).await.map_err(|e| e.1)?.unwrap_or_default()
            };
            // What the PR's base branch declares on GitHub, and the project folder.
            let globs = conditions::all_declared(&m.repo, base, &path, &[]).await?;
            // Locked with the paper: the chat's own folder cannot narrow them before the paper is used.
            out["declaredPaths"] = json!(globs);
            card.facts.push(json!({"label": "Pull request", "value": format!("#{} {} in {}", m.pr, view["title"].as_str().unwrap_or("").chars().take(120).collect::<String>(), m.repo)}));
            card.facts.push(json!({"label": "Branches", "value": format!("{head} into {base}")}));
            card.facts.push(json!({"label": "When used", "value": "PPM checks the PR is still open and every check passed at its head commit, and merges that commit only"}));
            let blind_fact = if blind {
                "Required: you mark this PR as touching money or rules".to_owned()
            } else if !globs.is_empty() {
                format!("Required when the PR changes {}", globs.join(", "))
            } else {
                card.warning = Some(undeclared_warning(&m.repo));
                "Not required: the project declares no money or rules paths".to_owned()
            };
            card.facts.push(json!({"label": "Blind check", "value": blind_fact, "tone": "warning"}));
            return Ok((out, card));
        }
        let path = text(call, "draftFile").ok_or("`call.draftFile` is required: a message paper locks the text of one draft file the command sends.")?.to_owned();
        if crate::smart_approval::types::is_secret_path(&path) {
            return Err("The draft file is in a place that holds secrets.".into());
        }
        let read = path.clone();
        let (sha, draft) = tokio::task::spawn_blocking(move || conditions::read_draft(&read)).await.map_err(|_| "The draft file could not be read.".to_owned())??;
        let name = std::path::Path::new(&path).file_name().and_then(|n| n.to_str()).unwrap_or(&path).to_owned();
        out["draft"] = json!({"path": path, "sha256": sha});
        card.facts.push(json!({"label": "Command, exactly", "value": command}));
        card.facts.push(json!({"label": "Draft", "value": format!("{path} (sha256 {})", &sha[..12])}));
        card.facts.push(json!({"label": "When used", "value": "PPM hashes the draft file again (any change since you signed and nothing is sent) and, in a Claude chat, sends its own copy of the text it checked"}));
        card.body = Some(json!({"label": format!("Text of {name}, exactly"), "text": draft, "format": "text"}));
        return Ok((out, card));
    }
    if matches!(bare, "send_to_session" | target::SESSION_COLLAB) {
        // The user reads the exact text on the card: a proposal names it, never only its hash.
        let (Some(message), Some(to)) = (call["message"].as_str().filter(|m| !m.trim().is_empty()), text(call, "sessionId").or_else(|| text(call, "target"))) else {
            return Err("`call` must name `sessionId` and the exact `message`.".into());
        };
        let to = to.to_owned();
        card.facts.push(json!({"label": "To chat", "value": to}));
        card.body = Some(json!({"label": "Message, exactly", "text": message, "format": "text"}));
        // The mode the chat would run the message in now, read here and locked with the paper (never what the AI says):
        // if the chat runs in another mode when the paper is used, it is not used.
        let states = s.chats.chat_target_states();
        let mode = api::db(s.clone(), move |db| super::gate::message_target_mode(db, &states, &to)).await.map_err(|e| e.1)?;
        let mut out = call.clone();
        match mode {
            Some(mode) => {
                card.facts.push(json!({"label": "While it runs in", "value": mode, "tone": "warning"}));
                out["targetMode"] = json!(mode);
            }
            None => {
                if let Some(o) = out.as_object_mut() {
                    o.remove("targetMode");
                }
            }
        }
        return Ok((out, card));
    }
    Ok((call.clone(), card))
}

fn summary(t: &Terms, card: Card, caller: &str, chat_label: &str) -> Value {
    let mut facts = vec![
        json!({"label": "Allows", "value": t.target.label}),
        json!({"label": "Only for", "value": if t.chat == caller { format!("this Assistant chat ({})", short(caller)) } else { chat_label.to_owned() }}),
        json!({"label": "From", "value": store::iso(t.from)}),
        json!({"label": "Until", "value": store::iso(t.until)}),
        json!({"label": "Uses", "value": t.uses.to_string()}),
        json!({"label": "Why", "value": t.reason}),
    ];
    facts.extend(card.facts);
    facts.push(json!({"label": "Sign it", "value": "On this card in the PPM Assistant's chat, or on Telegram. An answer from anywhere else signs nothing."}));
    facts.push(json!({"label": "Asks because", "value": "A signed paper lets a later turn do exactly this without asking you, even one PPM opened on its own — asks even in Full mode", "tone": "warning"}));
    let mut out = json!({"headline": format!("Sign a paper: {}", t.target.label), "facts": facts});
    if let Some(body) = card.body {
        out["body"] = body;
    }
    if let Some(w) = card.warning {
        out["warning"] = json!(w);
    }
    out
}

/// The terms and card of a proposal by Assistant chat `caller`, or why it cannot be signed.
pub(crate) async fn prepare(s: &Server, caller: &str, args: &Value, now: i64) -> Result<(Terms, Value), String> {
    let tool = text(args, "tool").ok_or("`tool` is required: settings_run, shell or send_to_session.")?;
    let chat = text(args, "chat").unwrap_or(caller).to_owned();
    let (chat_label, project) = if chat == caller {
        (String::new(), String::new())
    } else {
        let id = chat.clone();
        let project = api::db(s.clone(), move |db| Ok(crate::ai_messages::message_assistant::chat_project(db, &id)?)).await.map_err(|e| e.1)?;
        let project = project.filter(|p| p != crate::assistant::ASSISTANT_PROJECT).ok_or("`chat` names no chat of a registered project.")?;
        (format!("chat {} in {project}", short(&chat)), project)
    };
    let (call, card) = resolve(s, tool, &args["call"], &chat).await?;
    let t = terms(args, tool, &call, &chat, now)?;
    // A paper the named chat could never use (another guard always stops it, or PPM never asks for it) is not offered.
    let (holder_chat, target) = (chat.clone(), t.target.clone());
    let assistant = chat == caller;
    let never = api::db(s.clone(), move |db| {
        let holder = super::usable::Holder { chat: &holder_chat, assistant, project: &project };
        Ok(super::usable::never_usable(db, &holder, &target)?)
    })
    .await
    .map_err(|e| e.1)?;
    if let Some(why) = never {
        return Err(why);
    }
    let summary = summary(&t, card, caller, &chat_label);
    Ok((t, summary))
}

#[cfg(test)]
#[path = "propose_tests.rs"]
mod tests;
