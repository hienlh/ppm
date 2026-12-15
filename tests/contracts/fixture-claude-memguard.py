#!/usr/bin/python3
"""Deterministic Claude stream-json fixture for paired TS==Rust p15-memguard contract tests.

Handles:
  - `LIST_SESSIONS_MCP`: queries `tools/list` on the chat's `ppm-sessions` HTTP MCP server.
  - `CALL_MEMORY_WAIT <json>`: invokes `tools/call` `memory_wait` on `ppm-sessions`.
  - `HOOK_SHELL <tool_name> <command>`: sends a real `PreToolUse` `hook_callback` control_request
    to the server (matching either the bypass `Bash|PowerShell` hook or non-bypass `.*` hook)
    and returns the server's `control_response` + recorded bypass shell hook timeout.
  - `[PPM] Memory is back...` / `[PPM] Your memory wait ran out...`: records the wake message to
    `/scratch/wakes.jsonl` (tagged with `PPM_MEMGUARD_SIDE` or port) and answers cleanly.
"""
import http.client
import json
import os
import pathlib
import sys
import urllib.parse
import uuid

args = sys.argv[1:]
session = next((args[args.index(k) + 1] for k in ("--session-id", "--resume") if k in args), str(uuid.uuid4()))


def load_mcp_servers(argv):
    servers = {}
    i = 0
    while i < len(argv):
        if argv[i] == "--mcp-config" and i + 1 < len(argv):
            raw = argv[i + 1]
            i += 2
            try:
                data = json.loads(raw) if raw.lstrip().startswith("{") else json.loads(pathlib.Path(raw).read_text())
                if isinstance(data, dict) and isinstance(data.get("mcpServers"), dict):
                    servers.update(data["mcpServers"])
            except Exception:
                pass
        else:
            i += 1
    return servers


mcp_servers = load_mcp_servers(args)


def send(frame):
    print(json.dumps(frame), flush=True)


def model_usage():
    return {
        "claude-opus-4-6": {
            "inputTokens": 10,
            "outputTokens": 5,
            "cacheReadInputTokens": 0,
            "cacheCreationInputTokens": 0,
            "contextWindow": 200000,
            "costUSD": 0.001,
        }
    }


def emit_reply(sid, text):
    msg = {
        "role": "assistant",
        "model": "claude-opus-4-6",
        "type": "message",
        "id": str(uuid.uuid4()),
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 10, "output_tokens": 5},
    }
    answer = {
        "type": "assistant",
        "session_id": sid,
        "message": msg,
        "uuid": str(uuid.uuid4()),
        "parent_tool_use_id": None,
    }
    base = pathlib.Path(os.environ.get("CLAUDE_CONFIG_DIR", "/scratch/home/.claude"))
    slug = "".join(c if c.isalnum() else "-" for c in os.getcwd())
    target = base / "projects" / slug / (str(uuid.UUID(sid)) + ".jsonl")
    target.parent.mkdir(parents=True, exist_ok=True)
    with target.open("a") as f:
        f.write(json.dumps(answer) + "\n")
    send({
        "type": "stream_event",
        "session_id": sid,
        "uuid": str(uuid.uuid4()),
        "parent_tool_use_id": None,
        "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}},
    })
    send(answer)
    send({
        "type": "result",
        "subtype": "success",
        "session_id": sid,
        "uuid": str(uuid.uuid4()),
        "is_error": False,
        "num_turns": 1,
        "total_cost_usd": 0.001,
        "modelUsage": model_usage(),
    })


def extract_text(content):
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return "\n".join(b.get("text", "") for b in content if isinstance(b, dict))
    return ""


def call_sessions_mcp(payload):
    srv = mcp_servers.get("ppm-sessions")
    if not srv:
        return {"error": "no ppm-sessions mcp server attached"}
    url = srv["url"]
    parsed = urllib.parse.urlparse(url)
    headers = {"Content-Type": "application/json"}
    for k, v in (srv.get("headers") or {}).items():
        headers[k] = v
    conn = http.client.HTTPConnection(parsed.hostname, parsed.port, timeout=15)
    try:
        conn.request("POST", parsed.path, body=json.dumps(payload), headers=headers)
        res = conn.getresponse()
        raw = res.read().decode("utf-8", errors="replace")
        try:
            body = json.loads(raw)
        except Exception:
            body = raw
        return {"status": res.status, "body": body}
    finally:
        conn.close()


pre_tool_hooks = []
init_sent = False


