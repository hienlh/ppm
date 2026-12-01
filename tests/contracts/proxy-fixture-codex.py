#!/usr/bin/python3
import json
import os
import pathlib
import re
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

PNG_HEADER = bytes([
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a,
    0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
])

def account_label():
    if auth.is_file():
        key = json.loads(auth.read_text()).get("fixture", "")
        return {"fixture-codex-a": "acct-a", "fixture-codex-b": "acct-b"}.get(key, "ambient")
    return "ambient"

thread = str(uuid.uuid4())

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
        result = {"userAgent": "codex-fixture/1.0"}
    elif method in ("thread/start", "thread/resume"):
        thread = params.get("threadId") or str(uuid.uuid4())
        cwd = params.get("cwd") or os.getcwd()
        folder = home / "sessions/2026/01/01"
        folder.mkdir(parents=True, exist_ok=True)
        rollout = folder / ("rollout-2026-01-01T00-00-00-" + str(uuid.UUID(thread)) + ".jsonl")
        rollout.write_text(json.dumps({
            "type": "session_meta",
            "timestamp": "2026-01-01T00:00:00Z",
            "payload": {"id": thread, "cwd": cwd, "timestamp": "2026-01-01T00:00:00Z"},
        }) + "\n")
        result = {"thread": {"id": thread, "turns": [], "cwd": cwd, "path": str(rollout)}, "model": "codex-fixture", "reasoningEffort": "low"}
    elif method == "turn/start":
        turn = str(uuid.uuid4())
        label = account_label()
        send({"id": request["id"], "result": {"turn": {"id": turn, "status": "inProgress", "items": []}}})
        inputs = params.get("input") or []
        prompt = "\n".join(item.get("text", "") for item in inputs if item.get("type") == "text")
        local_images = [item.get("path", "") for item in inputs if item.get("type") == "localImage"]

        send({"method": "turn/started", "params": {"threadId": thread, "turn": {"id": turn, "status": "inProgress", "items": []}}})

        if "codex-stream-slow" in prompt:
            send({"method": "item/agentMessage/delta", "params": {"threadId": thread, "turnId": turn, "itemId": "a1", "delta": "codex-part1-"}})
            time.sleep(0.25)
            send({"method": "item/agentMessage/delta", "params": {"threadId": thread, "turnId": turn, "itemId": "a1", "delta": "codex-part2"}})
            send({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "completed", "items": [], "error": None}}})
        elif "codex-mid-error" in prompt:
            send({"method": "item/agentMessage/delta", "params": {"threadId": thread, "turnId": turn, "itemId": "a1", "delta": "before-boom-"}})
            time.sleep(0.05)
            err = {"message": "Synthetic provider crash"}
            send({"method": "error", "params": {"threadId": thread, "turnId": turn, "willRetry": False, "error": err}})
            send({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "failed", "items": [], "error": err}}})
        elif "codex-cancel-me" in prompt:
            send({"method": "item/agentMessage/delta", "params": {"threadId": thread, "turnId": turn, "itemId": "a1", "delta": "cancel-first-"}})
            # Wait for client abort to kill this process; never finish quickly.
            for _ in range(250):
                time.sleep(0.02)
            send({"method": "item/agentMessage/delta", "params": {"threadId": thread, "turnId": turn, "itemId": "a1", "delta": "cancel-never-reached"}})
            send({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "completed", "items": [], "error": None}}})
        elif "built-in image generation tool" in prompt:
            if "overlap-delay" in prompt:
                time.sleep(0.25)
            gen_dir = home / "generated_images"
            gen_dir.mkdir(parents=True, exist_ok=True)
            is_edit = "Edit the attached image" in prompt
            m = re.search(r"(?:Subject|Requested change):\s*([^\n]+)", prompt)
            tag = m.group(1).strip() if m else "notag"
            if is_edit:
                src_len = 0
                if local_images and os.path.isfile(local_images[0]):
                    src_len = len(pathlib.Path(local_images[0]).read_bytes())
                payload = PNG_HEADER + f"EDIT:{label}:{tag}:INLEN={src_len}".encode("utf-8")
                out_file = gen_dir / f"edit-{uuid.uuid4().hex[:8]}.png"
            else:
                payload = PNG_HEADER + f"GEN:{label}:{tag}".encode("utf-8")
                out_file = gen_dir / f"gen-{uuid.uuid4().hex[:8]}.png"
            out_file.write_bytes(payload)
            send({"method": "item/agentMessage/delta", "params": {"threadId": thread, "turnId": turn, "itemId": "a1", "delta": "DONE"}})
            send({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "completed", "items": [], "error": None}}})
        else:
            send({"method": "item/agentMessage/delta", "params": {"threadId": thread, "turnId": turn, "itemId": "a1", "delta": f"codex-ok:{label}"}})
            send({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "completed", "items": [], "error": None}}})
        continue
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
