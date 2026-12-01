#!/usr/bin/python3
"""Deterministic Claude stream-json fixture for paired TS==Rust background-task restart tests."""
import json
import os
import pathlib
import sys
import time
import uuid

assert os.environ["HOME"] == "/scratch/home"
args = sys.argv[1:]
session = next((args[args.index(k) + 1] for k in ("--session-id", "--resume") if k in args), str(uuid.uuid4()))
has_disallowed = any(
    a in ("--disallowedTools", "--disallowed-tools")
    or a.startswith("--disallowedTools=")
    or a.startswith("--disallowed-tools=")
    for a in args
)

def send(frame):
    print(json.dumps(frame), flush=True)

def wait_file(path, timeout_s=20.0):
    deadline = time.time() + timeout_s
    p = pathlib.Path(path)
    while time.time() < deadline:
        if p.exists():
            return
        time.sleep(0.02)
    raise TimeoutError(f"fixture timed out waiting for {path}")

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
    assert str(base).startswith("/scratch/")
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

init_sent = False
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    frame = json.loads(line)
    if frame.get("type") == "control_request":
        req = frame.get("request") or {}
        resp = {"commands": [], "models": [], "agents": [], "account": {}} if req.get("subtype") == "initialize" else {}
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
        if "TASK_PATCH_MID:" in text:
            tag = text.split("TASK_PATCH_MID:", 1)[1].strip().split()[0]
            send({"type": "system", "subtype": "task_started", "task_id": f"task-{tag}", "session_id": session})
            pathlib.Path(f"/scratch/{tag}-started").touch()
            wait_file(f"/scratch/{tag}-finish")
            # Terminal update carried ONLY in patch.status, with no subsequent task_notification.
            send({"type": "system", "subtype": "task_updated", "task_id": f"task-{tag}", "patch": {"status": "completed"}, "session_id": session})
            emit_reply(session, f"patched-done disallowed={'yes' if has_disallowed else 'no'}")
        elif "TASK_NONTERM_POST_DONE:" in text:
            tag = text.split("TASK_NONTERM_POST_DONE:", 1)[1].strip().split()[0]
            send({"type": "system", "subtype": "task_started", "task_id": f"task-{tag}", "session_id": session})
            emit_reply(session, f"first-done disallowed={'yes' if has_disallowed else 'no'}")
            wait_file(f"/scratch/{tag}-send-nonterm")
            # Non-terminal task_notification must keep the task tracked (no premature restart, no subagent_status).
            send({"type": "system", "subtype": "task_notification", "task_id": f"task-{tag}", "tool_use_id": f"toolu_{tag}", "status": "running", "session_id": session})
            pathlib.Path(f"/scratch/{tag}-nonterm-sent").touch()
            wait_file(f"/scratch/{tag}-complete-patch")
            # Now complete via patched task_updated (no later notification) and emit follow-up result.
            send({"type": "system", "subtype": "task_updated", "task_id": f"task-{tag}", "patch": {"status": "completed"}, "session_id": session})
            emit_reply(session, f"followup-done disallowed={'yes' if has_disallowed else 'no'}")
        else:
            emit_reply(session, f"pong disallowed={'yes' if has_disallowed else 'no'}")
