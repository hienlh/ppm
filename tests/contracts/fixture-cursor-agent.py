#!/usr/bin/python3
"""Fixture-only cursor-agent CLI for paired TS-vs-Rust contract tests."""
import hashlib
import json
import os
import re
import signal
import sqlite3
import sys
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path

home = Path(os.environ["HOME"])
assert str(home).startswith("/scratch/"), f"unexpected HOME: {home}"

argv = sys.argv[1:]

if argv == ["--list-models"]:
    print("auto - Auto  (current, default)")
    print("sonnet-4.5 - Claude 4.5 Sonnet")
    print("gpt-5 - GPT-5  (beta)")
    sys.exit(0)

assert os.environ.get("PPM_AI_CHAT") == "1", "cursor-agent must receive PPM_AI_CHAT=1"

resume_sid = None
prompt_raw = ""
model = None
force = False
out_fmt = None

i = 0
while i < len(argv):
    arg = argv[i]
    if arg.startswith("--resume="):
        resume_sid = arg.split("=", 1)[1]
    elif arg == "-p" and i + 1 < len(argv):
        prompt_raw = argv[i + 1]
        i += 1
    elif arg == "--model" and i + 1 < len(argv):
        model = argv[i + 1]
        i += 1
    elif arg == "--output-format" and i + 1 < len(argv):
        out_fmt = argv[i + 1]
        i += 1
    elif arg == "-f":
        force = True
    i += 1

assert out_fmt == "stream-json", f"expected --output-format stream-json, got {argv}"

prompt = re.sub(r"<ppm-shared-context>[\s\S]*?</ppm-shared-context>\s*", "", prompt_raw).strip()
sid = resume_sid or str(uuid.uuid4())


def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def write_store_db(session_id, user_text, assistant_text):
    cwd_hash = hashlib.md5(os.getcwd().encode("utf-8")).hexdigest()
    db_dir = home / ".cursor" / "chats" / cwd_hash / session_id
    db_dir.mkdir(parents=True, exist_ok=True)
    db_path = db_dir / "store.db"
    conn = sqlite3.connect(str(db_path))
    conn.execute("CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT)")
    conn.execute("CREATE TABLE IF NOT EXISTS blobs (id TEXT, data BLOB)")
    existing_meta = conn.execute("SELECT COUNT(*) FROM meta").fetchone()[0]
    if existing_meta == 0:
        meta_json = json.dumps({"name": user_text, "createdAt": 1764590400000}).encode("utf-8").hex()
        conn.execute("INSERT INTO meta(key, value) VALUES ('0', ?)", (meta_json,))
        # Seed binary DAG header, system blob, and <user_info> blob that both parsers must skip.
        conn.execute("INSERT INTO blobs(id, data) VALUES (?, ?)", ("bin-0", b"\x01\x02dag-header"))
        conn.execute(
            "INSERT INTO blobs(id, data) VALUES (?, ?)",
            ("sys-0", json.dumps({"role": "system", "content": "HUGE SYSTEM PROMPT"}).encode("utf-8")),
        )
        conn.execute(
            "INSERT INTO blobs(id, data) VALUES (?, ?)",
            ("uinfo-0", json.dumps({"role": "user", "content": "<user_info>\nos: linux\n</user_info>"}).encode("utf-8")),
        )
    idx = conn.execute("SELECT COUNT(*) FROM blobs").fetchone()[0]
    conn.execute(
        "INSERT INTO blobs(id, data) VALUES (?, ?)",
        (f"u-{idx}", json.dumps({"role": "user", "content": f"<user_query>\n{user_text}\n</user_query>"}).encode("utf-8")),
    )
    conn.execute(
        "INSERT INTO blobs(id, data) VALUES (?, ?)",
        (f"a-{idx + 1}", json.dumps({"role": "assistant", "content": [{"type": "text", "text": assistant_text}]}).encode("utf-8")),
    )
    conn.commit()
    conn.close()


