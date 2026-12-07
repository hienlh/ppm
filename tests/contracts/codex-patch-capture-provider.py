#!/usr/bin/python3
# A Codex app-server for the codex patch capture suite: one turn applies a patch to three files (an update, an add and a
# delete) before it reports the completed fileChange item, as codex does: the server hears of it only once it is on disk.
import json
import os
import pathlib
import sys
import uuid

home = pathlib.Path(os.environ.get("CODEX_HOME", "/scratch/codex"))
assert str(home).startswith("/scratch/")
threads = {}
def send(frame):
    print(json.dumps(frame), flush=True)
for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request.get("method")
    params = request.get("params") or {}
    result = {}
    if method in ("thread/start", "thread/resume"):
        thread = params.get("threadId") or str(uuid.uuid4())
        cwd = params.get("cwd") or os.getcwd()
        threads[thread] = cwd
        folder = home / "sessions/2026/01/01"
        folder.mkdir(parents=True, exist_ok=True)
        rollout = folder / ("rollout-2026-01-01T00-00-00-" + str(uuid.UUID(thread)) + ".jsonl")
        rollout.write_text(json.dumps({"type": "session_meta", "timestamp": "2026-01-01T00:00:00Z", "payload": {"id": thread, "cwd": cwd, "timestamp": "2026-01-01T00:00:00Z"}}) + "\n")
        result = {"thread": {"id": thread, "turns": [], "cwd": cwd, "path": str(rollout)}, "model": "fixture", "reasoningEffort": "low"}
    elif method == "config/read":
        result = {"config": {}}
    elif method == "turn/start":
        thread = params.get("threadId")
        cwd = pathlib.Path(threads.get(thread, os.getcwd()))
        turn = str(uuid.uuid4())
        send({"id": request["id"], "result": {"turn": {"id": turn, "status": "inProgress", "items": []}}})
        send({"method": "turn/started", "params": {"threadId": thread, "turn": {"id": turn, "status": "inProgress", "items": []}}})
        note, new, gone = cwd / "note.txt", cwd / "new.txt", cwd / "gone.txt"
        changes = [
            {"path": str(note), "kind": {"type": "update", "move_path": None}, "diff": "@@ -1,2 +1,2 @@\n keep\n-before\n+after\n"},
            {"path": str(new), "kind": {"type": "add"}, "diff": "new\n"},
            {"path": str(gone), "kind": {"type": "delete"}, "diff": "gone\n"},
        ]
        item = {"type": "fileChange", "id": "fixture-patch", "changes": changes}
        send({"method": "item/started", "params": {"threadId": thread, "turnId": turn, "item": {**item, "status": "inProgress"}}})
        note.write_text("keep\nafter\n")
        new.write_text("new\n")
        gone.unlink()
        send({"method": "item/completed", "params": {"threadId": thread, "turnId": turn, "item": {**item, "status": "completed"}}})
        send({"method": "item/agentMessage/delta", "params": {"threadId": thread, "delta": "patched", "itemId": "answer", "turnId": turn}})
        send({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "completed", "items": [], "error": None}}})
        continue
    send({"id": request["id"], "result": result})
