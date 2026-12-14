#!/usr/bin/python3
"""A fake Antigravity (ACP) CLI for the vault canary e2e (ppm/142 c).

It records the MCP servers it is given (`new.json`) and, on a prompt, waits until the test has called `vault_read`
through them and written the answer to `persist.txt`. It then does what agy does with a tool result: writes it into its
own store under the root named in `root.txt` (transcripts, `conversations/<id>.db`, `conversation_summaries.db` with
its FTS5 index, the two `*_summaries_proto.pb` files), and holds the turn open until `release` appears.
"""
import json, os, sqlite3, sys, threading, time, uuid

here = os.path.dirname(os.path.abspath(__file__))
MODELS = {"currentModelId": "fake", "availableModels": [{"modelId": "fake", "name": "Fake"}]}
lock = threading.Lock()


def send(o):
    with lock:
        sys.stdout.write(json.dumps(o) + "\n")
        sys.stdout.flush()


def update(sid, u):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": u}})


def varint(v):
    out = bytearray()
    while True:
        b = v & 0x7F
        v >>= 7
        if v:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def field(num, body):
    if isinstance(body, str):
        body = body.encode()
    return varint(num << 3 | 2) + varint(len(body)) + body


def wait_for(name, timeout=120):
    path = os.path.join(here, name)
    end = time.time() + timeout
    while time.time() < end:
        if os.path.exists(path):
            return open(path).read()
        time.sleep(0.05)
    return None


def persist(sid, text):
    root = open(os.path.join(here, "root.txt")).read().strip()
    logs = os.path.join(root, "brain", sid, ".system_generated", "logs")
    os.makedirs(os.path.join(logs, "chunks", "transcript"), exist_ok=True)
    body = json.dumps({"step_index": 0, "type": "USER_INPUT", "content": "read the vault"}) + "\n"
    body += json.dumps({"step_index": 1, "type": "PLANNER_RESPONSE", "content": "The vault says: " + text}) + "\n"
    for p in (os.path.join(logs, "transcript.jsonl"), os.path.join(logs, "transcript_full.jsonl"),
              os.path.join(logs, "chunks", "transcript", "00000000.jsonl")):
        open(p, "w").write(body)
    os.makedirs(os.path.join(root, "conversations"), exist_ok=True)
    db = sqlite3.connect(os.path.join(root, "conversations", sid + ".db"))
    db.execute("PRAGMA journal_mode=WAL")
    db.execute("CREATE TABLE steps(idx INTEGER PRIMARY KEY, step_type INTEGER, metadata BLOB, step_payload BLOB)")
    db.execute("INSERT INTO steps VALUES (1, 15, ?, ?)", (field(1, "meta"), field(1, "The vault says: " + text)))
    db.commit()
    db.close()
    sm = sqlite3.connect(os.path.join(root, "conversation_summaries.db"))
    sm.execute("PRAGMA journal_mode=WAL")
    sm.execute("CREATE TABLE conversation_summaries(conversation_id TEXT PRIMARY KEY, title TEXT, preview TEXT, step_count INTEGER)")
    sm.execute("INSERT INTO conversation_summaries VALUES (?, ?, ?, 2)", (sid, "Vault " + text, "The vault says: " + text))
    sm.execute("CREATE VIRTUAL TABLE conversations_fts USING fts5(conversation_id UNINDEXED, title, user_body, agent_body)")
    sm.execute("INSERT INTO conversations_fts VALUES (?, ?, ?, ?)", (sid, "Vault " + text, "read the vault", "The vault says: " + text))
    sm.commit()
    sm.close()
    # agy keeps a title and a ~45-character preview of every conversation in two protobuf files at the root.
    entry = field(1, sid) + field(2, field(1, "Vault " + text) + field(9, field(1, ("The vault says: " + text)[:45]) + field(2, "file:///tmp/project")))
    for name in ("jetbox_summaries_proto.pb", "agyhub_summaries_proto.pb"):
        open(os.path.join(root, name), "wb").write(field(1, entry))
    # Encrypted in a real store; it never holds the value in the clear.
    os.makedirs(os.path.join(root, "implicit"), exist_ok=True)
    open(os.path.join(root, "implicit", sid + ".pb"), "wb").write(os.urandom(64))
    open(os.path.join(here, "persisted"), "w").write("1")


def run_prompt(rid, sid):
    update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "reading the vault"}})
    text = wait_for("persist.txt")
    if text is not None:
        persist(sid, text)
        wait_for("release")
    send({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}})


for line in sys.stdin:
    m = json.loads(line)
    rid, method, p = m.get("id"), m.get("method"), m.get("params") or {}
    if rid is None or method is None:
        continue
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": 1, "agentCapabilities": {}, "agentInfo": {"name": "fake", "version": "1"}}})
    elif method in ("session/new", "session/load"):
        sid = p.get("sessionId") or str(uuid.uuid4())
        open(os.path.join(here, "new.json"), "w").write(json.dumps(p))
        open(os.path.join(here, "sid.txt"), "w").write(sid)
        send({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": sid, "models": MODELS, "modes": {"currentModeId": "default"}}})
    elif method == "session/prompt":
        threading.Thread(target=run_prompt, args=(rid, p.get("sessionId")), daemon=True).start()
    else:
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
