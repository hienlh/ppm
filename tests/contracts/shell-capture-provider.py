#!/usr/bin/python3
"""A fake Claude CLI that runs one Bash call per turn through the hook protocol (basic-provider-shell-capture).

The turn's message carries `SHELL:{json}`: the call's id, its command text, the files it writes ([path, text] or
[path, null] to delete) and an optional `commit` message (the files are then committed, as `git commit` in a command
would). The writes are made here, between the PreToolUse and PostToolUse hooks, and only when PreToolUse did not deny.
"""
import json
from pathlib import Path
import re
import subprocess
import sys
import uuid


def send(frame):
    print(json.dumps(frame), flush=True)


def text_of(message):
    content = (message or {}).get("content")
    if isinstance(content, str):
        return content
    return "".join(b.get("text", "") for b in content or [] if isinstance(b, dict))


def hook(event, call, extra=None):
    """Every callback whose matcher takes Bash, in order; False when one denied the call."""
    allowed = True
    for matcher in hooks.get(event, []):
        if not re.fullmatch(matcher.get("matcher") or ".*", "Bash"):
            continue
        for callback in matcher["hookCallbackIds"]:
            request_id = str(uuid.uuid4())
            payload = dict(session_id=session, cwd=str(root), hook_event_name=event, tool_name="Bash",
                           tool_input=dict(command=call["command"]), tool_use_id=call["id"],
                           transcript_path=str(root / "unused.jsonl"), permission_mode="default")
            payload.update(extra or {})
            send(dict(type="control_request", request_id=request_id, request=dict(
                subtype="hook_callback", callback_id=callback, input=payload, tool_use_id=call["id"])))
            while True:
                answer = json.loads(next(sys.stdin))
                response = answer.get("response", {})
                if answer.get("type") == "control_response" and response.get("request_id") == request_id:
                    assert response["subtype"] == "success", response
                    if (response.get("response") or {}).get("hookSpecificOutput", {}).get("permissionDecision") == "deny":
                        allowed = False
                    break
        if not allowed:
            break
    return allowed


hooks = {}
for line in sys.stdin:
    frame = json.loads(line)
    if frame["type"] == "control_request":
        if frame["request"].get("subtype") == "initialize":
            hooks = frame["request"].get("hooks") or {}
        send(dict(type="control_response", response=dict(subtype="success", request_id=frame["request_id"],
                                                         response={"commands": [], "models": [], "agents": [], "account": {}})))
    elif frame["type"] == "user":
        root = Path.cwd()
        assert root.parent == Path("/scratch/provider-shell-capture"), root
        session = frame.get("session_id") or sys.argv[sys.argv.index("--session-id") + 1]
        found = re.search(r"SHELL:(\{.*\})", text_of(frame.get("message")))
        call = json.loads(found.group(1))
        ran = hook("PreToolUse", call)
        if ran:
            for rel, text in call.get("writes", []):
                path = root / rel
                if text is None:
                    path.unlink()
                else:
                    path.write_text(text)
            if call.get("commit"):
                git = ["git", "-c", "user.name=fixture", "-c", "user.email=fixture@example.invalid"]
                subprocess.run(git + ["add", "--"] + [rel for rel, _ in call["writes"]], cwd=root, check=True, capture_output=True)
                subprocess.run(git + ["commit", "-qm", call["commit"]], cwd=root, check=True, capture_output=True)
            hook("PostToolUse", call, {"tool_response": {"stdout": "", "stderr": "", "interrupted": False}})
        send(dict(type="result", subtype="success", session_id=session, uuid=str(uuid.uuid4()),
                  is_error=False, duration_ms=1, duration_api_ms=1, num_turns=1, result="ran" if ran else "denied",
                  total_cost_usd=0, usage={"input_tokens": 1, "output_tokens": 1}, modelUsage={}, permission_denials=[]))
