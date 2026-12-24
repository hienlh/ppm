#!/usr/bin/env python3
# A stand-in for the Claude CLI (stream-json) for cli-own-turn-keeps-answer-e2e.mjs. A user message is read line by line:
# `BG <seconds>` starts a real background shell (`sleep <seconds>`), shown as a background Bash call and task;
# `HOLD <seconds>` keeps the turn running that long; `OWN text` or `OWN rich` says how the CLI's own turn after the shell
# ends opens. The turn then answers "noted". When the shell ends with no turn running, the CLI reports the end and
# answers it in a turn of its own: `text` streams its words at once, `rich` opens with thinking, then reads a file (a
# tool call and its result), then streams its words, with pauses between them as a real model has. Every input is
# written to inputs.jsonl and every turn of its own to followups.jsonl, with the chat id and the process id.
import datetime, json, os, re, subprocess, sys, threading, time, uuid

here = os.path.dirname(os.path.abspath(__file__))
out_lock = threading.RLock()
turn = {"running": False}
last_uuid = {}


def log(name, o):
    with open(os.path.join(here, name), "a") as f:
        f.write(json.dumps(o) + "\n")


def send(o):
    with out_lock:
        sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()


def transcript(sid, role, content):
    # The transcript the real CLI keeps, which PPM reads a chat's history from:
    # <CLAUDE_CONFIG_DIR or ~/.claude>/projects/<cwd with every non-alphanumeric as ->/<session>.jsonl.
    base = os.environ.get("CLAUDE_CONFIG_DIR") or os.path.join(os.path.expanduser("~"), ".claude")
    folder = os.path.join(base, "projects", re.sub(r"[^A-Za-z0-9]", "-", os.path.realpath(os.getcwd())))
    os.makedirs(folder, exist_ok=True)
    me = str(uuid.uuid4())
    line = {"type": role, "uuid": me, "parentUuid": last_uuid.get(sid), "sessionId": sid, "cwd": os.getcwd(),
            "timestamp": datetime.datetime.now(datetime.timezone.utc).isoformat().replace("+00:00", "Z"),
            "message": {"role": role, "content": content}}
    if role == "assistant":
        line["message"].update({"id": "msg_" + me[:8], "type": "message", "model": "fake"})
    with open(os.path.join(folder, sid + ".jsonl"), "a") as f:
        f.write(json.dumps(line) + "\n")
    last_uuid[sid] = me


def say(sid, uid, text):
    # Streamed first, as the real CLI does: the chat shows a turn's text from these deltas.
    send({"type": "stream_event", "session_id": sid, "parent_tool_use_id": None,
          "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}}})
    send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": uid,
          "message": {"id": "m" + uid, "role": "assistant", "content": [{"type": "text", "text": text}]}})
    transcript(sid, "assistant", [{"type": "text", "text": text}])


def own_turn(sid, task, shape):
    text = "Background task %s finished." % task
    if shape == "rich":
        thought = "Reading what the shell printed"
        send({"type": "stream_event", "session_id": sid, "parent_tool_use_id": None,
              "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": thought}}})
        send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "th-" + task,
              "message": {"id": "mth-" + task, "role": "assistant", "content": [{"type": "thinking", "thinking": thought, "signature": "fake"}]}})
        transcript(sid, "assistant", [{"type": "thinking", "thinking": thought, "signature": "fake"}])
        time.sleep(0.6)
        tool_id = "toolu_read_" + task
        tool = {"type": "tool_use", "id": tool_id, "name": "Read", "input": {"file_path": os.path.join(here, "bg-shell-output.log")}}
        send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "tu-" + task,
              "message": {"id": "mtu-" + task, "role": "assistant", "content": [tool]}})
        transcript(sid, "assistant", [tool])
        result = {"type": "tool_result", "tool_use_id": tool_id, "content": "shell done"}
        send({"type": "user", "session_id": sid, "parent_tool_use_id": None, "uuid": "tr-" + task,
              "message": {"role": "user", "content": [result]}})
        transcript(sid, "user", [result])
        time.sleep(0.6)
    say(sid, "f-" + task, text)
    send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": text, "num_turns": 1})


def watch_background(sid, proc, task, shape):
    # The task ends with its process; a CLI with no turn running answers the end a moment later, in a turn of its own.
    proc.wait()
    with out_lock:
        send({"type": "system", "subtype": "task_notification", "session_id": sid, "task_id": task, "status": "completed",
              "summary": "background shell finished"})
        idle = not turn["running"]
        if idle:
            turn["running"] = True
    if not idle:
        return
    time.sleep(1.0)
    log("followups.jsonl", {"sid": sid, "task": task, "shape": shape, "pid": os.getpid()})
    own_turn(sid, task, shape)
    turn["running"] = False


def text_of(content):
    if isinstance(content, str):
        return content
    return "\n".join(b.get("text", "") for b in content if b.get("type") == "text")


n = 0
for raw in sys.stdin:
    if not raw.strip():
        continue
    m = json.loads(raw)
    if m.get("type") == "control_request":
        send({"type": "control_response", "response": {"subtype": "success", "request_id": m["request_id"], "response": {}}})
        continue
    if m.get("type") != "user":
        continue
    sid = m.get("session_id")
    text = text_of(m["message"]["content"])
    log("inputs.jsonl", {"sid": sid, "text": text, "pid": os.getpid()})
    transcript(sid, "user", m["message"]["content"])
    turn["running"] = True
    lines = [l.strip() for l in text.splitlines()]
    shape = next((l.split()[1] for l in lines if l.startswith("OWN ")), "text")
    for line in lines:
        if line.startswith("BG "):
            seconds = line.split()[1]
            n += 1
            tool_id, task = "toolu_bg_%d" % n, "bash_bg_%d" % n
            call = {"type": "tool_use", "id": tool_id, "name": "Bash",
                    "input": {"command": "sleep %s" % seconds, "run_in_background": True, "description": "Wait in the background"}}
            send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "t-%d" % n,
                  "message": {"id": "mt-%d" % n, "role": "assistant", "content": [call]}})
            transcript(sid, "assistant", [call])
            result = {"type": "tool_result", "tool_use_id": tool_id, "content": "Command running in background with ID: %s" % task}
            send({"type": "user", "session_id": sid, "parent_tool_use_id": None, "uuid": "r-%d" % n,
                  "message": {"role": "user", "content": [result]}})
            transcript(sid, "user", [result])
            send({"type": "system", "subtype": "task_started", "session_id": sid, "task_id": task, "tool_use_id": tool_id,
                  "description": "sleep %s" % seconds})
            proc = subprocess.Popen(["sleep", seconds])
            threading.Thread(target=watch_background, args=(sid, proc, task, shape), daemon=True).start()
        elif line.startswith("HOLD "):
            time.sleep(float(line.split()[1]))
    n += 1
    with out_lock:
        say(sid, "a-%d" % n, "noted")
        send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "noted", "num_turns": 1})
        turn["running"] = False
