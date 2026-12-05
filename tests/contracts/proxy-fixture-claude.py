#!/usr/bin/python3
import json
import os
import pathlib
import sys
import time
import uuid

assert os.environ["HOME"] == "/scratch/home"
args = sys.argv[1:]
if args == ["auth", "status"]:
    key = os.environ.get("ANTHROPIC_API_KEY", "")
    emails = {
        "sk-ant-api03-synthetic-valid": "valid-api@example.invalid",
        "sk-ant-api03-synthetic-rate-limit": "rl-api@example.invalid",
        "sk-ant-api03-synthetic-bad-auth": "badauth-api@example.invalid",
    }
    if key in emails:
        print(json.dumps({"loggedIn": True, "email": emails[key], "authMethod": "api_key"}))
    else:
        print(json.dumps({"loggedIn": False}))
    sys.exit(0)
session = next((args[args.index(k) + 1] for k in ("--session-id", "--resume") if k in args), str(uuid.uuid4()))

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
        session = frame.get("session_id") or session
        prompt_str = json.dumps(frame.get("message", {}).get("content", ""))
        if "big-stderr" in prompt_str:
            # Exceed Linux's 64 KiB pipe buffer before emitting any stdout frame.
            sys.stderr.write("E" * (200 * 1024) + "\n")
            sys.stderr.flush()
        if "stream-slow" in prompt_str:
            send({
                "type": "stream_event",
                "session_id": session,
                "uuid": str(uuid.uuid4()),
                "parent_tool_use_id": None,
                "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "agent-part1-"}},
            })
            time.sleep(0.25)
            send({
                "type": "stream_event",
                "session_id": session,
                "uuid": str(uuid.uuid4()),
                "parent_tool_use_id": None,
                "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "agent-part2"}},
            })
            text = "agent-part1-agent-part2"
        else:
            text = "proxy-agent-ok"
            if "which-credential" in prompt_str:
                # Where the account's credential reached the CLI: an API key belongs in ANTHROPIC_API_KEY, an OAuth
                # token in CLAUDE_CODE_OAUTH_TOKEN (TS `buildSdkEnv`); anything else is a CLI that cannot sign in.
                api_key = os.environ.get("ANTHROPIC_API_KEY", "")
                oauth = os.environ.get("CLAUDE_CODE_OAUTH_TOKEN", "")
                if api_key.startswith("sk-ant-api") and not oauth:
                    text = "credential: api_key"
                elif oauth.startswith("sk-ant-oat") and not api_key:
                    text = "credential: oauth"
                else:
                    text = "credential: wrong"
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
        answer = {
            "type": "assistant",
            "session_id": session,
            "message": message,
            "uuid": str(uuid.uuid4()),
            "parent_tool_use_id": None,
        }
        try:
            base = pathlib.Path(os.environ.get("CLAUDE_CONFIG_DIR", "/scratch/home/.claude"))
            slug = "".join(c if c.isalnum() else "-" for c in os.getcwd())
            target = base / "projects" / slug / (str(uuid.UUID(session)) + ".jsonl")
            target.parent.mkdir(parents=True, exist_ok=True)
            with target.open("a") as transcript:
                transcript.write(json.dumps(answer) + "\n")
        except Exception:
            pass

        send(answer)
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
        if "--input-format" in args and "-p" in args:
            # One-shot print mode finishes after a single turn.
            pass
