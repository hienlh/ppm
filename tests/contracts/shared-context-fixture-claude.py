#!/usr/bin/python3
"""Fake Claude CLI for paired p8-shared-context contract tests.
Captures exact model input per session to /scratch/sc-capture-<session>.jsonl,
tracks process PID so tests verify warm-stream reuse, and supports synthetic
SC_COMPACT (compact_boundary) and SC_ERROR (error_during_execution) triggers."""
import json
import os
import pathlib
import sys
import uuid

assert os.environ["HOME"] == "/scratch/home"

if sys.argv[1:3] == ["auth", "status"]:
    print(json.dumps({
        "loggedIn": True,
        "authMethod": "api_key",
        "email": "sc-fixture@example.invalid",
    }), flush=True)
    sys.exit(0)

args = sys.argv[1:]
session = next(
    (args[args.index(k) + 1] for k in ("--session-id", "--resume") if k in args),
    str(uuid.uuid4()),
)
pid = os.getpid()
turn_seq = 0
last_uuid = None


def send(frame):
    print(json.dumps(frame), flush=True)


def write_transcript(sid, user_text, assistant_text):
    global last_uuid
    base = pathlib.Path(os.environ.get("CLAUDE_CONFIG_DIR", "/scratch/home/.claude"))
    assert str(base).startswith("/scratch/")
    slug = "".join(c if c.isalnum() else "-" for c in os.getcwd())
    try:
        file_sid = str(uuid.UUID(sid))
    except Exception:
        file_sid = sid
    target = base / "projects" / slug / f"{file_sid}.jsonl"
    target.parent.mkdir(parents=True, exist_ok=True)
    u_uuid = str(uuid.uuid4())
    a_uuid = str(uuid.uuid4())
    u_rec = {
        "type": "user",
        "sessionId": sid,
        "uuid": u_uuid,
        "parentUuid": last_uuid,
        "timestamp": "2026-12-01T08:00:00.000Z",
        "message": {"role": "user", "content": user_text},
    }
    a_rec = {
        "type": "assistant",
        "sessionId": sid,
        "uuid": a_uuid,
        "parentUuid": u_uuid,
        "timestamp": "2026-12-01T08:00:01.000Z",
        "message": {
            "role": "assistant",
            "model": "fixture",
            "type": "message",
            "id": str(uuid.uuid4()),
            "content": [{"type": "text", "text": assistant_text}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 1, "output_tokens": 1},
        },
    }
    last_uuid = a_uuid
    with target.open("a", encoding="utf-8") as f:
        f.write(json.dumps(u_rec, ensure_ascii=False) + "\n")
        f.write(json.dumps(a_rec, ensure_ascii=False) + "\n")


for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    frame = json.loads(line)
    ftype = frame.get("type")
    if ftype == "control_request":
        send({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": frame["request_id"],
                "response": {"commands": [], "models": [], "agents": [], "account": {}},
            },
        })
    elif ftype == "user":
        turn_seq += 1
        session = frame.get("session_id") or session
        content = frame["message"]["content"]
        if isinstance(content, str):
            typed = content
        else:
            typed = "\n".join(b.get("text", "") for b in content if isinstance(b, dict) and b.get("type") == "text")

        capture_path = pathlib.Path(f"/scratch/sc-capture-{session}.jsonl")
        with capture_path.open("a", encoding="utf-8") as f:
            f.write(json.dumps({
                "pid": pid,
                "seq": turn_seq,
                "provider": "claude",
                "sessionId": session,
                "cwd": os.getcwd(),
                "content": typed,
            }, ensure_ascii=False) + "\n")

        send({
            "type": "system",
            "subtype": "init",
            "session_id": session,
            "uuid": str(uuid.uuid4()),
            "cwd": os.getcwd(),
            "tools": [],
            "mcp_servers": [],
            "model": "fixture",
            "permissionMode": "default",
            "apiKeySource": "none",
        })

        if "SC_ERROR" in typed:
            write_transcript(session, typed, "error")
            send({
                "type": "result",
                "subtype": "error_during_execution",
                "session_id": session,
                "uuid": str(uuid.uuid4()),
                "is_error": True,
                "num_turns": 1,
                "errors": ["fixture synthetic error"],
            })
            continue

        if "SC_COMPACT" in typed:
            send({
                "type": "system",
                "subtype": "status",
                "status": "compacting",
                "session_id": session,
            })
            send({
                "type": "system",
                "subtype": "compact_boundary",
                "session_id": session,
                "compact_metadata": {"trigger": "auto", "pre_tokens": 1000},
            })

        reply = f"ok:{pid}:{turn_seq}"
        write_transcript(session, typed, reply)
        message = {
            "role": "assistant",
            "model": "fixture",
            "type": "message",
            "id": str(uuid.uuid4()),
            "content": [{"type": "text", "text": reply}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 1, "output_tokens": 1},
        }
        send({
            "type": "stream_event",
            "session_id": session,
            "uuid": str(uuid.uuid4()),
            "parent_tool_use_id": None,
            "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": reply}},
        })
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
            "result": reply,
            "total_cost_usd": 0,
            "usage": message["usage"],
            "modelUsage": {},
            "permission_denials": [],
        })
