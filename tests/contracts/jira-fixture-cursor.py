#!/usr/bin/python3
"""Fixture cursor-agent CLI for paired p10-jira contract tests."""
import hashlib
import json
import os
import re
import sqlite3
import sys
import time
import uuid
from pathlib import Path

home = Path(os.environ["HOME"])
assert str(home).startswith("/scratch/"), f"unexpected HOME: {home}"

argv = sys.argv[1:]

if argv == ["--list-models"]:
    print("auto - Auto  (current, default)")
    print("sonnet-4.5 - Claude 4.5 Sonnet")
    sys.exit(0)

resume_sid = None
prompt_raw = ""
model = None
force = False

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
    elif arg == "-f":
        force = True
    i += 1

prompt = re.sub(r"<ppm-shared-context>[\s\S]*?</ppm-shared-context>\s*", "", prompt_raw).strip()
sid = resume_sid or str(uuid.uuid4())


def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def write_store_db(session_id, user_text, assistant_text):
    cwd_hash = hashlib.md5(os.path.realpath(os.getcwd()).encode("utf-8")).hexdigest()
    db_dir = home / ".cursor" / "chats" / cwd_hash / session_id
    db_dir.mkdir(parents=True, exist_ok=True)
    db_path = db_dir / "store.db"
    conn = sqlite3.connect(str(db_path))
    conn.execute("CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT)")
    conn.execute("CREATE TABLE IF NOT EXISTS blobs (id TEXT, data BLOB)")
    if conn.execute("SELECT COUNT(*) FROM meta").fetchone()[0] == 0:
        meta_json = json.dumps({"name": user_text, "createdAt": 1764590400000}).encode("utf-8").hex()
        conn.execute("INSERT INTO meta(key, value) VALUES ('0', ?)", (meta_json,))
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


# Optional pause before init so a paired resume test can cancel a Cursor debug turn before
# session_migrated deletes the draft id from TS's in-memory sessions Map.
pause_flag = Path("/scratch/cursor-pause-init")
if not resume_sid and pause_flag.exists():
    with Path("/scratch/cursor-init-paused").open("a") as pf:
        pf.write("paused\n")
    for _ in range(300):
        if not pause_flag.exists():
            break
        time.sleep(0.02)
    if Path("/scratch/cursor-abort-init").exists():
        sys.exit(1)

emit({"type": "system", "subtype": "init", "session_id": sid})
reply = f"cursor-debug:resume={str(bool(resume_sid)).lower()}:force={str(force).lower()}:{prompt}"
emit({"type": "assistant", "message": {"content": [{"type": "text", "text": reply}]}})
emit({"type": "result", "result": reply})
write_store_db(sid, prompt, reply)
sys.exit(0)
