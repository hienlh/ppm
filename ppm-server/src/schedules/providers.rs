//! Prompt schedule execution for Mock, Cursor, and Antigravity providers
//! (`scheduler-runner.ts` + `mock-provider.ts` / `cursor-provider.ts` / `antigravity-provider.ts`).
use super::{
    neutralize_ppm_tags,
    run::{Buffer, Outcome, SessionTarget},
};
use crate::{api, chat::sessions::insert_session, Server};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

const MOCK_RESPONSES: [&str; 5] = [
    "I can help you with that! Let me take a look at the code.",
    "Here's what I found after analyzing the project structure.",
    "I'll make those changes for you. Let me update the file.",
    "That looks like a good approach. Here's my suggestion:",
    "I've reviewed the code and here are my findings.",
];

const MOCK_CODE_BLOCK: &str =
    "\n\n```typescript\nfunction hello() {\n  console.log('Hello from PPM!');\n}\n```\n";

pub(super) struct ProviderClis {
    pub codex: OsString,
    pub cursor: Option<PathBuf>,
    pub agy: Option<PathBuf>,
    pub agy_available: bool,
}

impl ProviderClis {
    pub fn live(s: &Server) -> Self {
        Self {
            codex: crate::codex::cli::cli().unwrap_or_default(),
            cursor: crate::cursor::resolve_cursor_exe(),
            agy: None,
            agy_available: crate::antigravity::connection::is_available(Some(&s.home)),
        }
    }
}

/// Match TS `chatService.createSession` / `resumeSession`: refuse unregistered providers before creating a chat.
pub(super) fn check_provider_available(provider: &str, clis: &ProviderClis) -> Result<(), String> {
    match provider {
        "claude" | "codex" | "mock" => Ok(()),
        "cursor" if clis.cursor.is_some() => Ok(()),
        "antigravity" if clis.agy_available || clis.agy.is_some() => Ok(()),
        _ => Err(format!("Provider \"{provider}\" not found")),
    }
}

pub(crate) fn insert_provider_session(
    tx: &rusqlite::Connection,
    project: &str,
    title: &str,
    provider: &str,
) -> rusqlite::Result<(String, String)> {
    let (id, created) = insert_session(tx, project, title, false)?;
    record_provider(tx, &id, provider)?;
    Ok((id, created))
}

/// The rows that say which provider a new chat runs on (`row_provider` reads them back); Claude has none.
pub(crate) fn record_provider(tx: &rusqlite::Connection, id: &str, provider: &str) -> rusqlite::Result<()> {
    if provider == "codex" {
        tx.execute("INSERT INTO codex_sessions(id) VALUES(?)", [id])?;
    }
    if matches!(provider, "mock" | "cursor" | "antigravity") {
        tx.execute("INSERT INTO other_chat_providers(id,provider) VALUES(?,?)", rusqlite::params![id, provider])?;
    }
    if provider == "cursor" {
        tx.execute("INSERT INTO cursor_sessions(id) VALUES(?)", [id])?;
    } else if provider == "antigravity" {
        tx.execute("INSERT INTO antigravity_sessions(id) VALUES(?)", [id])?;
    }
    Ok(())
}

fn pick_mock_response() -> &'static str {
    let mut byte = [0u8; 1];
    let idx = if crate::platform::fill_random_bytes(&mut byte).is_ok() {
        (byte[0] as usize) % MOCK_RESPONSES.len()
    } else {
        0
    };
    MOCK_RESPONSES[idx]
}

