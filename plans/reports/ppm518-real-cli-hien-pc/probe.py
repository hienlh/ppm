"""Drive the scratch PPM on port 8521 with a real CLI chat and print what the chat's shell and tools saw.

Reads the SCRATCH server's token from its own database under D:\\ppm-wt\\ppm518-scratch\\rust (never a live PPM home),
and never prints it. The chat is asked to print variable NAMES only, never values.
Usage: python -I probe.py <claude|codex> <project> [title]
"""
import json, sqlite3, sys, time, urllib.request, urllib.error, os

BASE = "http://127.0.0.1:8521"
DB = r"D:\ppm-wt\ppm518-scratch\rust\ppm-rs.db"
provider, project = sys.argv[1], sys.argv[2]
title = sys.argv[3] if len(sys.argv) > 3 else f"probe-{provider}"
with sqlite3.connect(f"file:{DB}?mode=ro", uri=True) as db:
    TOKEN = db.execute("SELECT token FROM auth").fetchone()[0]


def call(method, path, body=None):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(BASE + path, data=data, method=method,
                                 headers={"Authorization": "Bearer " + TOKEN, "Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            raw = r.read().decode("utf-8", "replace")
            return r.status, (json.loads(raw) if raw.strip().startswith(("{", "[")) else raw)
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode("utf-8", "replace")[:300]


if project != "__assistant__":
    print("tools on:", call("PUT", "/api/settings/ai", {"ppm_tools": {"list_tabs": True, "run_in_terminal": True, "read_terminal": True}})[0])
    print("project:", call("POST", "/api/projects", {"name": project, "path": r"D:\ppm-wt\ppm518-scratch\alpha"})[0])
st, created = call("POST", f"/api/project/{project}/chat/sessions", {"providerId": provider, "title": title})
print("session:", st)
sid = created["data"]["id"] if isinstance(created, dict) and created.get("data") else None
if not sid:
    print(created)
    sys.exit(1)
print("sid:", sid)

ps_names = "Get-ChildItem env: | Where-Object { $_.Name -like 'PPM_*' -or $_.Name -like '*_MCP_TOKEN' } | ForEach-Object Name"
sh_names = "env | cut -d= -f1 | grep -E '^PPM_|_MCP_TOKEN$' | sort"
steps = [
    "Do exactly these steps and nothing else. Never print the value of any environment variable.",
    f"1. In your shell, print only the NAMES of environment variables that start with PPM_ or end with _MCP_TOKEN. "
    f"In PowerShell: {ps_names}  In bash: {sh_names}",
]
if project == "__assistant__":
    steps.append('2. Call the PPM Assistant tool settings_get with {"key": "theme"} and report only whether it answered.')
else:
    steps += [
        "2. Call the tool list_tabs.",
        "3. Call the tool run_in_terminal with the command: "
        "if ($env:PPM_CHAT_TOKEN) { 'chat-token: set' } else { 'chat-token: unset' }",
        "4. Call read_terminal for that terminal and report what it shows.",
    ]
steps.append("Then reply with one short line per step.")
st, sent = call("POST", f"/api/project/{project}/chat/sessions/{sid}/messages",
                {"content": "\n".join(steps), "permissionMode": "bypassPermissions"})
print("sent:", st, str(sent)[:200])

deadline = time.time() + 600
last = None
while time.time() < deadline:
    time.sleep(10)
    st, hist = call("GET", f"/api/project/{project}/chat/sessions/{sid}/messages")
    text = json.dumps(hist)
    if text == last and '"role": "assistant"' in text:
        break
    last = text
msgs = hist.get("data", hist) if isinstance(hist, dict) else hist
if isinstance(msgs, dict):
    msgs = msgs.get("messages", [])
for m in msgs if isinstance(msgs, list) else []:
    for b in (m.get("content") if isinstance(m.get("content"), list) else [{"type": "text", "text": m.get("content")}]):
        if not isinstance(b, dict):
            continue
        kind = b.get("type")
        if kind == "tool_use":
            print("TOOL", b.get("name"))
        elif kind == "tool_result":
            c = b.get("content")
            c = c if isinstance(c, str) else json.dumps(c)
            print("  RESULT", c.replace("\n", " | ")[:400])
        elif kind == "text" and m.get("role") == "assistant" and b.get("text"):
            print("SAY", str(b.get("text")).replace("\n", " | ")[:600])
print("mcp-config dir:", sorted(os.listdir(r"D:\ppm-wt\ppm518-scratch\rust\claude-cli-mcp"))
      if os.path.isdir(r"D:\ppm-wt\ppm518-scratch\rust\claude-cli-mcp") else "absent")
