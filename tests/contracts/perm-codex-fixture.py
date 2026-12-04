#!/usr/bin/python3
"""Scripted Codex app-server for p8-permission-policy.mjs:
Records turn/start policy and exercises readonly command auto-accept,
unsafe command card, and fileChange auto-decline vs card."""
import json, sys, uuid, os
from pathlib import Path

thread = None
turn = None
pending_steps = []
decisions = {}
policy_seen = None
thread_policy = None

def emit(frame):
    print(json.dumps(frame), flush=True)

def notice(method, params):
    emit({"method": method, "params": dict(threadId=thread, **params)})

def done():
    notice("turn/completed", {"turn": {"id": turn, "status": "completed", "items": [], "error": None}})

def send_next():
    if not pending_steps:
        summary = {"policy": policy_seen, "decisions": decisions, "threadPolicy": thread_policy}
        notice("item/agentMessage/delta", {"delta": json.dumps(summary), "itemId": "summary", "turnId": turn})
        done()
        return
    step = pending_steps.pop(0)
    req_id = step["id"]
    if step["kind"] == "cmd":
        item = {"type": "commandExecution", "id": step["itemId"], "command": step["command"], "status": "inProgress"}
        if "commandActions" in step:
            item["commandActions"] = step["commandActions"]
        notice("item/started", {"item": item, "turnId": turn})
        req_params = {"threadId": thread, "turnId": turn, "itemId": step["itemId"], "command": step["command"]}
        if "commandActions" in step:
            req_params["commandActions"] = step["commandActions"]
        if "cwd" in step:
            req_params["cwd"] = step["cwd"]
        if "reason" in step:
            req_params["reason"] = step["reason"]
        emit({"id": req_id, "method": "item/commandExecution/requestApproval", "params": req_params})
    elif step["kind"] == "file":
        emit({"id": req_id, "method": "item/fileChange/requestApproval", "params": {"threadId": thread, "turnId": turn, "itemId": step["itemId"], "changes": [{"path": step["path"]}]}})

step_meta = {}

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    frame = json.loads(line)
    method = frame.get("method")
    p = frame.get("params", {})
    i = frame.get("id")
    if method is None:
        if i in step_meta:
            meta = step_meta.pop(i)
            dec = frame.get("result", {}).get("decision")
            decisions[meta["name"]] = dec
            if meta["kind"] == "cmd":
                status = "completed" if dec in ("accept", "approved") else "declined"
                item = {"type": "commandExecution", "id": meta["itemId"], "command": meta["command"], "status": status, "aggregatedOutput": "ok" if status == "completed" else ""}
                if "commandActions" in meta:
                    item["commandActions"] = meta["commandActions"]
                notice("item/completed", {"item": item, "turnId": turn})
            send_next()
        continue
    if i is None:
        continue
    def reply(result):
        emit({"id": i, "result": result})
    if method == "initialize":
        reply({"userAgent": "ppm-perm-codex", "platformFamily": "unix", "platformOs": "linux"})
    elif method in ("thread/start", "thread/resume"):
        thread = p.get("threadId", str(uuid.uuid4()))
        thread_policy = {"approvalPolicy": p.get("approvalPolicy"), "sandbox": p.get("sandbox")}
        reply({"thread": {"id": thread, "turns": [], "cwd": str(Path.cwd())}, "model": "fixture", "reasoningEffort": "low"})
    elif method == "turn/start":
        turn = str(uuid.uuid4())
        policy_seen = {
            "approvalPolicy": p.get("approvalPolicy"),
            "sandboxPolicy": p.get("sandboxPolicy"),
        }
        decisions = {}
        step_meta = {}
        text = "\n".join(part.get("text", "") for part in p.get("input", []))
        spec = {"steps": []}
        for ln in text.split("\n"):  # not splitlines(): it also breaks at U+0085, U+2028 and U+2029
            if ln.startswith("PERM_CODEX: "):
                spec = json.loads(ln[len("PERM_CODEX: "):])
                break
        pending_steps = []
        for idx, s in enumerate(spec.get("steps", [])):
            req_id = f"perm-{idx}-{uuid.uuid4().hex[:6]}"
            item = dict(s, id=req_id)
            step_meta[req_id] = item
            pending_steps.append(item)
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
