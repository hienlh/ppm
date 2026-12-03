#!/usr/bin/python3
"""Fixture claude CLI for paired p8-voice-parity contract tests (Haiku one-shot + chat turns)."""
import json
import os
import pathlib
import sys
import uuid

assert os.environ["HOME"] == "/scratch/home"

if sys.argv[1:3] == ["auth", "status"]:
    tok = os.environ.get("ANTHROPIC_API_KEY", "")
    print(json.dumps({
        "loggedIn": bool(tok),
        "authMethod": "api_key",
        "email": "voice-parity@example.invalid",
    }), flush=True)
    sys.exit(0)

args = sys.argv[1:]
one_shot = "--no-session-persistence" in args
session = next((args[args.index(k) + 1] for k in ("--session-id", "--resume") if k in args), str(uuid.uuid4()))
inited = False

def send(frame):
    print(json.dumps(frame), flush=True)

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    frame = json.loads(line)
    if frame.get("type") == "control_request":
        send({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": frame["request_id"],
                "response": {"commands": [], "models": [], "agents": [], "account": {}},
            },
        })
    elif frame.get("type") == "user":
        content = frame.get("message", {}).get("content", "")
        text_in = content if isinstance(content, str) else "\n".join(
            b.get("text", "") for b in content if isinstance(b, dict) and b.get("type") == "text"
        )
        sid = frame.get("session_id") or session
        if one_shot:
            if "Transcript as recognised" in text_in:
                if "gateway" in text_in and "ZephyrGate" in text_in:
                    reply = json.dumps({"pairs": [{"from": "gateway", "to": "ZephyrGate"}]})
                elif "BXQ" in text_in and "VortexApi" in text_in:
                    reply = json.dumps({"pairs": [{"from": "BXQ", "to": "VortexApi"}]})
                else:
                    reply = json.dumps({"pairs": []})
            elif "please check the hồ nô router in our gateway service now" in text_in:
                reply = json.dumps({"text": "Please check the Hono router in our gateway service now."})
            else:
                reply = json.dumps({"text": "Cleaned fallback."})
            send({
                "type": "assistant",
                "session_id": sid,
                "uuid": str(uuid.uuid4()),
                "parent_tool_use_id": None,
                "message": {
                    "role": "assistant",
                    "model": "claude-haiku-4-5",
                    "type": "message",
                    "id": str(uuid.uuid4()),
                    "content": [{"type": "text", "text": reply}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 10, "output_tokens": 10},
                },
            })
            send({
                "type": "result",
                "subtype": "success",
                "session_id": sid,
                "uuid": str(uuid.uuid4()),
                "is_error": False,
                "duration_ms": 1,
                "duration_api_ms": 1,
                "num_turns": 1,
                "result": reply,
                "total_cost_usd": 0,
                "usage": {"input_tokens": 10, "output_tokens": 10},
                "modelUsage": {},
                "permission_denials": [],
            })
            break

        # Normal chat turn: record exact prompt received by Claude for contract assertions.
        with pathlib.Path("/scratch/voice-prompts.jsonl").open("a", encoding="utf-8") as logf:
            logf.write(json.dumps({"cwd": os.getcwd(), "session": sid, "content": text_in}, ensure_ascii=False) + "\n")

        if not inited:
            inited = True
            send({
                "type": "system",
                "subtype": "init",
                "session_id": sid,
                "uuid": str(uuid.uuid4()),
                "cwd": os.getcwd(),
                "tools": [],
                "mcp_servers": [],
                "model": "fixture",
                "permissionMode": "default",
                "apiKeySource": "none",
            })

        if "LEARN_CHAT_FLORB_DUP" in text_in:
            reply_text = "Hiểu là: florb → FlorbSync; florbprobe → FlorbProbe\n\nStill checking FlorbSync."
        elif "LEARN_CHAT_FLORB" in text_in:
            reply_text = "Hiểu là: florb → FlorbSync; sk-123456789012345678901234 → SecretKey; routes → route; ghost → GhostTerm; florb2 → alreadyWord\n\nGot it, checking FlorbSync now."
        elif "LEARN_CHAT_OFF_TEST" in text_in:
            reply_text = "Understood as: zork → ZorkBus\n\nChecking ZorkBus."
        else:
            reply_text = "Voice parity ack."
        msg_obj = {
            "role": "assistant",
            "model": "fixture",
            "type": "message",
            "id": str(uuid.uuid4()),
            "content": [{"type": "text", "text": reply_text}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 1, "output_tokens": 1},
        }
        answer = {
            "type": "assistant",
            "session_id": sid,
            "message": msg_obj,
            "uuid": str(uuid.uuid4()),
            "parent_tool_use_id": None,
        }
        base = pathlib.Path(os.environ.get("CLAUDE_CONFIG_DIR", "/scratch/home/.claude"))
        assert str(base).startswith("/scratch/")
        slug = "".join(c if c.isalnum() else "-" for c in os.getcwd())
        try:
            target = base / "projects" / slug / (str(uuid.UUID(sid)) + ".jsonl")
            target.parent.mkdir(parents=True, exist_ok=True)
            with target.open("a", encoding="utf-8") as transcript:
                transcript.write(json.dumps(answer) + "\n")
        except Exception:
            pass

        mid = max(1, len(reply_text) // 2)
        for chunk in (reply_text[:mid], reply_text[mid:]):
            if chunk:
                send({
                    "type": "stream_event",
                    "session_id": sid,
                    "uuid": str(uuid.uuid4()),
                    "parent_tool_use_id": None,
                    "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": chunk}},
                })
        send(answer)
        send({
            "type": "result",
            "subtype": "success",
            "session_id": sid,
            "uuid": str(uuid.uuid4()),
            "is_error": False,
            "duration_ms": 1,
            "duration_api_ms": 1,
            "num_turns": 1,
            "result": reply_text,
            "total_cost_usd": 0,
            "usage": msg_obj["usage"],
            "modelUsage": {},
            "permission_denials": [],
        })
