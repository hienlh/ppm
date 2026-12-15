#!/usr/bin/python3
import json, os, sys, threading, uuid
here = os.path.dirname(os.path.abspath(__file__))
if "--version" in sys.argv:
    print("codex-cli 0.163.0-fake")
    sys.exit(0)
thread = None
cwd = None
held = None
lock = threading.Lock()
def emit(o):
    with lock:
        print(json.dumps(o), flush=True)
def notice(method, params):
    emit({"method": method, "params": dict(threadId=thread, **params)})
def record(items, kind):
    text = "\n".join(i.get("text", "") for i in items if i.get("type") == "text")
    images = sum(1 for i in items if i.get("type") in ("image", "localImage"))
    with open(os.path.join(here, "inputs.jsonl"), "a") as f:
        f.write(json.dumps({"text": text, "images": images, "kind": kind}) + "\n")
    return text
def complete(turn, status):
    notice("item/agentMessage/delta", {"delta": "answer", "itemId": "answer-" + turn, "turnId": turn})
    notice("turn/completed", {"turn": {"id": turn, "status": status, "items": [], "error": None}})
for line in sys.stdin:
    req = json.loads(line)
    with open(os.path.join(here, "requests.log"), "a") as f:
        f.write(str(req.get("method")) + "\n")
    if "id" not in req or "method" not in req:
        continue
    rid, method, p = req["id"], req["method"], req.get("params") or {}
    if method == "initialize":
        emit({"id": rid, "result": {"userAgent": "fake", "platformFamily": "unix", "platformOs": "linux"}})
    elif method in ("thread/start", "thread/resume"):
        thread = p.get("threadId") or str(uuid.uuid4())
        cwd = p.get("cwd") or cwd
        rollout = os.path.join(here, "rollout-%s.jsonl" % thread)
        emit({"id": rid, "result": {"thread": {"id": thread, "turns": [], "cwd": p.get("cwd"), "path": rollout}, "model": "fake", "reasoningEffort": "low"}})
    elif method == "turn/start":
        turn = str(uuid.uuid4())
        text = record(p.get("input", []), "start")
        emit({"id": rid, "result": {"turn": {"id": turn, "status": "inProgress", "items": []}}})
        notice("turn/started", {"turn": {"id": turn, "status": "inProgress", "items": []}})
        if "use-skill" in text and cwd:
            # The turn reads the project's deploy skill, as a model does before that kind of work.
            item = {"type": "commandExecution", "id": "skill-" + turn, "command": "cat " + os.path.join(cwd, ".claude/skills/deploy/SKILL.md"),
                    "cwd": cwd, "status": "inProgress"}
            notice("item/started", {"item": item, "turnId": turn})
            notice("item/completed", {"item": dict(item, status="completed", exitCode=0, aggregatedOutput="# Deploy\nRun make ship.\n"), "turnId": turn})
        if "CRASH" in text:
            # The app-server dies mid-turn: the chat never gets the turn's end.
            os._exit(1)
        elif "FAIL" in text:
            notice("turn/completed", {"turn": {"id": turn, "status": "failed", "items": [], "error": {"message": "fixture: the model refused"}}})
        elif "HOLD" in text:
            held = turn
        elif "WAIT" in text:
            # A turn that ends by itself a moment later, long enough to queue messages behind it.
            threading.Timer(1.5, complete, (turn, "completed")).start()
        else:
            complete(turn, "completed")
    elif method == "turn/steer":
        record(p.get("input", []), "steer")
        emit({"id": rid, "result": {"turnId": p.get("expectedTurnId")}})
    elif method == "turn/interrupt":
        emit({"id": rid, "result": {}})
        if held:
            complete(held, "interrupted")
            held = None
    elif method == "account/read":
        emit({"id": rid, "result": {"account": {"type": "apiKey"}, "requiresOpenaiAuth": False}})
    elif method == "skills/list":
        emit({"id": rid, "result": {"data": []}})
    else:
        emit({"id": rid, "result": {}})
