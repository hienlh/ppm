#!/usr/bin/env python3
"""Fake provider: validate both permission paths; never execute requested tools."""
import json
import pathlib
import sys

scope = json.loads('__SCOPE__')

def send(value):
    print(json.dumps(value), flush=True)

def recv():
    return json.loads(sys.stdin.readline())

init = recv()
send({"type": "control_response", "response": {
    "subtype": "success", "request_id": init["request_id"], "response": {}}})
user = recv()
if scope is None:
    assert sys.argv[sys.argv.index("--permission-mode") + 1] == "bypassPermissions", sys.argv

calls = [
    ("PowerShell", {"command": "ppm342-probe --verify"}),
    ("Skill", {"skill": "ak-engineer:ak-ui-ux-pro-max"}),
    ("Read", {"file_path": "/tmp/ppm342/sample.txt"}),
    ("Grep", {"pattern": "sample", "path": "/tmp/ppm342"}),
    ("Write", {"file_path": "/tmp/ppm342/sample.txt", "content": "sample"}),
    ("ToolSearch", {"query": "sample"}),
]
if scope is not None:
    calls = calls[:2]
for index, (tool, data) in enumerate(calls):
    # Start Skill with fallback to prove that path also persists chat/project choices.
    paths = ["hook", "fallback"] if index == 0 or scope is None else ["fallback", "hook"]
    if scope is not None:
        paths.append(paths[0])
    for attempt, path in enumerate(paths):
        rid = f"{scope or 'bypass'}-{index}-{attempt}"
        request = ({"subtype": "hook_callback", "callback_id": "approve-write", "input": {
            "hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": data}}
            if path == "hook" else {"subtype": "can_use_tool", "tool_name": tool, "input": data})
        send({"type": "control_request", "request_id": rid, "request": request})
        response = recv()["response"]
        assert response["request_id"] == rid, response
        decision = response["response"]
        if path == "hook":
            assert decision["hookSpecificOutput"]["permissionDecision"] == "allow", decision
        else:
            assert decision["behavior"] == "allow", decision
pathlib.Path(__MARKER__).write_text("all tool responses allowed")
send({"type": "result", "subtype": "success", "session_id": user["session_id"],
      "is_error": False, "result": "ok"})
