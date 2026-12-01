#!/usr/bin/python3
"""Simulate the CLI's Edit execution and hook protocol inside the contract sandbox."""
import json
from pathlib import Path
import re
import sys
import uuid

def send(frame):
    print(json.dumps(frame), flush=True)

def hook(event):
    for matcher in hooks[event]:
        if not re.fullmatch(matcher.get("matcher", ".*"), "Edit"):
            continue
        for callback in matcher["hookCallbackIds"]:
            request_id = str(uuid.uuid4())
            payload = dict(session_id=session, cwd=str(root), hook_event_name=event,
                           tool_name="Edit", tool_input=edit, tool_use_id="fixture-edit",
                           transcript_path=str(root / "unused.jsonl"))
            if event == "PostToolUse":
                payload["tool_response"] = {"success": True}
            send(dict(type="control_request", request_id=request_id, request=dict(
                subtype="hook_callback", callback_id=callback, input=payload, tool_use_id="fixture-edit")))
            while True:
                answer = json.loads(next(sys.stdin))
                response = answer.get("response", {})
                if response.get("request_id") == request_id:
                    assert response["subtype"] == "success", response
                    assert response.get("response", {}).get("hookSpecificOutput", {}).get("permissionDecision") != "deny"
                    break

for line in sys.stdin:
    frame = json.loads(line)
    if frame["type"] == "control_request":
        hooks = frame["request"].get("hooks", {})
        send(dict(type="control_response", response=dict(subtype="success",request_id=frame["request_id"],response={"commands":[],"models":[],"agents":[],"account":{}})))
    elif frame["type"] == "user":
        root = Path.cwd()
        assert root.parent == Path("/scratch/provider-file-capture")
        path = root / "note.txt"
        session = frame.get("session_id") or sys.argv[sys.argv.index("--session-id")+1]
        edit = dict(file_path=str(path),old_string="before",new_string="after")
        hook("PreToolUse")
        assert path.read_text() == "before\n"
        path.write_text("after\n")
        hook("PostToolUse")
        send(dict(type="result",subtype="success",session_id=session,uuid=str(uuid.uuid4()),
                  is_error=False,duration_ms=1,duration_api_ms=1,num_turns=1,result="edited",
                  total_cost_usd=0,usage={"input_tokens":1,"output_tokens":1},modelUsage={},permission_denials=[]))
