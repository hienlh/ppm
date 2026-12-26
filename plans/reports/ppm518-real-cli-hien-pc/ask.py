"""Send one message to an existing scratch chat and print the assistant's reply text. Never prints the token."""
import json, sqlite3, sys, time, urllib.request

BASE = "http://127.0.0.1:8521"
with sqlite3.connect(r"file:D:\ppm-wt\ppm518-scratch\rust\ppm-rs.db?mode=ro", uri=True) as db:
    TOKEN = db.execute("SELECT token FROM auth").fetchone()[0]
project, sid, text = sys.argv[1], sys.argv[2], sys.argv[3]


def call(method, path, body=None):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(BASE + path, data=data, method=method,
                                 headers={"Authorization": "Bearer " + TOKEN, "Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=60) as r:
        return json.loads(r.read().decode("utf-8", "replace"))


before = len(call("GET", f"/api/project/{project}/chat/sessions/{sid}/messages")["data"]["messages"])
call("POST", f"/api/project/{project}/chat/sessions/{sid}/messages", {"content": text, "permissionMode": "bypassPermissions"})
for _ in range(60):
    time.sleep(5)
    msgs = call("GET", f"/api/project/{project}/chat/sessions/{sid}/messages")["data"]["messages"]
    new = msgs[before:]
    said = [m for m in new if m.get("role") == "assistant"]
    if said and all(isinstance(m.get("content"), (str, list)) for m in said) and len(new) >= 2:
        time.sleep(5)
        msgs = call("GET", f"/api/project/{project}/chat/sessions/{sid}/messages")["data"]["messages"]
        for m in msgs[before:]:
            c = m.get("content")
            if isinstance(c, list):
                for b in c:
                    if isinstance(b, dict) and b.get("type") == "text" and m.get("role") == "assistant":
                        print("SAY", b.get("text", "").replace("\n", " | ")[:1200])
                    elif isinstance(b, dict) and b.get("type") == "tool_use":
                        print("TOOL", b.get("name"))
            elif m.get("role") == "assistant":
                print("SAY", str(c).replace("\n", " | ")[:1200])
        break
