#!/usr/bin/python3
import json, os, sys, threading, uuid
here = os.path.dirname(os.path.abspath(__file__))
MODELS = {"currentModelId": "fake", "availableModels": [{"modelId": "fake", "name": "Fake"}]}
lock = threading.Lock()
def send(o):
    with lock:
        sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
def update(sid, u):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": u}})
held = None
for line in sys.stdin:
    m = json.loads(line)
    with open(os.path.join(here, "requests.log"), "a") as f:
        f.write(str(m.get("method")) + "\n")
    rid, method, p = m.get("id"), m.get("method"), m.get("params") or {}
    if method == "session/cancel":
        if held:
            send({"jsonrpc": "2.0", "id": held, "result": {"stopReason": "cancelled"}})
            held = None
        continue
    if rid is None or method is None:
        continue
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": 1, "agentCapabilities": {}, "agentInfo": {"name": "fake", "version": "1"}}})
    elif method in ("session/new", "session/load"):
        sid = p.get("sessionId") or str(uuid.uuid4())
        send({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": sid, "models": MODELS, "modes": {"currentModeId": "default"}}})
    elif method == "session/prompt":
        sid = p.get("sessionId")
        blocks = p.get("prompt") or []
        text = "\n".join(b.get("text", "") for b in blocks if b.get("type") == "text")
        images = sum(1 for b in blocks if b.get("type") == "image")
        with open(os.path.join(here, "inputs.jsonl"), "a") as f:
            f.write(json.dumps({"text": text, "images": images}) + "\n")
        if held:
            send({"jsonrpc": "2.0", "id": held, "result": {"stopReason": "end_turn"}})
            held = None
        update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "answer"}})
        if "HOLD" in text:
            held = rid
        elif "WAIT" in text:
            # A turn that ends by itself a moment later, long enough to queue messages behind it.
            threading.Timer(1.5, send, ({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}},)).start()
        else:
            send({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}})
    else:
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
