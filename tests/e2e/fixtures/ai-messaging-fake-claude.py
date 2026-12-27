#!/usr/bin/env python3
# A stand-in for the Claude CLI (stream-json) for ai-messaging-e2e.mjs (ppm/373). It reads the MCP servers PPM gives it
# (`--mcp-config`), and for every line `CALL <server> <tool> <json args>` in a user message it calls that tool on PPM's
# real endpoint with PPM's own token, shows the call as a tool_use / tool_result pair (so PPM draws the tool card), and
# answers. Every input is written to inputs.jsonl and every call to calls.jsonl beside this file, with the chat id.
# A line `HOLD <seconds>` keeps the turn running that long before it answers, so messages sent meanwhile queue up. While
# it holds, it still answers PPM's control requests, as the real CLI does mid-turn: a message PPM pushed in meanwhile is
# kept for later and given back on `cancel_async_message`.
import json, os, queue, sys, threading, time, urllib.request
here = os.path.dirname(os.path.abspath(__file__))
servers = {}
args = sys.argv[1:]
for i, a in enumerate(args):
    if a == "--mcp-config" and i + 1 < len(args):
        try:
            raw = args[i + 1]
            cfg = json.loads(raw) if raw.lstrip().startswith("{") else json.load(open(raw))
            servers.update(cfg.get("mcpServers", {}))
        except Exception as e:
            servers["unreadable"] = {"error": str(e)}

def log(name, o):
    with open(os.path.join(here, name), "a") as f:
        f.write(json.dumps(o) + "\n")

def send(o):
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()

def text_of(content):
    if isinstance(content, str):
        return content
    return "\n".join(b.get("text", "") for b in content if b.get("type") == "text")

def call(server, tool, arguments):
    s = servers.get(server)
    if not s or "url" not in s:
        return {"isError": True, "content": [{"type": "text", "text": "no server " + server}]}
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": arguments}}).encode()
    headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
    headers.update(s.get("headers", {}))
    req = urllib.request.Request(s["url"], data=body, headers=headers, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            out = json.loads(r.read().decode())
    except Exception as e:
        return {"isError": True, "content": [{"type": "text", "text": "call failed: " + str(e)}]}
    return out.get("result") or {"isError": True, "content": [{"type": "text", "text": json.dumps(out.get("error"))}]}

inbox = queue.Queue()
def reader():
    for line in sys.stdin:
        if line.strip():
            inbox.put(json.loads(line))
    inbox.put(None)
threading.Thread(target=reader, daemon=True).start()

held = []  # messages PPM pushed in while a turn was held, read once it is over
def control(m):
    response = {}
    request = m.get("request") or {}
    if request.get("subtype") == "cancel_async_message":
        uid = request.get("message_uuid")
        found = any(h.get("uuid") == uid for h in held)
        held[:] = [h for h in held if h.get("uuid") != uid]
        response = {"cancelled": found}
    send({"type": "control_response", "response": {"subtype": "success", "request_id": m["request_id"], "response": response}})

def read():
    if held:
        return held.pop(0)
    m = inbox.get()
    if m is None:
        sys.exit(0)
    return m

def hold(seconds):
    end = time.time() + seconds
    while True:
        left = end - time.time()
        if left <= 0:
            return
        try:
            m = inbox.get(timeout=left)
        except queue.Empty:
            return
        if m is None:
            sys.exit(0)
        if m.get("type") == "control_request":
            control(m)
        elif m.get("type") == "user":
            held.append(m)

# The transcript the real CLI keeps, which PPM reads a chat's history from once a turn is over:
# <CLAUDE_CONFIG_DIR or ~/.claude>/projects/<cwd with every non-alphanumeric as ->/<session>.jsonl, one parent-chained line per message.
last_uuid = {}
def transcript(sid, role, content):
    import re, uuid, datetime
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

n = 0
while True:
    m = read()
    if m.get("type") == "control_request":
        control(m)
        continue
    if m.get("type") != "user":
        continue
    sid = m.get("session_id")
    text = text_of(m["message"]["content"])
    log("inputs.jsonl", {"sid": sid, "text": text, "servers": sorted(servers.keys())})
    transcript(sid, "user", m["message"]["content"])
    for line in text.splitlines():
        line = line.strip()
        if line.startswith("HOLD "):
            hold(float(line.split()[1]))
            continue
        # `PINGPONG <k> <to> <back> <run>`: answer the manager of project <to> with the same line, k one lower and the two
        # projects swapped, until k is 0. Two manager chats running on this CLI then answer each other k times on their
        # own, with no user message in between: a real loop for the loop guard (ppm/504). <run> keeps two runs' words
        # apart, so the second is no duplicate of the first.
        if line.startswith("PINGPONG "):
            parts = line.split()
            k, to, back, run = int(parts[1]), parts[2], parts[3], (parts[4] if len(parts) > 4 else "run")
            if k <= 0:
                continue
            line = "CALL ppm-sessions message_manager " + json.dumps({"project": to, "text": "PINGPONG %d %s %s %s" % (k - 1, back, to, run)})
        if not line.startswith("CALL "):
            continue
        _, server, tool, rest = line.split(" ", 3)
        arguments = json.loads(rest)
        n += 1
        prefix = "mcp__%s__" % server
        send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "t-%d" % n,
              "message": {"id": "mt-%d" % n, "role": "assistant", "content": [{"type": "tool_use", "id": "toolu_%d" % n, "name": prefix + tool, "input": arguments}]}})
        transcript(sid, "assistant", [{"type": "tool_use", "id": "toolu_%d" % n, "name": prefix + tool, "input": arguments}])
        result = call(server, tool, arguments)
        log("calls.jsonl", {"sid": sid, "tool": tool, "args": arguments, "result": result})
        transcript(sid, "user", [{"type": "tool_result", "tool_use_id": "toolu_%d" % n, "content": result.get("content", []), "is_error": bool(result.get("isError"))}])
        send({"type": "user", "session_id": sid, "parent_tool_use_id": None, "uuid": "r-%d" % n,
              "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_%d" % n,
                                                        "content": result.get("content", []), "is_error": bool(result.get("isError"))}]}})
    n += 1
    # The answer streams first, as the real CLI's does: PPM reads a turn's final text from these deltas.
    send({"type": "stream_event", "session_id": sid, "parent_tool_use_id": None,
          "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "noted"}}})
    send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "a-%d" % n,
          "message": {"id": "m-%d" % n, "role": "assistant", "content": [{"type": "text", "text": "noted"}]}})
    transcript(sid, "assistant", [{"type": "text", "text": "noted"}])
    send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "noted", "num_turns": 1})
