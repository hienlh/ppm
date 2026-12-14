"""Real Windows executable API smoke; only creates/reads its own temporary database.

python tests/e2e/rules-session-identity-api-smoke.py <exe> <scratch-parent>
No browser, OS input, live data, provider calls, or installed-server restart.
"""
import hashlib
import json
import os
from pathlib import Path
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.request
import uuid

exe = Path(sys.argv[1]).resolve(strict=True)
parent = Path(sys.argv[2]).resolve(strict=True)
out = Path(tempfile.mkdtemp(prefix="ppm308-api-", dir=parent))
home, data, project = [out / name for name in ("home", "rust", "project")]
for folder in (home, data, project):
    folder.mkdir()
with socket.socket() as sock:
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
assert port not in (3210, 8080, 8081)
env = {k: v for k, v in os.environ.items() if not k.upper().startswith("PPM_")}
env.update(HOME=str(home), PPM_RS_HOME=str(data))
log = (out / "server.log").open("wb")
server = subprocess.Popen([str(exe), "__serve__", str(port), "127.0.0.1"], cwd=out,
    env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log,
    creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)
base = f"http://127.0.0.1:{port}"
token = None


def api(path, body=None):
    headers = {"Content-Type": "application/json", "Sec-Fetch-Site": "same-origin"}
    if token:
        headers["Authorization"] = "Bearer " + token
    request = urllib.request.Request(base + path, headers=headers,
        data=None if body is None else json.dumps(body).encode())
    with urllib.request.urlopen(request, timeout=10) as response:
        value = json.load(response)
    assert value.get("ok", True), (path, value.get("error"))
    return value.get("data", value)


try:
    for attempt in range(100):
        try:
            api("/api/health")
            break
        except (OSError, ValueError):
            assert server.poll() is None, "scratch server exited; inspect scratch log"
            time.sleep(0.1)
    else:
        raise AssertionError("scratch server startup timed out")
    db_path = data / "ppm-rs.db"
    assert db_path.parent == data and data.parent == out
    db = sqlite3.connect(db_path)
    token = db.execute("SELECT token FROM auth").fetchone()[0]
    db.execute("INSERT INTO projects(path,name,sort_order) VALUES(?,'identity',0)", (str(project),))
    db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('agent_org',?)", (json.dumps({"enabled": True}),))
    db.commit()
    cases = 0
    for provider in ("claude", "codex"):
        for manager in (False, True):
            for kind in ("self", "reports"):
                for use_thread in (False, True):
                    for action in ("approve", "revert"):
                        old, thread, card = [str(uuid.uuid4()) for _ in range(3)]
                        text = "- Ask before publishing."
                        digest = "b:" + hashlib.sha256(f"{kind}/{old}\0\0{text}".encode()).hexdigest()
                        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?,'identity','Agent','2026-01-01')", (old,))
                        if provider == "codex":
                            db.execute("INSERT INTO codex_sessions(id) VALUES(?)", (old,))
                        if manager:
                            db.execute("INSERT OR REPLACE INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?,?,?,?,'user',1)", (str(project), str(project), old, provider))
                        else:
                            db.execute("INSERT INTO org_members(session_id,provider_id,project_key,title,icon,created_by_kind,created_at,updated_at) VALUES(?,?,?,'Agent','bot','user',1,1)", (old, provider, str(project)))
                        db.execute("INSERT INTO org_rules(scope_kind,scope_id,proposed,pending_hash,updated_at) VALUES(?,?,?,?,1)", (kind, old, text, digest))
                        payload = json.dumps({"rulesHash": digest, "rulesScope": {"kind": kind, "id": old}, "rulesComplete": True})
                        db.execute("INSERT INTO assistant_cards(id,kind,project_key,title,body,payload_json,status,created_at,updated_at) VALUES(?,'rules_change',?,'Rules change waiting','',?,'open',1,1)", (card, str(project), payload))
                        if provider == "codex":
                            db.execute("UPDATE codex_sessions SET thread_id=? WHERE id=?", (thread, old))
                        db.commit()
                        asked = thread if provider == "codex" and use_thread else old
                        review = api(f"/api/assistant/cards/{card}/rules-change")["change"]
                        assert review["waiting"] and not review["baseChanged"]
                        layer = api(f"/api/org/rules/layer?kind={kind}&id={asked}")["detail"]["layer"]
                        assert layer["held"]["hash"] == digest
                        api(f"/api/org/rules/merged?session={asked}")
                        api("/api/org/rules/layer/decision", {"kind": kind, "id": asked, "hash": digest, "action": action})
                        row = db.execute("SELECT accepted,pending_hash FROM org_rules WHERE scope_kind=? AND scope_id=?", (kind, old)).fetchone()
                        assert row == (text if action == "approve" else None, None), row
                        assert db.execute("SELECT status FROM assistant_cards WHERE id=?", (card,)).fetchone()[0] == "answered"
                        cases += 1
    result = {"cases": cases, "passed": cases, "port": port, "scratch": str(out), "binarySha256": hashlib.sha256(exe.read_bytes()).hexdigest()}
    (out / "result.json").write_text(json.dumps(result, indent=2))
    print(json.dumps(result))
    db.close()
finally:
    if server.poll() is None:
        server.terminate()
        server.wait(timeout=15)
    log.close()
