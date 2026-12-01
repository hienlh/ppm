#!/usr/bin/python3
import json
import os
import pathlib
import sys
import uuid
import time

assert os.environ["HOME"] == "/scratch/home"
key = os.environ.get("ANTHROPIC_API_KEY", "")
labels = {"fixture-alice": "alice", "fixture-bob": "bob"}
label = labels.get(key, "unbound")
args = sys.argv[1:]
session = next((args[args.index(k)+1] for k in ("--session-id", "--resume") if k in args), str(uuid.uuid4()))
def send(frame):
    print(json.dumps(frame), flush=True)
for line in sys.stdin:
    frame = json.loads(line)
    if frame["type"] == "control_request":
        send({"type":"control_response","response":{"subtype":"success","request_id":frame["request_id"],"response":{"commands":[],"models":[],"agents":[],"account":{}}}})
    elif frame["type"] == "user":
        if "pause-account-turn" in json.dumps(frame):
            pathlib.Path("/scratch/turn-started").touch()
            for _ in range(500):
                if pathlib.Path("/scratch/turn-release").exists(): break
                time.sleep(.02)
            else: raise TimeoutError("fixture never released the turn")
        session = frame.get("session_id") or session
        message = {"role":"assistant","model":"fixture","type":"message","id":str(uuid.uuid4()),"content":[{"type":"text","text":label}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}
        answer={"type":"assistant","session_id":session,"message":message,"uuid":str(uuid.uuid4()),"parent_tool_use_id":None}
        base=pathlib.Path(os.environ.get("CLAUDE_CONFIG_DIR","/scratch/home/.claude"))
        assert str(base).startswith("/scratch/")
        slug="".join(c if c.isalnum() else "-" for c in os.getcwd())
        target=base/"projects"/slug/(str(uuid.UUID(session))+".jsonl")
        target.parent.mkdir(parents=True,exist_ok=True)
        with target.open("a") as transcript:
            transcript.write(json.dumps(answer)+"\n")
        send({"type":"stream_event","session_id":session,"uuid":str(uuid.uuid4()),"parent_tool_use_id":None,"event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":label}}})
        send(answer)
        send({"type":"result","subtype":"success","session_id":session,"uuid":str(uuid.uuid4()),"is_error":False,"duration_ms":1,"duration_api_ms":1,"num_turns":1,"result":label,"total_cost_usd":0,"usage":message["usage"],"modelUsage":{},"permission_denials":[]})