# Emit a non-JSON line to exercise resilient NDJSON parsing.
sys.stdout.write("[cursor-fixture] non-json diagnostic line\n")
sys.stdout.flush()
emit({"type": "system", "subtype": "init", "session_id": sid})

if prompt == "SLOW_CANCEL":
    def on_term(*_args):
        with Path("/scratch/cursor-cancel.log").open("a") as f:
            f.write(f"CANCELLED:{sid}\n")
        os._exit(143)

    signal.signal(signal.SIGTERM, on_term)
    emit({"type": "assistant", "message": {"content": [{"type": "text", "text": "working..."}]}})
    time.sleep(10.0)
    sys.exit(0)

if prompt == "CLOSE_STDOUT_LINGER":
    def on_term(*_args):
        with Path("/scratch/cursor-cancel.log").open("a") as f:
            f.write(f"CANCELLED_EOF:{sid}\n")
        os._exit(143)

    signal.signal(signal.SIGTERM, on_term)
    emit({"type": "assistant", "message": {"content": [{"type": "text", "text": "eof-then-linger"}]}})
    try:
        sys.stdout.flush()
        sys.stdout.close()
    except OSError:
        pass
    try:
        os.close(1)
    except OSError:
        pass
    time.sleep(10.0)
    sys.exit(0)

if prompt == "FAIL_NONZERO":
    emit({"type": "assistant", "message": {"content": [{"type": "text", "text": "before fail"}]}})
    sys.stderr.write("fixture cursor stderr failure\n")
    sys.stderr.flush()
    sys.exit(1)

if prompt == "PROBE_SPEC":
    spec_url = os.environ.get("PPM_SPEC_URL")
    spec_token = os.environ.get("PPM_SPEC_TOKEN")
    if not spec_url or not spec_token:
        reply = "SPEC_ENV:ABSENT"
    else:
        body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}).encode("utf-8")
        req = urllib.request.Request(
            spec_url,
            data=body,
            headers={
                "Content-Type": "application/json",
                "Accept": "application/json, text/event-stream",
                "Authorization": f"Bearer {spec_token}",
            },
            method="POST",
        )
        try:
            with urllib.request.urlopen(req, timeout=5) as resp:
                parsed = json.loads(resp.read().decode("utf-8"))
                tools = sorted(t.get("name", "") for t in (parsed.get("result") or {}).get("tools") or [])
                reply = f"SPEC_ENV:PRESENT:{resp.status}:{','.join(tools)}"
        except urllib.error.HTTPError as e:
            reply = f"SPEC_ENV:HTTP_{e.code}"
        except Exception as e:
            reply = f"SPEC_ENV:ERR_{type(e).__name__}"
    emit({"type": "assistant", "message": {"content": [{"type": "text", "text": reply}]}})
    emit({"type": "result", "result": reply})
    write_store_db(sid, prompt, reply)
    sys.exit(0)

if prompt == "HELLO":
    reply = f"Cursor reply resume={str(bool(resume_sid)).lower()} model={model or 'none'} force={str(force).lower()} prompt={prompt}"
    emit(
        {
            "type": "assistant",
            "message": {
                "content": [
                    {"type": "reasoning", "text": "cursor thinking"},
                    {"type": "tool-call", "toolName": "ApplyPatch", "args": {"file": "a.txt"}, "toolCallId": "cur-tc-1"},
                    {"type": "text", "text": reply},
                ]
            },
        }
    )
    emit({"type": "result", "result": reply})
    write_store_db(sid, prompt, reply)
    sys.exit(0)

reply = f"Cursor reply resume={str(bool(resume_sid)).lower()} sid={sid} model={model or 'none'} force={str(force).lower()} prompt={prompt}"
emit({"type": "assistant", "message": {"content": [{"type": "text", "text": reply}]}})
emit({"type": "result", "result": reply})
write_store_db(sid, prompt, reply)
sys.exit(0)
