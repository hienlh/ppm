#!/usr/bin/python3
"""Fake Codex app-server for paired p8-shared-context contract tests.
Captures exact turn/start & turn/steer text input per thread to
/scratch/sc-capture-<thread>.jsonl and supports SC_COMPACT (thread/compacted)
and SC_ERROR (error notification + failed turn/completed)."""
import json
import os
import pathlib
import sys
import uuid

home = pathlib.Path(os.environ.get("CODEX_HOME", "/scratch/codex"))
assert str(home).startswith("/scratch/")
pid = os.getpid()
thread = None
turn_seq = 0


def emit(frame):
    print(json.dumps(frame), flush=True)


def notice(method, params):
    emit({"method": method, "params": dict(threadId=thread, **params)})


for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    if "id" not in req:
        continue
    req_id = req["id"]
    method = req.get("method")
    p = req.get("params") or {}

    def reply(result):
        emit({"id": req_id, "result": result})

    if method == "initialize":
        reply({"userAgent": "ppm-sc-codex", "platformFamily": "unix", "platformOs": "linux"})
    elif method in ("thread/start", "thread/resume"):
        thread = p.get("threadId") or str(uuid.uuid4())
        cwd = p.get("cwd") or os.getcwd()
        folder = home / "sessions/2026/01/01"
        folder.mkdir(parents=True, exist_ok=True)
        rollout = folder / f"rollout-2026-01-01T00-00-00-{uuid.UUID(thread)}.jsonl"
        if not rollout.is_file():
            rollout.write_text(
                json.dumps({
                    "type": "session_meta",
                    "timestamp": "2026-01-01T00:00:00Z",
                    "payload": {"id": thread, "cwd": cwd, "timestamp": "2026-01-01T00:00:00Z"},
                }) + "\n",
                encoding="utf-8",
            )
        reply({"thread": {"id": thread, "turns": [], "cwd": cwd, "path": str(rollout)}, "model": "fixture", "reasoningEffort": "low"})
    elif method == "turn/start":
        turn_seq += 1
        turn = str(uuid.uuid4())
        text = "\n".join(part.get("text", "") for part in p.get("input", []) if isinstance(part, dict))
        capture_path = pathlib.Path(f"/scratch/sc-capture-{thread}.jsonl")
        with capture_path.open("a", encoding="utf-8") as f:
            f.write(json.dumps({
                "pid": pid,
                "seq": turn_seq,
                "provider": "codex",
                "sessionId": thread,
                "content": text,
            }, ensure_ascii=False) + "\n")

        reply({"turn": {"id": turn, "status": "inProgress", "items": []}})
        notice("turn/started", {"turn": {"id": turn, "status": "inProgress", "items": []}})

        if "SC_ERROR" in text:
            err = {"message": "fixture synthetic codex error"}
            notice("error", {"turnId": turn, "willRetry": False, "error": err})
            notice("turn/completed", {"turn": {"id": turn, "status": "failed", "error": err, "items": []}})
            continue

        if "SC_COMPACT" in text:
            notice("thread/compacted", {"turnId": turn})

        out = f"ok:{pid}:{turn_seq}"
        notice("item/agentMessage/delta", {"delta": out, "itemId": "answer", "turnId": turn})
        notice("turn/completed", {"turn": {"id": turn, "status": "completed", "items": [], "error": None}})
    elif method == "turn/interrupt":
        reply({})
    elif method == "account/rateLimits/read":
        reply({"rateLimits": {"primary": {"usedPercent": 10, "windowDurationMins": 300, "resetsAt": 1700000000}}})
    elif method == "skills/list":
        reply({"data": []})
    elif method == "account/read":
        reply({"account": {"type": "apiKey"}, "requiresOpenaiAuth": False})
    else:
        reply({})
