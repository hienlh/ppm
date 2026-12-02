#!/usr/bin/python3
"""Fake cursor-agent CLI for paired p8-shared-context contract tests.
Captures exact -p prompt argument per session to /scratch/sc-capture-<sid>.jsonl."""
import json
import os
import pathlib
import sys
import uuid

home = pathlib.Path(os.environ["HOME"])
assert str(home).startswith("/scratch/")

argv = sys.argv[1:]
if argv == ["--list-models"]:
    print("auto - Auto  (current, default)")
    sys.exit(0)

resume_sid = None
prompt_raw = ""
i = 0
while i < len(argv):
    a = argv[i]
    if a.startswith("--resume="):
        resume_sid = a.split("=", 1)[1]
    elif a == "-p" and i + 1 < len(argv):
        prompt_raw = argv[i + 1]
        i += 1
    i += 1

sid = resume_sid or str(uuid.uuid4())
capture_path = pathlib.Path(f"/scratch/sc-capture-{sid}.jsonl")
with capture_path.open("a", encoding="utf-8") as f:
    f.write(json.dumps({
        "pid": os.getpid(),
        "provider": "cursor",
        "sessionId": sid,
        "cwd": os.getcwd(),
        "content": prompt_raw,
    }, ensure_ascii=False) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

emit({"type": "system", "subtype": "init", "session_id": sid, "model": "auto"})
emit({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": "cursor-ok"}]}})
emit({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "cursor-ok", "duration_ms": 1})
