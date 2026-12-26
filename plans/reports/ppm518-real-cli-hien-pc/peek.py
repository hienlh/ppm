"""Print the shape of a scratch chat's history: roles, block types, tool names, short text. Never prints the token."""
import json, sqlite3, sys, urllib.request

BASE = "http://127.0.0.1:8521"
with sqlite3.connect(r"file:D:\ppm-wt\ppm518-scratch\rust\ppm-rs.db?mode=ro", uri=True) as db:
    TOKEN = db.execute("SELECT token FROM auth").fetchone()[0]
project, sid = sys.argv[1], sys.argv[2]
path = sys.argv[3] if len(sys.argv) > 3 else f"/api/project/{project}/chat/sessions/{sid}/messages"
req = urllib.request.Request(BASE + path, headers={"Authorization": "Bearer " + TOKEN})
with urllib.request.urlopen(req, timeout=60) as r:
    body = json.loads(r.read().decode("utf-8", "replace"))
print(json.dumps(body)[:3000])
