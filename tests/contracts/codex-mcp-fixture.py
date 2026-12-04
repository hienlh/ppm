#!/usr/bin/python3
"""Scripted Codex app-server for p15-codex-mcp.mjs: answers config/read from $CODEX_HOME/mcp-config.json
(`{"config": ...}` or `{"error": "..."}`), records which prompt keys thread/start or thread/resume set, then
asks the turn's MCP approvals (`mcpServer/elicitation/request`, `item/tool/requestUserInput`) one after
another and reports every answer it got in a final agent message."""
import json, os, sys, uuid
from pathlib import Path

CONFIG = Path(os.environ.get("CODEX_HOME", ".")) / "mcp-config.json"
thread = None
turn = None
pending = []
meta = {}
answers = {}
config_reads = 0
prompt_keys = None

def emit(frame):
    print(json.dumps(frame), flush=True)

def notice(method, params):
    emit({"method": method, "params": dict(threadId=thread, **params)})

def send_next():
    if not pending:
        summary = {"answers": answers, "configReads": config_reads, "promptKeys": prompt_keys}
        notice("item/agentMessage/delta", {"delta": json.dumps(summary), "itemId": "summary", "turnId": turn})
        notice("turn/completed", {"turn": {"id": turn, "status": "completed", "items": [], "error": None}})
        return
    step = pending.pop(0)
    method = "mcpServer/elicitation/request" if step["kind"] == "elicit" else "item/tool/requestUserInput"
    emit({"id": step["id"], "method": method, "params": dict(threadId=thread, turnId=turn, **step["params"])})

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    frame = json.loads(line)
    method = frame.get("method")
    p = frame.get("params", {})
    i = frame.get("id")
    if method is None:
        if i in meta:
            step = meta.pop(i)
            # An error answer is recorded only as one: the two servers word their refusals differently.
            answers[step["name"]] = {"error": True} if "error" in frame else frame.get("result")
            send_next()
        continue
    if i is None:
        continue
    def reply(result):
        emit({"id": i, "result": result})
    if method == "initialize":
        reply({"userAgent": "ppm-codex-mcp", "platformFamily": "unix", "platformOs": "linux"})
    elif method == "config/read":
        config_reads += 1
        spec = json.loads(CONFIG.read_text()) if CONFIG.exists() else {"config": {}}
        if "error" in spec:
            emit({"id": i, "error": {"code": -32603, "message": spec["error"]}})
        else:
            reply({"config": spec["config"]})
    elif method in ("thread/start", "thread/resume"):
        thread = p.get("threadId", str(uuid.uuid4()))
        config = p.get("config") or {}
        prompt_keys = {k: v for k, v in sorted(config.items()) if k.endswith(".default_tools_approval_mode")}
        reply({"thread": {"id": thread, "turns": [], "cwd": str(Path.cwd())}, "model": "fixture", "reasoningEffort": "low"})
    elif method == "turn/start":
        turn = str(uuid.uuid4())
        answers = {}
        meta = {}
        text = "\n".join(part.get("text", "") for part in p.get("input", []))
        spec = {"steps": []}
        for ln in text.splitlines():
            if ln.startswith("CODEX_MCP: "):
                spec = json.loads(ln[len("CODEX_MCP: "):])
                break
        pending = []
        for idx, s in enumerate(spec.get("steps", [])):
            item = dict(s, id=f"mcp-{idx}-{uuid.uuid4().hex[:6]}")
            meta[item["id"]] = item
            pending.append(item)
        reply({"turn": {"id": turn, "status": "inProgress", "items": []}})
        notice("turn/started", {"turn": {"id": turn, "status": "inProgress", "items": []}})
        send_next()
    elif method == "turn/interrupt":
        reply({})
        notice("turn/completed", {"turn": {"id": turn, "status": "interrupted", "items": []}})
    elif method == "account/rateLimits/read":
        reply({"rateLimits": {"primary": {"usedPercent": 10, "windowDurationMins": 300, "resetsAt": 1700000000}}})
    elif method == "skills/list":
        reply({"data": []})
    elif method == "account/read":
        reply({"account": None, "requiresOpenaiAuth": False})
    else:
        reply({})
