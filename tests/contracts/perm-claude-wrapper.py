#!/usr/bin/python3
"""Wrapper around real Claude CLI for p8-permission-policy.mjs.

When /scratch/perm-fake-claude-ps does NOT exist, transparently execs /tools/real-claude
with the exact arguments. When /scratch/perm-fake-claude-ps DOES exist, runs a minimal
stream-json Claude fixture that exercises PreToolUse and can_use_tool for harmless
PowerShell tool calls without executing any shell command.
"""
import json
import os
import pathlib
import re
import sys
import uuid

if not pathlib.Path("/scratch/perm-fake-claude-ps").exists():
    os.execv("/tools/real-claude", ["/tools/real-claude", *sys.argv[1:]])

assert os.environ["HOME"] == "/scratch/home"
args = sys.argv[1:]
session = next((args[args.index(k) + 1] for k in ("--session-id", "--resume") if k in args), str(uuid.uuid4()))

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

def extract_text(content):
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return "\n".join(b.get("text", "") for b in content if isinstance(b, dict))
    return ""

def write_transcript(sid, entry):
    base = pathlib.Path(os.environ.get("CLAUDE_CONFIG_DIR", "/scratch/home/.claude"))
    assert str(base).startswith("/scratch/")
    slug = "".join(c if c.isalnum() else "-" for c in os.getcwd())
    target = base / "projects" / slug / (str(uuid.UUID(sid)) + ".jsonl")
    target.parent.mkdir(parents=True, exist_ok=True)
    with target.open("a") as f:
        f.write(json.dumps(entry) + "\n")

def read_control_response(expected_req_id):
    for raw in sys.stdin:
        raw = raw.strip()
        if not raw:
            continue
        frame = json.loads(raw)
        if frame.get("type") == "control_response":
            resp = frame.get("response") or {}
            if resp.get("request_id") == expected_req_id:
                return resp.get("response") or {}
        elif frame.get("type") == "control_request":
            req = frame.get("request") or {}
            send({"type": "control_response", "response": {"subtype": "success", "request_id": frame["request_id"], "response": {}}})
    return {}

pre_tool_hooks = []
init_sent = False

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    frame = json.loads(line)
    if frame.get("type") == "control_request":
        req = frame.get("request") or {}
        if req.get("subtype") == "initialize":
            hooks = (req.get("hooks") or {}).get("PreToolUse") or []
            pre_tool_hooks = hooks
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
        text = extract_text((frame.get("message") or {}).get("content"))
        spec = {"mode": "pre_tool_use", "tool": "PowerShell", "command": "Get-Date"}
        for ln in text.splitlines():
            if ln.startswith("PERM_CLAUDE_PS: "):
                spec = json.loads(ln[len("PERM_CLAUDE_PS: "):])
                break
        tool_name = spec.get("tool", "PowerShell")
        tool_input = {"command": spec.get("command", "Get-Date")}
        tu_id = f"ps-{uuid.uuid4().hex[:8]}"

        # Emit tool_use assistant block
        tu_msg = {
            "role": "assistant",
            "model": "claude-opus-4-6",
            "type": "message",
            "id": str(uuid.uuid4()),
            "content": [{"type": "tool_use", "id": tu_id, "name": tool_name, "input": tool_input}],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 10, "output_tokens": 5},
        }
        tu_frame = {
            "type": "assistant",
            "session_id": session,
            "message": tu_msg,
            "uuid": str(uuid.uuid4()),
            "parent_tool_use_id": None,
        }
        write_transcript(session, tu_frame)
        send(tu_frame)

        observed = "none"
        mode = spec.get("mode", "pre_tool_use")
        if mode == "pre_tool_use":
            cb_id = None
            for h in pre_tool_hooks:
                matcher = h.get("matcher")
                if not matcher or re.search(matcher, tool_name):
                    ids = h.get("hookCallbackIds") or []
                    if ids:
                        cb_id = ids[0]
                        break
            if cb_id is not None:
                req_id = f"pre-{uuid.uuid4().hex[:8]}"
                send({
                    "type": "control_request",
                    "request_id": req_id,
                    "request": {
                        "subtype": "hook_callback",
                        "callback_id": cb_id,
                        "input": {
                            "hook_event_name": "PreToolUse",
                            "tool_name": tool_name,
                            "tool_input": tool_input,
                            "tool_use_id": tu_id,
                            "cwd": os.getcwd(),
                        },
                    },
                })
                r = read_control_response(req_id)
                hso = r.get("hookSpecificOutput") or {}
                observed = hso.get("permissionDecision") or "passthrough"
        elif mode == "can_use_tool":
            req_id = f"cut-{uuid.uuid4().hex[:8]}"
            send({
                "type": "control_request",
                "request_id": req_id,
                "request": {
                    "subtype": "can_use_tool",
                    "tool_name": tool_name,
                    "input": tool_input,
                    "tool_use_id": tu_id,
                },
            })
            r = read_control_response(req_id)
            observed = r.get("behavior") or "unknown"

        # Never execute any command; emit synthetic tool_result + summary text + done result.
        tr_frame = {
            "type": "user",
            "session_id": session,
            "uuid": str(uuid.uuid4()),
            "parent_tool_use_id": None,
            "message": {
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": tu_id,
                    "content": json.dumps({"mode": mode, "observed": observed}),
                    "is_error": observed == "deny",
                }],
            },
        }
        write_transcript(session, tr_frame)
        send(tr_frame)

        summary_text = json.dumps({"mode": mode, "observed": observed})
        ans_msg = {
            "role": "assistant",
            "model": "claude-opus-4-6",
            "type": "message",
            "id": str(uuid.uuid4()),
            "content": [{"type": "text", "text": summary_text}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 10, "output_tokens": 5},
        }
        ans_frame = {
            "type": "assistant",
            "session_id": session,
            "message": ans_msg,
            "uuid": str(uuid.uuid4()),
            "parent_tool_use_id": None,
        }
        write_transcript(session, ans_frame)
        send({
            "type": "stream_event",
            "session_id": session,
            "uuid": str(uuid.uuid4()),
            "parent_tool_use_id": None,
            "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": summary_text}},
        })
        send(ans_frame)
        send({
            "type": "result",
            "subtype": "success",
            "session_id": session,
            "uuid": str(uuid.uuid4()),
            "is_error": False,
            "num_turns": 1,
            "total_cost_usd": 0.001,
            "modelUsage": model_usage(),
        })
