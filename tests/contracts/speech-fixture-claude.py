#!/usr/bin/python3
"""Fixture claude CLI for paired p10-speech Haiku cleanup & edit learning."""
import json
import os
import sys
import uuid

assert os.environ["HOME"] == "/scratch/home"

if sys.argv[1:3] == ["auth", "status"]:
    tok = os.environ.get("ANTHROPIC_API_KEY", "")
    print(json.dumps({
        "loggedIn": bool(tok),
        "authMethod": "api_key",
        "email": "speech-fixture@example.invalid",
    }), flush=True)
    sys.exit(0)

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
        text_in = content if isinstance(content, str) else json.dumps(content, ensure_ascii=False)
        tok = os.environ.get("ANTHROPIC_API_KEY") or ""
        managed_tag = " [managed]" if tok == "fixture-speech-claude" else ""
        if "Transcript as recognised" in text_in:
            if "hồ nô" in text_in and "Hono" in text_in:
                reply = json.dumps({"pairs": [{"from": "hồ nô", "to": "Hono"}]})
            else:
                reply = json.dumps({"pairs": []})
        elif "short raw line" in text_in:
            reply = json.dumps({"text": "here is a completely unrelated essay with many brand new invented words that the speaker never said"})
        elif "deploy BPMX now" in text_in:
            reply = json.dumps({"text": "deploy PPMX now"})
        elif "BPMY" in text_in:
            reply = json.dumps({"text": "token sk-123456789012345678901234 PPMY"})
        elif "fix hồ nô router" in text_in:
            ctx_tag = " [ctx:ZephyrGateway]" if ("The last messages of the chat, oldest first" in text_in and "ZephyrGateway" in text_in) else ""
            doc_tag = " [doc:NimbusQueue]" if ("The project's CLAUDE.md headings and terms" in text_in and "NimbusQueue" in text_in) else ""
            reply = json.dumps({"text": f"Fix Hono router{managed_tag}{ctx_tag}{doc_tag}."})
        else:
            reply = json.dumps({"text": "Cleaned fallback."})

        sid = frame.get("session_id") or str(uuid.uuid4())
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