/// Exact port of TS `MockProvider.sendMessage` drained by `scheduler-runner.ts`.
pub(super) async fn drive_mock(schedule: &Value, target: &SessionTarget) -> Result<Outcome, String> {
    let timeout_ms = schedule["timeout_ms"].as_u64().unwrap_or(1_800_000);
    let prompt = neutralize_ppm_tags(schedule["prompt"].as_str().unwrap_or(""));
    let lower = prompt.to_ascii_lowercase();
    let response = pick_mock_response();
    let mut buffer = Buffer::default();

    let drove = tokio::time::timeout(Duration::from_millis(timeout_ms), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        tokio::time::sleep(Duration::from_millis(250)).await;
        if lower.contains("file") || lower.contains("code") {
            tokio::time::sleep(Duration::from_millis(200)).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if lower.contains("delete") || lower.contains("remove") {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        for (i, word) in response.split(' ').enumerate() {
            if i > 0 {
                buffer.append(" ");
            }
            buffer.append(word);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if lower.contains("code") || lower.contains("example") {
            buffer.append(MOCK_CODE_BLOCK);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;

    let error = drove
        .is_err()
        .then(|| format!("Timed out after {timeout_ms}ms (aborted)"));
    Ok(Outcome {
        error,
        output: buffer.text(),
        cost: None,
        context_pct: None,
        resolved_session_id: Some(target.session_id.clone()),
        turn_id: None,
    })
}

/// Exact port of TS `CursorCliProvider` + `CliProvider.sendMessage` drained by `scheduler-runner.ts`.
pub(super) async fn drive_cursor(
    s: &Server,
    schedule: &Value,
    run_id: i64,
    target: &SessionTarget,
    cursor_exe: &Path,
) -> Result<Outcome, String> {
    use crate::cursor::{build_args, extract_session_id, find_store_db, map_cursor_event};

    let cwd = Path::new(schedule["project_path"].as_str().unwrap_or(""));
    if !cwd.is_dir() {
        return Err(format!("Project folder not found: {}", cwd.display()));
    }
    let timeout_ms = schedule["timeout_ms"].as_u64().unwrap_or(1_800_000);
    let prompt = neutralize_ppm_tags(schedule["prompt"].as_str().unwrap_or(""));

    let (ai, cfg) = api::db(s.clone(), |db| {
        let ai = crate::chat::prepare::config(db)?;
        let cfg = ai["providers"]["cursor"].clone();
        Ok((ai, cfg))
    })
    .await
    .map_err(|e| e.1)?;

    let cwd_str = cwd.to_string_lossy().into_owned();
    let is_resume = target.provider_id_on_disk.is_some()
        || find_store_db(&target.session_id, Some(&cwd_str)).is_some();
    let resume_id = target
        .provider_id_on_disk
        .as_deref()
        .unwrap_or(target.session_id.as_str());

    let perm = schedule["permission_mode"]
        .as_str()
        .filter(|v| !v.is_empty())
        .or_else(|| cfg["permission_mode"].as_str().filter(|v| !v.is_empty()));
    let model = cfg["model"].as_str().filter(|v| !v.is_empty());
    let args = build_args(is_resume.then_some(resume_id), &prompt, model, perm, is_resume);

    let spec_access = match target.project_name.as_deref() {
        Some(project) if !s.minimal_mode && crate::specs::mcp::any_spec_enabled(&ai) => {
            crate::specs::mcp::Access::new_scoped(s, project, &target.session_id, true, false).ok()
        }
        _ => None,
    };

    let mut cmd = tokio::process::Command::new(cursor_exe);
    cmd.args(&args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // The chat's token for the `ppm` the run's shells use, held until this function returns (it waits for the
    // process). A schedule that targets a folder has no project to scope a token to and gets none: its shell's `ppm`
    // then refuses to run (the AI-chat mark without a token), which is the intended fail-closed outcome.
    let chat_token = target.project_name.as_deref().map(|project| s.chat_cli_tokens.open(&target.session_id, project));
    crate::cursor::chat_env::configure(&mut cmd, &s.instance_env(), chat_token.as_ref());
    if let Some(ref sa) = spec_access {
        sa.configure_cursor_child(&mut cmd);
    }

    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    #[cfg(windows)]
    let mut cli_tree = crate::win_proc_tree::CliProcessTree::attach(child.id());
    if let Some(mut stderr) = child.stderr.take() {
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 {
                    break;
                }
            }
        });
    }
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "cursor-agent stdout unavailable".to_owned())?;
    let mut lines = BufReader::new(stdout).lines();

    let mut buffer = Buffer::default();
    let mut errors: Vec<String> = Vec::new();
    let mut captured_id: Option<String> = is_resume.then(|| resume_id.to_owned());
    let mut timed_out = false;
    let mut result_subtype: Option<&'static str> = None;

    #[cfg(windows)]
    let mut leftovers = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    let drove = tokio::time::timeout_at(deadline, async {
        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(raw) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            if captured_id.is_none() {
                if let Some(extracted) = extract_session_id(&raw) {
                    captured_id = Some(extracted.clone());
                    persist_cursor_id(s, schedule, run_id, target, &extracted).await;
                }
            }
            for ev in map_cursor_event(&raw) {
                if ev["type"] == "text" {
                    if let Some(t) = ev["content"].as_str() {
                        buffer.append(t);
                    }
                } else if ev["type"] == "error" {
                    if let Some(m) = ev["message"].as_str().filter(|m| !m.is_empty()) {
                        errors.push(m.to_owned());
                    }
                }
            }
        }
        drop(lines);
        #[cfg(windows)]
        {
            leftovers = cli_tree.snapshot_leftovers();
        }
        child.wait().await
    })
    .await;

    match drove {
        Err(_) => {
            timed_out = true;
            errors.push(format!("Timed out after {timeout_ms}ms (aborted)"));
            #[cfg(windows)]
            {
                cli_tree.terminate();
                let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            }
            #[cfg(not(windows))]
            terminate_child_bounded(&mut child).await;
        }
        Ok(Ok(status)) => {
            #[cfg(windows)]
            cli_tree.finish_and_reap(target.session_id.clone(), leftovers);
            result_subtype = Some(if status.success() {
                "success"
            } else {
                "error_during_execution"
            });
        }
        Ok(Err(e)) => {
            #[cfg(windows)]
            cli_tree.terminate();
            errors.push(e.to_string());
            result_subtype = Some("error_during_execution");
        }
    }
    drop(spec_access);

    let failed =
        timed_out || !errors.is_empty() || result_subtype.is_some_and(|st| st != "success");
    let error = failed.then(|| {
        if !errors.is_empty() {
            errors.join("\n")
        } else {
            format!("result: {}", result_subtype.unwrap_or("error_during_execution"))
        }
    });
    let resolved = if target.in_chat_sessions {
        target.session_id.clone()
    } else {
        captured_id.unwrap_or_else(|| target.session_id.clone())
    };
    Ok(Outcome {
        error,
        output: buffer.text(),
        cost: None,
        context_pct: None,
        resolved_session_id: Some(resolved),
        turn_id: None,
    })
}

#[cfg(not(windows))]
async fn terminate_child_bounded(child: &mut tokio::process::Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    if let Some(pid) = child.id().and_then(crate::platform::ProcessId::from_u32) {
        let _ = crate::platform::terminate_pid(pid);
    }
    if tokio::time::timeout(Duration::from_secs(2), child.wait())
        .await
        .is_err()
    {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    }
}

async fn persist_cursor_id(
    s: &Server,
    schedule: &Value,
    run_id: i64,
    target: &SessionTarget,
    cli_id: &str,
) {
    let sched_id = schedule["id"].as_i64().unwrap_or(0);
    let chat_id = target.session_id.clone();
    let in_chat = target.in_chat_sessions;
    let cid = cli_id.to_owned();
    let _ = api::db(s.clone(), move |db| {
        if in_chat {
            db.execute(
                "INSERT INTO cursor_sessions(id,cli_id) VALUES(?1,?2)
                 ON CONFLICT(id) DO UPDATE SET cli_id=excluded.cli_id",
                rusqlite::params![chat_id, cid],
            )?;
        } else {
            db.execute(
                "UPDATE schedules SET session_id=?2, updated_at=datetime('now') WHERE id=?1",
                rusqlite::params![sched_id, cid],
            )?;
            db.execute(
                "UPDATE schedule_runs SET session_id=?2 WHERE id=?1",
                rusqlite::params![run_id, cid],
            )?;
        }
        Ok(())
    })
    .await;
}

/// Exact port of TS `AntigravityProvider` ACP flow drained by `scheduler-runner.ts`.
pub(super) async fn drive_antigravity(
    s: &Server,
    schedule: &Value,
    run_id: i64,
    target: &SessionTarget,
    agy_override: Option<&Path>,
) -> Result<Outcome, String> {
    use crate::antigravity::{
        acp::{
            acp_mode_for, acp_prompt_blocks, acp_system_prompt_append, acp_turn_usage,
            agy_store_args, permission_outcome, stop_reason_events, AcpClient, AcpIncoming,
            AcpToolState, ACP_CONTROL_TIMEOUT_MS, ACP_LOAD_TIMEOUT_MS, CANCEL_GRACE_MS,
        },
        history::{all_brain_dirs, find_transcript_path},
        models::{parse_agy_models, resolve_model_id, stored_agy_models},
    };

    let cwd = Path::new(schedule["project_path"].as_str().unwrap_or(""));
    if !cwd.is_dir() {
        return Err(format!("Project folder not found: {}", cwd.display()));
    }
    let timeout_ms = schedule["timeout_ms"].as_u64().unwrap_or(1_800_000);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    let prompt = neutralize_ppm_tags(schedule["prompt"].as_str().unwrap_or(""));

    let ppm_home = s.home.clone();
    let (ai, cfg, brain_dirs, stored_models) = api::db(s.clone(), move |db| {
        let ai = crate::chat::prepare::config(db)?;
        let cfg = ai["providers"]["antigravity"].clone();
        let dirs = all_brain_dirs(db, &ppm_home);
        let stored = stored_agy_models(db);
        Ok((ai, cfg, dirs, stored))
    })
    .await
    .map_err(|e| e.1)?;

    let lookup_id = target
        .provider_id_on_disk
        .as_deref()
        .unwrap_or(target.session_id.as_str());
    let existing = find_transcript_path(lookup_id, &brain_dirs);
    // A scheduled turn runs on the provider's configured model, whose quota group's usage caps apply; an account at
    // its cap leaves the turn unrun, with the reason.
    let account = crate::antigravity::resolve_account_for_session(
        s,
        &target.session_id,
        existing.as_ref().map(|e| e.brain_dir.as_path()),
        cfg["model"].as_str().filter(|m| !m.is_empty()),
    )
    .await?;
    let acct_home = account
        .as_ref()
        .and_then(|a| a["home"].as_str())
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    let effective_home = acct_home
        .clone()
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_default();
    let store_args = agy_store_args(
        &effective_home,
        existing.as_ref().map(|e| e.brain_dir.as_path()),
    );

    // A schedule's chat in a project gets its token for the `ppm` its shells run, as an opened chat does.
    let chat_token = target.project_name.as_deref().map(|project| s.chat_cli_tokens.open(&target.session_id, project));
    let mut agy_env = s.chat_child_env("");
    agy_env.extend(chat_token.as_ref().map(|t| t.env()));
    let mut client = match AcpClient::spawn_with_env(
        agy_override,
        cwd,
        acct_home.as_deref(),
        acct_home.is_some(),
        &store_args,
        &agy_env,
    ) {
        Ok(c) => c,
        Err(e) => {
            return Ok(Outcome {
                error: Some(format!("Antigravity connection failed: {e}")),
                output: String::new(),
                cost: None,
                context_pct: None,
                resolved_session_id: Some(target.session_id.clone()),
                turn_id: None,
            });
        }
    };

    let (mut spec_access, mut db_access, mut tab_access) = (None, None, None);
    let mut mcp_list: Vec<Value> = Vec::new();
    if let Some(project) = target.project_name.as_deref().filter(|_| !s.minimal_mode) {
        let specs_on = crate::specs::mcp::any_spec_enabled(&ai);
        let sessions_on = crate::collab::any_enabled(&ai)
            || crate::collab::schedules::any_enabled(&ai);
        if specs_on || sessions_on {
            if let Ok(sa) = crate::specs::mcp::Access::new_scoped(
                s,
                project,
                &target.session_id,
                specs_on,
                sessions_on,
            ) {
                sa.mark_antigravity();
                mcp_list.extend(sa.acp_descriptors());
                spec_access = Some(sa);
            }
        }
        if let Ok(Some(da)) =
            crate::database::mcp::Access::offered(s, project, &target.session_id).await
        {
            mcp_list.push(da.acp_descriptor());
            db_access = Some(da);
        }
        if crate::tab_tools::any_on(&ai) {
            let ta = crate::tab_tools::Access::remote(s, &target.session_id);
            mcp_list.push(ta.acp_descriptor());
            tab_access = Some(ta);
        }
    }
    let mcp_servers = Value::Array(mcp_list);

    let mut buffer = Buffer::default();
    let mut errors: Vec<String> = Vec::new();
    let mut result_subtype: Option<String> = None;
    let mut context_pct: Option<f64> = None;
    let mut opened_sid: Option<String> = None;
    let mut pending_perms: Vec<Value> = Vec::new();

    let cwd_str = cwd.to_string_lossy().into_owned();
    let perm = schedule["permission_mode"]
        .as_str()
        .filter(|v| !v.is_empty())
        .or_else(|| cfg["permission_mode"].as_str().filter(|v| !v.is_empty()));
    let bypass = perm == Some("bypassPermissions");

    let drove = tokio::time::timeout_at(deadline, async {
        client
            .rpc
            .request(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {
                        "fs": {"readTextFile": false, "writeTextFile": false},
                        "terminal": false
                    },
                    "clientInfo": {"name": "ppm", "version": "0.0.0"}
                }),
                Some(ACP_CONTROL_TIMEOUT_MS),
            )
            .await
            .map_err(|e| format!("Antigravity connection failed: {e}"))?;

        let (acp_sid, opened) = if existing.is_some() {
            let rpc = client.rpc.clone();
            let load_fut = rpc.request(
                "session/load",
                json!({"sessionId": lookup_id, "cwd": cwd_str, "mcpServers": mcp_servers}),
                Some(ACP_LOAD_TIMEOUT_MS),
            );
            let res = drive_open_rpc(s, &mut client, &cwd_str, load_fut)
                .await
                .map_err(|e| format!("Antigravity connection failed: {e}"))?;
            (lookup_id.to_owned(), res)
        } else {
            let mut params = json!({"cwd": cwd_str, "mcpServers": mcp_servers});
            if let Some(append) = acp_system_prompt_append(cfg["system_prompt"].as_str(), None, None)
            {
                params["_meta"] = json!({"antigravity": {"systemPrompt": {"append": append}}});
            }
            let rpc = client.rpc.clone();
            let new_fut = rpc.request("session/new", params, Some(ACP_CONTROL_TIMEOUT_MS));
            let opened = drive_open_rpc(s, &mut client, &cwd_str, new_fut)
                .await
                .map_err(|e| format!("Antigravity connection failed: {e}"))?;
            let sid = opened
                .get("sessionId")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "Antigravity connection failed: agy opened no session.".to_owned())?
                .to_owned();
            (sid, opened)
        };
        opened_sid = Some(acp_sid.clone());

        if existing.is_none() {
            let acct_id = account
                .as_ref()
                .and_then(|a| a["id"].as_str())
                .map(str::to_owned);
            persist_antigravity_session(
                s,
                schedule,
                run_id,
                target,
                &acp_sid,
                &opened["models"],
                acct_id,
            )
            .await;
            if acp_sid != target.session_id {
                if let Some(ref mut sa) = spec_access {
                    sa.rekey_session(&acp_sid);
                }
                if let Some(ref da) = db_access {
                    da.rekey_session(&acp_sid);
                }
                if let Some(ref ta) = tab_access {
                    ta.rekey_session(&acp_sid, &target.session_id);
                }
                if let Some(ref token) = chat_token {
                    token.rekey_session(&acp_sid, &target.session_id);
                }
            }
        }

        let mut model_id = opened
            .pointer("/models/currentModelId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let agy_models = parse_agy_models(&opened["models"]).or(stored_models);
        let desired_model = resolve_model_id(
            cfg["model"].as_str(),
            cfg["effort"].as_str(),
            agy_models.as_ref(),
        );
        if let Some(ref want) = desired_model {
            if model_id.as_deref() != Some(want.as_str()) {
                if client
                    .rpc
                    .request(
                        "session/set_model",
                        json!({"sessionId": acp_sid, "modelId": want}),
                        Some(ACP_CONTROL_TIMEOUT_MS),
                    )
                    .await
                    .is_ok()
                {
                    model_id = Some(want.clone());
                }
            }
        }
        let current_mode = opened
            .pointer("/modes/currentModeId")
            .and_then(Value::as_str);
        let desired_mode = acp_mode_for(perm);
        if current_mode.is_some_and(|m| m != desired_mode) {
            let _ = client
                .rpc
                .request(
                    "session/set_mode",
                    json!({"sessionId": acp_sid, "modeId": desired_mode}),
                    Some(ACP_CONTROL_TIMEOUT_MS),
                )
                .await;
        }

        let rpc = client.rpc.clone();
        let mut prompt_fut = Box::pin(rpc.request(
            "session/prompt",
            json!({
                "sessionId": acp_sid,
                "prompt": acp_prompt_blocks(&prompt, None),
            }),
            None,
        ));
        let mut tools = AcpToolState::default();

        loop {
            tokio::select! {
                biased;
                ev = client.incoming.recv() => {
                    match ev {
                        Some(AcpIncoming::Notification { method, params }) if method == "session/update" => {
                            handle_acp_update(s, &cwd_str, &params, &mut tools, &mut buffer).await;
                        }
                        Some(AcpIncoming::Request { id, method, params }) => {
                            if method == "session/request_permission" {
                                let options = params
                                    .get("options")
                                    .and_then(Value::as_array)
                                    .cloned()
                                    .unwrap_or_default();
                                // The machine guard, as in a chat's turn: a command this machine never runs is rejected
                                // even when the schedule runs in Bypass.
                                let (tool, input) = crate::antigravity::acp::acp_tool_card(&params["toolCall"]);
                                let (guard_tool, guard_input) = crate::machine_guard::acp_call(&tool, &input);
                                if let Some(refusal) = crate::machine_guard::refusal_for(s, &guard_tool, &guard_input, cwd).await {
                                    log_warn!("machine-guard", "schedule run={run_id} refused an antigravity {guard_tool} call ({})", refusal.rule());
                                    let _ = client.rpc.respond(id, permission_outcome(&options, false)).await;
                                } else if bypass {
                                    let _ = client.rpc.respond(id, permission_outcome(&options, true)).await;
                                } else {
                                    pending_perms.push(id);
                                }
                            } else {
                                client.rpc.respond_error(id, -32601, &format!("Method not found: {method}")).await;
                            }
                        }
                        Some(AcpIncoming::Closed { code, last_stderr }) => {
                            let detail = if last_stderr.is_empty() {
                                String::new()
                            } else {
                                format!(": {last_stderr}")
                            };
                            let code_str = code
                                .map(|c| c.to_string())
                                .unwrap_or_else(|| "unknown".into());
                            errors.push(format!(
                                "Antigravity stopped unexpectedly (exit code {code_str}){detail}. Send the message again to continue."
                            ));
                            result_subtype = Some("error_during_execution".into());
                            break;
                        }
                        None => {
                            errors.push("Antigravity stopped unexpectedly (exit code unknown). Send the message again to continue.".into());
                            result_subtype = Some("error_during_execution".into());
                            break;
                        }
                        _ => {}
                    }
                }
                res = &mut prompt_fut => {
                    while let Ok(ev) = client.incoming.try_recv() {
                        if let AcpIncoming::Notification { method, params } = ev {
                            if method == "session/update" {
                                handle_acp_update(s, &cwd_str, &params, &mut tools, &mut buffer).await;
                            }
                        }
                    }
                    match res {
                        Ok(val) => {
                            let usage = acp_turn_usage(
                                val.get("usage"),
                                model_id.as_deref().unwrap_or("antigravity"),
                            );
                            let events = stop_reason_events(
                                val.get("stopReason").and_then(Value::as_str),
                                &acp_sid,
                                usage.as_ref(),
                            );
                            for ev in events {
                                match ev["type"].as_str() {
                                    Some("error") => {
                                        if let Some(m) = ev["message"].as_str().filter(|m| !m.is_empty()) {
                                            errors.push(m.to_owned());
                                        }
                                    }
                                    Some("done") => {
                                        if let Some(st) = ev["resultSubtype"].as_str() {
                                            result_subtype = Some(st.to_owned());
                                        }
                                        if let Some(pct) = ev["contextWindowPct"].as_f64() {
                                            context_pct = Some(pct);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Err(e) => {
                            errors.push(format!("Antigravity: {e}"));
                            result_subtype = Some("error_during_execution".into());
                        }
                    }
                    break;
                }
            }
        }
        Ok::<(), String>(())
    })
    .await;

    let timed_out = match drove {
        Ok(Ok(())) => false,
        Ok(Err(e)) => {
            errors.push(e);
            result_subtype = Some("error_during_execution".into());
            false
        }
        Err(_) => {
            errors.push(format!("Timed out after {timeout_ms}ms (aborted)"));
            for rpc_id in pending_perms.drain(..) {
                let _ = client
                    .rpc
                    .respond(rpc_id, json!({"outcome": {"outcome": "cancelled"}}))
                    .await;
            }
            if let Some(ref sid) = opened_sid {
                client
                    .rpc
                    .notify("session/cancel", json!({"sessionId": sid}))
                    .await;
                let _ = tokio::time::timeout(
                    Duration::from_millis(CANCEL_GRACE_MS.min(500)),
                    client.incoming.recv(),
                )
                .await;
            }
            true
        }
    };

    client.close().await;
    drop(spec_access);
    drop(db_access);
    drop(tab_access);
    drop(chat_token);

    let failed = timed_out
        || !errors.is_empty()
        || result_subtype
            .as_deref()
            .is_some_and(|st| st != "success");
    let error = failed.then(|| {
        if !errors.is_empty() {
            errors.join("\n")
        } else {
            format!("result: {}", result_subtype.unwrap_or_default())
        }
    });
    let resolved = if target.in_chat_sessions {
        target.session_id.clone()
    } else {
        opened_sid.unwrap_or_else(|| target.session_id.clone())
    };
    Ok(Outcome {
        error,
        output: buffer.text(),
        cost: None,
        context_pct,
        resolved_session_id: Some(resolved),
        turn_id: None,
    })
}

async fn drive_open_rpc<F>(
    s: &Server,
    client: &mut crate::antigravity::acp::AcpClient,
    cwd_str: &str,
    fut: F,
) -> Result<Value, String>
where
    F: std::future::Future<Output = Result<Value, String>>,
{
    use crate::antigravity::{acp::AcpIncoming, models::remember_agy_commands};

    tokio::pin!(fut);
    loop {
        tokio::select! {
            biased;
            ev = client.incoming.recv() => {
                match ev {
                    Some(AcpIncoming::Notification { method, params }) if method == "session/update" => {
                        if params.pointer("/update/sessionUpdate").and_then(Value::as_str) == Some("available_commands_update") {
                            let cmds = params["update"]["availableCommands"].clone();
                            let cwd_save = cwd_str.to_owned();
                            let _ = api::db(s.clone(), move |db| {
                                remember_agy_commands(db, &cwd_save, &cmds);
                                Ok(())
                            }).await;
                        }
                    }
                    Some(AcpIncoming::Request { id, method, .. }) => {
                        client.rpc.respond_error(id, -32601, &format!("Method not found: {method}")).await;
                    }
                    Some(AcpIncoming::Closed { .. }) | None => {
                        return Err("agy exited".into());
                    }
                    _ => {}
                }
            }
            res = &mut fut => {
                while let Ok(ev) = client.incoming.try_recv() {
                    if let AcpIncoming::Notification { method, params } = ev {
                        if method == "session/update"
                            && params.pointer("/update/sessionUpdate").and_then(Value::as_str) == Some("available_commands_update")
                        {
                            let cmds = params["update"]["availableCommands"].clone();
                            let cwd_save = cwd_str.to_owned();
                            let _ = api::db(s.clone(), move |db| {
                                remember_agy_commands(db, &cwd_save, &cmds);
                                Ok(())
                            }).await;
                        }
                    }
                }
                return res;
            }
        }
    }
}

async fn handle_acp_update(
    s: &Server,
    cwd_str: &str,
    params: &Value,
    tools: &mut crate::antigravity::acp::AcpToolState,
    buffer: &mut Buffer,
) {
    use crate::antigravity::{acp::map_acp_update, models::remember_agy_commands};

    let Some(update) = params.get("update") else {
        return;
    };
    if update.get("sessionUpdate").and_then(Value::as_str) == Some("available_commands_update") {
        let cmds = update["availableCommands"].clone();
        let cwd_save = cwd_str.to_owned();
        let _ = api::db(s.clone(), move |db| {
            remember_agy_commands(db, &cwd_save, &cmds);
            Ok(())
        })
        .await;
        return;
    }
    for ev in map_acp_update(update, tools) {
        if ev["type"] == "text" {
            if let Some(t) = ev["content"].as_str() {
                buffer.append(t);
            }
        }
    }
}

async fn persist_antigravity_session(
    s: &Server,
    schedule: &Value,
    run_id: i64,
    target: &SessionTarget,
    acp_sid: &str,
    models_val: &Value,
    acct_id: Option<String>,
) {
    let sched_id = schedule["id"].as_i64().unwrap_or(0);
    let chat_id = target.session_id.clone();
    let in_chat = target.in_chat_sessions;
    let new_id = acp_sid.to_owned();
    let models = models_val.clone();
    let _ = api::db(s.clone(), move |db| {
        crate::antigravity::models::remember_agy_models(db, &models);
        if in_chat {
            db.execute(
                "INSERT INTO antigravity_sessions(id,acp_id) VALUES(?1,?2)
                 ON CONFLICT(id) DO UPDATE SET acp_id=excluded.acp_id",
                rusqlite::params![chat_id, new_id],
            )?;
        } else {
            db.execute(
                "UPDATE schedules SET session_id=?2, updated_at=datetime('now') WHERE id=?1",
                rusqlite::params![sched_id, new_id],
            )?;
            db.execute(
                "UPDATE schedule_runs SET session_id=?2 WHERE id=?1",
                rusqlite::params![run_id, new_id],
            )?;
        }
        if let Some(aid) = acct_id {
            let _ = crate::accounts::orphans::bind_if_account_exists(db, &new_id, "antigravity", &aid);
        }
        Ok(())
    })
    .await;
}

pub(super) fn lookup_existing_session(
    db: &rusqlite::Connection,
    provider: &str,
    existing: &str,
    project_known: bool,
    path: &str,
) -> rusqlite::Result<Option<SessionTarget>> {
    match provider {
        "codex" => {
            let row: Option<(String, Option<String>)> = db
                .query_row(
                    "SELECT s.id, c.thread_id FROM chat_sessions s
                     LEFT JOIN codex_sessions c ON c.id = s.id
                     WHERE s.id = ?1 OR c.thread_id = ?1",
                    [existing],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((chat_id, thread_id)) = row {
                return Ok(Some(SessionTarget {
                    session_id: chat_id,
                    in_chat_sessions: true,
                    project_name: None,
                    provider_id_on_disk: thread_id,
                }));
            }
            if !project_known {
                return Ok(Some(SessionTarget {
                    session_id: existing.to_owned(),
                    in_chat_sessions: false,
                    project_name: None,
                    provider_id_on_disk: Some(existing.to_owned()),
                }));
            }
            Ok(None)
        }
        "cursor" => {
            let row: Option<(String, Option<String>)> = db
                .query_row(
                    "SELECT s.id, c.cli_id FROM chat_sessions s
                     LEFT JOIN cursor_sessions c ON c.id = s.id
                     WHERE s.id = ?1 OR c.cli_id = ?1",
                    [existing],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((chat_id, cli_id)) = row {
                return Ok(Some(SessionTarget {
                    session_id: chat_id,
                    in_chat_sessions: true,
                    project_name: None,
                    provider_id_on_disk: cli_id,
                }));
            }
            if !project_known {
                let on_disk = crate::cursor::find_store_db(existing, Some(path)).is_some();
                return Ok(Some(SessionTarget {
                    session_id: existing.to_owned(),
                    in_chat_sessions: false,
                    project_name: None,
                    provider_id_on_disk: on_disk.then(|| existing.to_owned()),
                }));
            }
            Ok(None)
        }
        "antigravity" => {
            let row: Option<(String, Option<String>)> = db
                .query_row(
                    "SELECT s.id, a.acp_id FROM chat_sessions s
                     LEFT JOIN antigravity_sessions a ON a.id = s.id
                     WHERE s.id = ?1 OR a.acp_id = ?1",
                    [existing],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((chat_id, acp_id)) = row {
                return Ok(Some(SessionTarget {
                    session_id: chat_id,
                    in_chat_sessions: true,
                    project_name: None,
                    provider_id_on_disk: acp_id,
                }));
            }
            if !project_known {
                return Ok(Some(SessionTarget {
                    session_id: existing.to_owned(),
                    in_chat_sessions: false,
                    project_name: None,
                    provider_id_on_disk: Some(existing.to_owned()),
                }));
            }
            Ok(None)
        }
        _ => {
            let known: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM chat_sessions WHERE id=?)",
                [existing],
                |r| r.get(0),
            )?;
            if known || !project_known {
                return Ok(Some(SessionTarget {
                    session_id: existing.to_owned(),
                    in_chat_sessions: known,
                    project_name: None,
                    provider_id_on_disk: None,
                }));
            }
            Ok(None)
        }
    }
}
