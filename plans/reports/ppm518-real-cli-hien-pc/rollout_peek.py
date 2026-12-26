"""Summarise a Codex rollout: event kinds, call names, errors; count token-looking strings without printing them."""
import json, sys, re

path = sys.argv[1]
raw = open(path, encoding="utf-8", errors="replace").read()
print("Bearer occurrences:", raw.count("Bearer "), "| _MCP_TOKEN occurrences:", raw.count("_MCP_TOKEN"),
      "| PPM_CHAT_TOKEN name occurrences:", raw.count("PPM_CHAT_TOKEN"))
for line in raw.splitlines():
    try:
        rec = json.loads(line)
    except ValueError:
        continue
    p = rec.get("payload") or {}
    kind = f"{rec.get('type')}/{p.get('type')}"
    detail = ""
    if p.get("type") in ("function_call", "custom_tool_call", "local_shell_call"):
        detail = f"{p.get('name')} {str(p.get('arguments') or p.get('input') or '')[:160]}"
    elif p.get("type") in ("function_call_output", "custom_tool_call_output"):
        out = p.get("output")
        detail = str(out)[:220]
    elif p.get("type") in ("message", "agent_message", "error", "turn_aborted", "task_complete", "stream_error"):
        detail = re.sub(r"\s+", " ", json.dumps(p.get("content") or p.get("message") or p))[:300]
    print(kind, detail.replace("\n", " "))
