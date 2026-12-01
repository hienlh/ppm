#!/usr/bin/python3
import json
import os
import pathlib
import sys
import time
import uuid

assert os.environ["HOME"] == "/scratch/home"
args = sys.argv[1:]

if args[:2] == ["auth", "status"]:
    tok = os.environ.get("ANTHROPIC_API_KEY", "")
    print(json.dumps({
        "loggedIn": bool(tok),
        "authMethod": "api_key",
        "email": "claude-fixture@example.invalid",
    }), flush=True)
    sys.exit(0)

is_resume = "--resume" in args
session = next((args[args.index(k) + 1] for k in ("--session-id", "--resume") if k in args), str(uuid.uuid4()))

def account_label():
    tok = os.environ.get("ANTHROPIC_API_KEY") or os.environ.get("CLAUDE_CODE_OAUTH_TOKEN") or ""
    return {
        "fixture-jira-claude": "managed-claude",
    }.get(tok, "ambient")

def send(frame):
    print(json.dumps(frame), flush=True)

def append_transcript(sid, user_text, assistant_text):
    try:
        base = pathlib.Path(os.environ.get("CLAUDE_CONFIG_DIR", "/scratch/home/.claude"))
        cwd = os.path.realpath(os.getcwd())
        slug = "".join(c if c.isalnum() else "-" for c in cwd)
        target = base / "projects" / slug / (str(uuid.UUID(sid)) + ".jsonl")
        target.parent.mkdir(parents=True, exist_ok=True)
        u_uuid = str(uuid.uuid4())
        a_uuid = str(uuid.uuid4())
        ts = "2026-06-01T12:00:00.000Z"
        u_rec = {
            "type": "user",
            "sessionId": sid,
            "uuid": u_uuid,
            "parentUuid": None,
            "timestamp": ts,
            "cwd": cwd,
            "message": {"role": "user", "content": user_text},
        }
        a_rec = {
            "type": "assistant",
            "sessionId": sid,
            "uuid": a_uuid,
            "parentUuid": u_uuid,
            "timestamp": ts,
            "cwd": cwd,
            "message": {
                "role": "assistant",
                "model": "claude-sonnet-4-6",
                "type": "message",
                "id": str(uuid.uuid4()),
                "content": [{"type": "text", "text": assistant_text}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 5, "output_tokens": 3},
            },
        }
        with target.open("a") as f:
            f.write(json.dumps(u_rec) + "\n")
            f.write(json.dumps(a_rec) + "\n")
    except Exception:
        pass

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    frame = json.loads(line)
    if frame.get("type") == "control_request":
        req = frame.get("request") or {}
        if req.get("subtype") == "interrupt":
            send({
                "type": "control_response",
                "response": {"subtype": "success", "request_id": frame["request_id"], "response": {}},
            })
            break
        send({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": frame["request_id"],
                "response": {"commands": [], "models": [], "agents": [], "account": {}},
            },
        })
    elif frame.get("type") == "user":
        session = frame.get("session_id") or session
        content = frame.get("message", {}).get("content", "")
        user_text = content if isinstance(content, str) else json.dumps(content)
        send({
            "type": "system",
            "subtype": "init",
            "session_id": session,
            "mcp_servers": [],
        })
        if "slow-cancel" in user_text:
            for idx in range(20):
                send({
                    "type": "stream_event",
                    "session_id": session,
                    "uuid": str(uuid.uuid4()),
                    "parent_tool_use_id": None,
                    "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": f"working-{idx}"}},
                })
                time.sleep(0.1)
            break

        label = account_label()
        verb = "claude-resume" if is_resume else "claude-debug"
        text = f"{verb}:{label}"
        append_transcript(session, user_text, text)
        send({
            "type": "stream_event",
            "session_id": session,
            "uuid": str(uuid.uuid4()),
            "parent_tool_use_id": None,
            "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}},
        })
        message = {
            "role": "assistant",
            "model": "claude-sonnet-4-6",
            "type": "message",
            "id": str(uuid.uuid4()),
            "content": [{"type": "text", "text": text}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 5, "output_tokens": 3},
        }
        send({
            "type": "assistant",
            "session_id": session,
            "message": message,
            "uuid": str(uuid.uuid4()),
            "parent_tool_use_id": None,
        })
        send({
            "type": "result",
            "subtype": "success",
            "session_id": session,
            "uuid": str(uuid.uuid4()),
            "is_error": False,
            "duration_ms": 1,
            "duration_api_ms": 1,
            "num_turns": 1,
            "result": text,
            "total_cost_usd": 0,
            "usage": message["usage"],
            "modelUsage": {},
            "permission_denials": [],
        })
        break