def find_shell_hooks():
    # Every hook a shell call reaches, in the order the CLI would ask them: the explicit Bash|PowerShell hook
    # (bypass's heavy-command gate) first, then the catch-alls (the permission hook). A chat whose mode can change
    # registers both (ppm-rs does; TS registers the one its mode needs), and the hook for the mode it is not in
    # answers `{}`, so the call must go on to the next hook until one gives a verdict.
    explicit, catch_all = [], []
    for h in pre_tool_hooks:
        matcher = h.get("matcher") or ""
        ids = h.get("hookCallbackIds") or []
        if not ids:
            continue
        if "Bash" in matcher or "PowerShell" in matcher:
            explicit.append((ids[0], h.get("timeout")))
        elif matcher in ("", ".*"):
            catch_all.append((ids[0], h.get("timeout")))
    return explicit + catch_all


def find_shell_hook():
    hooks = find_shell_hooks()
    return hooks[0] if hooks else (None, None)


def read_control_response(expected_id):
    for raw in sys.stdin:
        raw = raw.strip()
        if not raw:
            continue
        f = json.loads(raw)
        if f.get("type") == "control_response":
            resp = f.get("response") or {}
            if resp.get("request_id") == expected_id:
                return resp
    return None


for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    frame = json.loads(line)
    if frame.get("type") == "control_request":
        req = frame.get("request") or {}
        if req.get("subtype") == "initialize":
            hooks = req.get("hooks") or {}
            pre_tool_hooks = hooks.get("PreToolUse") or []
            resp = {"commands": [], "models": [], "agents": [], "account": {}}
        else:
            resp = {}
        send({"type": "control_response", "response": {"subtype": "success", "request_id": frame["request_id"], "response": resp}})
        if req.get("subtype") == "initialize" and not init_sent:
            init_sent = True
            send({"type": "system", "subtype": "init", "session_id": session, "mcp_servers": []})
    elif frame.get("type") == "user":
        session = frame.get("session_id") or session
        if not init_sent:
            init_sent = True
            send({"type": "system", "subtype": "init", "session_id": session, "mcp_servers": []})
        text = extract_text((frame.get("message") or {}).get("content")).strip()
        last_line = next((l.strip() for l in reversed(text.splitlines()) if l.strip()), "")
        wake_idx = text.find("[PPM] Memory is back")
        if wake_idx < 0:
            wake_idx = text.find("[PPM] Your memory wait ran out")
        if wake_idx >= 0:
            wake_log = pathlib.Path("/scratch/wakes.jsonl")
            with wake_log.open("a") as wf:
                wf.write(json.dumps({
                    "cwd": os.getcwd(),
                    "session": session,
                    "text": text[wake_idx:],
                }) + "\n")
            emit_reply(session, "woken-ok")
        elif last_line == "LIST_SESSIONS_MCP":
            res = call_sessions_mcp({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}})
            emit_reply(session, json.dumps(res))
        elif last_line.startswith("CALL_MEMORY_WAIT "):
            raw_args = json.loads(last_line[len("CALL_MEMORY_WAIT "):])
            res = call_sessions_mcp({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {"name": "memory_wait", "arguments": raw_args},
            })
            emit_reply(session, json.dumps(res))
        elif last_line.startswith("HOOK_SHELL "):
            rest = last_line[len("HOOK_SHELL "):]
            tool_name, command = rest.split(" ", 1)
            shell_hooks = find_shell_hooks()
            if not shell_hooks:
                emit_reply(session, json.dumps({"error": "no PreToolUse shell hook registered", "hooks": pre_tool_hooks}))
            else:
                # Ask every matching hook, as the CLI does, and merge their verdicts deny > ask > allow. `timeout` stays the
                # first hook's (bypass's gate); `hooks` records each hook's own.
                timeout = shell_hooks[0][1]
                rank = {"deny": 3, "ask": 2, "allow": 1}
                resp, best, seen = None, 0, []
                for cb_id, hook_timeout in shell_hooks:
                    req_id = str(uuid.uuid4())
                    send({
                        "type": "control_request",
                        "request_id": req_id,
                        "request": {
                            "subtype": "hook_callback",
                            "callback_id": cb_id,
                            "input": {
                                "hook_event_name": "PreToolUse",
                                "tool_name": tool_name,
                                "tool_use_id": "toolu_" + req_id[:8],
                                "tool_input": {"command": command},
                                "cwd": os.getcwd(),
                            },
                        },
                    })
                    answer = read_control_response(req_id)
                    inner = (answer or {}).get("response") or {}
                    decision = (inner.get("hookSpecificOutput") or {}).get("permissionDecision")
                    seen.append({"id": cb_id, "timeout": hook_timeout, "decision": decision})
                    if resp is None or rank.get(decision, 0) > best:
                        resp, best = answer, rank.get(decision, 0)
                emit_reply(session, json.dumps({"timeout": timeout, "hooks": seen, "response": resp}))
        else:
            emit_reply(session, f"echo:{text}")
