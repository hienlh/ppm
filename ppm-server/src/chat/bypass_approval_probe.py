#!/usr/bin/env python3
"""Fake provider: validate both permission paths; never execute requested tools."""
import json
import pathlib
import sys

scope = json.loads('__SCOPE__')
kind = __KIND__

def send(value):
    print(json.dumps(value), flush=True)

def recv():
    return json.loads(sys.stdin.readline())

init = recv()
callbacks = [callback for hook in init["request"]["hooks"]["PreToolUse"]
             for callback in hook["hookCallbackIds"]]
assert all(name in callbacks for name in ("machine-guard", "approve-write", "hard-limit")), callbacks
send({"type": "control_response", "response": {
    "subtype": "success", "request_id": init["request_id"], "response": {}}})
user = recv()
if scope is None:
    assert sys.argv[sys.argv.index("--permission-mode") + 1] == "bypassPermissions", sys.argv

def hook(rid, callback, tool, data):
    send({"type": "control_request", "request_id": rid, "request": {
        "subtype": "hook_callback", "callback_id": callback, "input": {
            "hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": data}}})
    return recv()["response"]["response"]

if kind in ("machine", "hard-limit"):
    data = {"command": "cargo check -p ppm-server" if kind == "machine" else "gh issue create -t sample -b sample"}
    allowed = hook("ordinary", "approve-write", "Bash", data)
    assert allowed["hookSpecificOutput"]["permissionDecision"] == "allow", allowed
    guarded = hook(f"{kind}-probe", "machine-guard" if kind == "machine" else "hard-limit", "Bash", data)
    assert guarded["hookSpecificOutput"]["permissionDecision"] == "deny", guarded
    pathlib.Path(__MARKER__).write_text("guard still denies the permitted tool")
    send({"type": "result", "subtype": "success", "session_id": user["session_id"],
          "is_error": False, "result": "ok"})
    sys.exit(0)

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
if scope is None:
    data = {"questions": [{"question": "Continue?", "header": "Choice", "options": [
        {"label": "Yes", "description": "Continue"}, {"label": "No", "description": "Stop"}]}]}
    decision = hook("question-hook", "approve-write", "AskUserQuestion", data)
    assert decision == {}, "question hook must defer to can_use_tool"
    send({"type": "control_request", "request_id": "question-card", "request": {
        "subtype": "can_use_tool", "tool_name": "AskUserQuestion", "input": data}})
    answer = recv()["response"]["response"]
    assert answer["behavior"] == "allow", answer
    assert answer["updatedInput"]["answers"] == {"Continue?": "Yes"}, answer
pathlib.Path(__MARKER__).write_text("all tool responses allowed")
send({"type": "result", "subtype": "success", "session_id": user["session_id"],
      "is_error": False, "result": "ok"})
