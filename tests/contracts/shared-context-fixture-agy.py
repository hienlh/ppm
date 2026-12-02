#!/usr/bin/python3
"""Fake agy ACP peer for paired p8-shared-context contract tests.
Captures _meta.antigravity.systemPrompt.append on session/new and exact text
blocks on every session/prompt into /scratch/sc-capture-<sid>.jsonl."""
import json
import os
import pathlib
import sys
import uuid

assert os.environ["HOME"].startswith("/scratch/")
argv = sys.argv[1:]
pid = os.getpid()

if not (argv and argv[0] == "acp"):
    sys.exit("unexpected agy fixture args: " + repr(argv))

MODELS = {
    "currentModelId": "gemini-4-neon-high",
    "availableModels": [{"modelId": "gemini-4-neon-high", "name": "Gemini 4 Neon (High)"}],
}
COMMANDS = [{"name": "compact", "description": "Compact conversation"}]


def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def notify_update(sid, update):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": update}})


def record(sid, payload):
    path = pathlib.Path(f"/scratch/sc-capture-{sid}.jsonl")
    with path.open("a", encoding="utf-8") as f:
        f.write(json.dumps({"pid": pid, "provider": "antigravity", "sessionId": sid, **payload}, ensure_ascii=False) + "\n")


state_sid = None
seq = 0

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    rpc_id = msg.get("id")
    method = msg.get("method")
    params = msg.get("params") or {}
    if rpc_id is None:
        continue

    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {},
                "agentInfo": {"name": "sc-fixture-agy", "version": "1.0.0"},
            },
        })
    elif method == "session/new":
        sid = str(uuid.uuid4())
        state_sid = sid
        append = (((params.get("_meta") or {}).get("antigravity") or {}).get("systemPrompt") or {}).get("append")
        record(sid, {"kind": "session/new", "systemPromptAppend": append})
        notify_update(sid, {"sessionUpdate": "available_commands_update", "availableCommands": COMMANDS})
        send({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": {"sessionId": sid, "models": MODELS, "modes": {"currentModeId": "default"}},
        })
    elif method == "session/load":
        sid = params["sessionId"]
        state_sid = sid
        record(sid, {"kind": "session/load"})
        notify_update(sid, {"sessionUpdate": "available_commands_update", "availableCommands": COMMANDS})
        send({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": {"sessionId": sid, "models": MODELS, "modes": {"currentModeId": "default"}},
        })
    elif method in ("session/set_model", "session/set_mode"):
        send({"jsonrpc": "2.0", "id": rpc_id, "result": {}})
    elif method == "session/prompt":
        seq += 1
        sid = params.get("sessionId") or state_sid
        blocks = params.get("prompt") or []
        text = "\n".join(b.get("text", "") for b in blocks if isinstance(b, dict) and b.get("type") == "text")
        record(sid, {"kind": "session/prompt", "seq": seq, "content": text})
        notify_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"agy-ok:{pid}:{seq}"}})
        send({"jsonrpc": "2.0", "id": rpc_id, "result": {"stopReason": "end_turn"}})
    else:
        send({"jsonrpc": "2.0", "id": rpc_id, "result": {}})
