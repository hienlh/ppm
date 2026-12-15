#!/usr/bin/python3
# A Codex app-server for the live mode change tests (`chat/live_mode_tests.rs`). Every request and every answer to a
# request of its own is written down. A turn whose text holds:
# - TOOL: starts a command (`cmd-1`) that finishes 1.5 s later; the turn stays open until `turn/interrupt`;
# - ASK: asks to approve a file change (`edit-1`, request id 900) and stays open until `turn/interrupt`;
# - QUESTION: asks the user `item/tool/requestUserInput` (request id 901) and stays open until `turn/interrupt`;
# - anything else: ends at once.
# A held turn whose text also holds SLOW ends 1 s after its `turn/interrupt` rather than at once.
# Writes nothing under any Codex home.
import json, os, sys, threading, uuid
here = os.path.dirname(os.path.abspath(__file__))
if "--version" in sys.argv:
    print("codex-cli 0.163.0-fake")
    sys.exit(0)
thread = None
held = None
slow = False
lock = threading.Lock()
def emit(o):
    with lock:
        print(json.dumps(o), flush=True)
def write(name, o):
    with open(os.path.join(here, name), "a") as f:
        f.write(json.dumps(o) + "\n")
def notice(method, params):
    emit({"method": method, "params": dict(threadId=thread, **params)})
def complete(turn, status):
    notice("item/agentMessage/delta", {"delta": "answer", "itemId": "answer-" + turn, "turnId": turn})
    notice("turn/completed", {"turn": {"id": turn, "status": status, "items": [], "error": None}})
def command(turn, status):
    item = {"type": "commandExecution", "id": "cmd-1", "command": "sleep 1", "cwd": "/tmp", "status": status}
    if status == "completed":
        item["exitCode"] = 0
        item["aggregatedOutput"] = "done"
    notice("item/started" if status == "inProgress" else "item/completed", {"item": item, "turnId": turn})
for line in sys.stdin:
    req = json.loads(line)
    write("requests.jsonl", req)
    if "method" not in req:
        continue
    if "id" not in req:
        continue
    rid, method, p = req["id"], req["method"], req.get("params") or {}
    if method == "initialize":
        emit({"id": rid, "result": {"userAgent": "fake", "platformFamily": "unix", "platformOs": "linux"}})
    elif method in ("thread/start", "thread/resume"):
        thread = p.get("threadId") or str(uuid.uuid4())
        rollout = os.path.join(here, "rollout-%s.jsonl" % thread)
        emit({"id": rid, "result": {"thread": {"id": thread, "turns": [], "cwd": p.get("cwd"), "path": rollout}, "model": "fake", "reasoningEffort": "low"}})
    elif method == "turn/start":
        turn = str(uuid.uuid4())
        text = "\n".join(i.get("text", "") for i in p.get("input", []) if i.get("type") == "text")
        write("inputs.jsonl", {"text": text})
        emit({"id": rid, "result": {"turn": {"id": turn, "status": "inProgress", "items": []}}})
        notice("turn/started", {"turn": {"id": turn, "status": "inProgress", "items": []}})
        slow = "SLOW" in text
        if "TOOL" in text:
            held = turn
            command(turn, "inProgress")
            threading.Timer(1.5, command, (turn, "completed")).start()
        elif "QUESTION" in text:
            held = turn
            emit({"id": 901, "method": "item/tool/requestUserInput", "params": {"threadId": thread, "turnId": turn, "itemId": "ask-1",
                "questions": [{"id": "color", "header": "Color", "question": "Which color?", "options": [{"label": "red", "description": ""}, {"label": "blue", "description": ""}]}]}})
        elif "ASK" in text:
            held = turn
            notice("item/started", {"item": {"type": "fileChange", "id": "edit-1", "changes": [{"path": "/tmp/x", "kind": {"type": "update"}, "diff": "-a\n+b"}], "status": "inProgress"}, "turnId": turn})
            emit({"id": 900, "method": "item/fileChange/requestApproval", "params": {"threadId": thread, "turnId": turn, "itemId": "edit-1", "reason": "write"}})
        else:
            complete(turn, "completed")
    elif method == "turn/interrupt":
        emit({"id": rid, "result": {}})
        if held:
            if slow:
                threading.Timer(1.0, complete, (held, "interrupted")).start()
            else:
                complete(held, "interrupted")
            held = None
    elif method == "account/read":
        emit({"id": rid, "result": {"account": {"type": "apiKey"}, "requiresOpenaiAuth": False}})
    elif method == "skills/list":
        emit({"id": rid, "result": {"data": []}})
    else:
        emit({"id": rid, "result": {}})
