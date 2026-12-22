#!/usr/bin/python3
# A stand-in for the Claude CLI (stream-json) with the CLI's own queue: a message pushed while a turn runs waits in
# the CLI (`command_lifecycle` once it is read), can be asked back (`cancel_async_message`), and everything waiting
# runs together, one input joined by blank lines, as soon as the turn ends (CLI 2.1.332 `getTurnStartFoldCommands`).
# A message holding HOLD runs until an interrupt; WAIT ends by itself after 1.5 s; SLOW says nothing for 2 s, as a
# model does before its first token. Every input the model would read is
# written to inputs.jsonl, every user frame the CLI is given to frames.jsonl, every control request to controls.jsonl
# and each start's arguments to argv.jsonl, all beside this file.
import json, os, sys, threading
here = os.path.dirname(os.path.abspath(__file__))
lock = threading.RLock()
state = {"n": 0, "running": False, "holding": None, "queue": []}

def send(o):
    with lock:
        sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()

def log(name, o):
    with open(os.path.join(here, name), "a") as f:
        f.write(json.dumps(o) + "\n")

def parts(content):
    if isinstance(content, str):
        return content, 0
    text = "\n".join(b.get("text", "") for b in content if b.get("type") == "text")
    return text, sum(1 for b in content if b.get("type") == "image")

def finish(sid, failed=False):
    with lock:
        if failed:
            send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "refused", "error": "billing_error",
                  "message": {"role": "assistant", "content": [{"type": "text", "text": "Your workspace is out of credits."}]}})
            send({"type": "result", "subtype": "success", "session_id": sid, "is_error": True, "num_turns": 1})
            state["running"] = False
            drain(sid)
            return
        n = state["n"]
        send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "a-%d" % n,
              "message": {"id": "m-%d" % n, "role": "assistant", "content": [{"type": "text", "text": "answer %d" % n}]}})
        send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "answer %d" % n, "num_turns": 1})
        state["running"] = False
        drain(sid)

def run_turn(sid, text, images):
    with lock:
        state["n"] += 1
        state["running"] = True
        log("inputs.jsonl", {"text": text, "images": images, "pid": os.getpid()})
        if "SLOW" in text:
            threading.Timer(2.0, speak, (sid, text)).start()
            return
        speak(sid, text)

def speak(sid, text):
    with lock:
        send({"type": "stream_event", "session_id": sid, "parent_tool_use_id": None,
              "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "answer %d" % state["n"]}}})
        if "HOLD" in text:
            state["holding"] = sid
        elif "WAIT" in text:
            threading.Timer(1.5, finish, (sid, "FAIL" in text)).start()
        else:
            finish(sid)

def drain(sid):
    # What waited in the CLI's queue is read now, all of it, as one input.
    with lock:
        waiting, state["queue"] = state["queue"], []
        if not waiting:
            return
        for item in waiting:
            send({"type": "command_lifecycle", "command_uuid": item["uuid"], "state": "started"})
        run_turn(sid, "\n\n".join(i["text"] for i in waiting), sum(i["images"] for i in waiting))

log("argv.jsonl", sys.argv[1:])
for line in sys.stdin:
    m = json.loads(line)
    with lock:
        if m.get("type") == "control_request":
            req = m["request"]
            log("controls.jsonl", req)
            answer = {}
            if req.get("subtype") == "cancel_async_message":
                before = len(state["queue"])
                state["queue"] = [i for i in state["queue"] if i["uuid"] != req.get("message_uuid")]
                answer = {"cancelled": len(state["queue"]) < before}
            send({"type": "control_response", "response": {"subtype": "success", "request_id": m["request_id"], "response": answer}})
            if req.get("subtype") == "interrupt" and state["holding"]:
                sid, state["holding"] = state["holding"], None
                send({"type": "result", "subtype": "error_during_execution", "session_id": sid, "is_error": True, "num_turns": 1})
                state["running"] = False
                drain(sid)
            continue
        if m.get("type") != "user":
            continue
        text, images = parts(m["message"]["content"])
        log("frames.jsonl", {"uuid": m.get("uuid"), "priority": m.get("priority"), "text": text, "duringTurn": state["running"]})
        if state["running"] and m.get("uuid"):
            state["queue"].append({"uuid": m["uuid"], "text": text, "images": images})
            continue
        run_turn(m["session_id"], text, images)
