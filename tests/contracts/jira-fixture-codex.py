#!/usr/bin/python3
import json
import os
import pathlib
import sys
import threading
import time
import uuid

home = pathlib.Path(os.environ.get("CODEX_HOME", "/scratch/home"))
assert str(home).startswith("/scratch/")
auth = home / "auth.json"
lock = threading.Lock()

def send(frame):
    with lock:
        print(json.dumps(frame), flush=True)

def account_label():
    if auth.is_file():
        key = json.loads(auth.read_text()).get("fixture", "")
        return {
            "fixture-jira-codex": "managed-codex",
        }.get(key, "ambient")
    return "ambient"

thread = str(uuid.uuid4())
rollout_path = None
resumed = False

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request.get("method")
    params = request.get("params") or {}
    result = {}

    if method == "initialize":
        result = {"userAgent": "codex-jira-fixture/1.0"}
    elif method in ("thread/start", "thread/resume"):
        # Optional pause flag so a test can cancel a Codex debug turn BEFORE threadId migrates
        # (keeping the initial sessionId in TS's sessions Map for deterministic resume testing).
        pause_flag = pathlib.Path("/scratch/codex-pause-start")
        if method == "thread/start" and pause_flag.exists():
            with pathlib.Path("/scratch/codex-start-paused").open("a") as pf:
                pf.write("paused\n")
            for _ in range(300):
                if not pause_flag.exists():
                    break
                time.sleep(0.02)
            if pathlib.Path("/scratch/codex-abort-start").exists():
                send({"id": request["id"], "error": {"code": -32000, "message": "aborted during start"}})
                break
        resumed = (method == "thread/resume")
        thread = params.get("threadId") or str(uuid.uuid4())
        cwd = os.path.realpath(params.get("cwd") or os.getcwd())
        folder = home / "sessions/2026/06/01"
        folder.mkdir(parents=True, exist_ok=True)
        rollout_path = folder / ("rollout-2026-06-01T12-00-00-" + str(uuid.UUID(thread)) + ".jsonl")
        if not rollout_path.is_file():
            rollout_path.write_text(json.dumps({
                "type": "session_meta",
                "timestamp": "2026-06-01T12:00:00Z",
                "payload": {"id": thread, "cwd": cwd, "timestamp": "2026-06-01T12:00:00Z"},
            }) + "\n")
        result = {"thread": {"id": thread, "turns": [], "cwd": cwd, "path": str(rollout_path)}, "model": "codex-fixture", "reasoningEffort": "low"}
    elif method == "turn/start":
        turn = str(uuid.uuid4())
        label = account_label()
        inputs = params.get("input") or []
        prompt = "\n".join(item.get("text", "") for item in inputs if item.get("type") == "text")
        send({"id": request["id"], "result": {"turn": {"id": turn, "status": "inProgress", "items": []}}})
        send({"method": "turn/started", "params": {"threadId": thread, "turn": {"id": turn, "status": "inProgress", "items": []}}})

        verb = "codex-resume" if resumed else "codex-debug"
        text = f"{verb}:{label}"
        if rollout_path is not None:
            with rollout_path.open("a") as f:
                f.write(json.dumps({"type": "event_msg", "timestamp": "2026-06-01T12:00:01Z", "payload": {"type": "task_started", "turn_id": turn}}) + "\n")
                f.write(json.dumps({"type": "event_msg", "timestamp": "2026-06-01T12:00:01Z", "payload": {"type": "user_message", "message": prompt}}) + "\n")
                f.write(json.dumps({"type": "event_msg", "timestamp": "2026-06-01T12:00:02Z", "payload": {"type": "agent_message", "message": text}}) + "\n")
                f.write(json.dumps({"type": "event_msg", "timestamp": "2026-06-01T12:00:02Z", "payload": {"type": "task_complete", "turn_id": turn}}) + "\n")
        send({"method": "item/agentMessage/delta", "params": {"threadId": thread, "turnId": turn, "itemId": "a1", "delta": text}})
        send({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "completed", "items": [], "error": None}}})
        # Exit after turn completes so TS jira-debug-session's `for await` finishes cleanly.
        break
    elif method == "turn/interrupt":
        send({"id": request["id"], "result": {}})
        break
    elif method == "account/login/start":
        if params.get("type") == "apiKey":
            auth.write_text(json.dumps({"fixture": params["apiKey"]}))
    elif method == "account/read":
        info = json.loads(auth.read_text()) if auth.is_file() else {}
        result = {"account": ({"type": "apiKey"} if info else None)}
    elif method == "account/rateLimits/read":
        result = {
            "rateLimits": {"primary": {"usedPercent": 10, "windowDurationMins": 300}, "planType": "plus"},
            "rateLimitResetCredits": {"credits": []},
        }
    elif method == "model/list":
        result = {"data": []}

    send({"id": request["id"], "result": result})
