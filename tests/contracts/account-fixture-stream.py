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
account_label = labels.get(key, "unbound")
args = sys.argv[1:]
session = next((args[args.index(k)+1] for k in ("--session-id", "--resume") if k in args), str(uuid.uuid4()))
hooks = []
prompt_hooks = []
def send(frame):
    print(json.dumps(frame), flush=True)
# As the real CLI: a user message keeps the uuid it was sent with in the session's transcript, and one whose uuid the
# session already holds is skipped ("Skipping duplicate user message"), by a CLI that resumed the session too. Kept
# per session beside the transcript, so the history both servers read stays as it was.
uuid_base=pathlib.Path(os.environ.get("CLAUDE_CONFIG_DIR","/scratch/home/.claude"))
assert str(uuid_base).startswith("/scratch/")
def duplicate(frame):
    """Records a user message's uuid under its session; true when the session already had it."""
    if not frame.get("uuid"):
        return False
    held=uuid_base/("user-uuids-"+(frame.get("session_id") or session))
    if held.exists() and frame["uuid"] in held.read_text().split():
        return True
    held.parent.mkdir(parents=True,exist_ok=True)
    with held.open("a") as out:
        out.write(frame["uuid"]+"\n")
    return False
for line in sys.stdin:
    frame = json.loads(line)
    if frame["type"] == "user" and duplicate(frame):
        continue
    if frame["type"] == "control_request":
        if frame["request"].get("subtype") == "initialize":
            hooks = [i for m in (frame["request"].get("hooks") or {}).get("PreToolUse", []) for i in m.get("hookCallbackIds", [])]
            prompt_hooks = [i for m in (frame["request"].get("hooks") or {}).get("UserPromptSubmit", []) for i in m.get("hookCallbackIds", [])]
        send({"type":"control_response","response":{"subtype":"success","request_id":frame["request_id"],"response":{"commands":[],"models":[],"agents":[],"account":{}}}})
    elif frame["type"] == "user":
        if "pause-account-turn" in json.dumps(frame):
            pathlib.Path("/scratch/turn-started").touch()
            for _ in range(500):
                if pathlib.Path("/scratch/turn-release").exists(): break
                time.sleep(.02)
            else: raise TimeoutError("fixture never released the turn")
        session = frame.get("session_id") or session
        label = account_label
        # The trace scenarios get what the real CLI sends at a turn's start: its init message, then the prompt hooks.
        if "trace" in json.dumps(frame["message"]["content"]):
            send({"type":"system","subtype":"init","session_id":session,"uuid":str(uuid.uuid4()),"cwd":os.getcwd(),"tools":[],"mcp_servers":[],"model":"fixture","permissionMode":"default","apiKeySource":"none"})
            content=frame["message"]["content"]
            typed=content if isinstance(content,str) else "\n".join(b.get("text","") for b in content if b.get("type")=="text")
            prompt_id=str(uuid.uuid4())
            for n,hook in enumerate(prompt_hooks):
                send({"type":"control_request","request_id":"fixture-prompt-%d"%n,"request":{"subtype":"hook_callback","callback_id":hook,"input":{"hook_event_name":"UserPromptSubmit","session_id":session,"cwd":os.getcwd(),"prompt_id":prompt_id,"prompt":typed}}})
                for extra in sys.stdin:
                    extra=json.loads(extra)
                    if extra.get("type")=="control_response" and extra["response"].get("request_id")=="fixture-prompt-%d"%n: break
        message = {"role":"assistant","model":"fixture","type":"message","id":str(uuid.uuid4()),"content":[{"type":"text","text":label}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}
        answer={"type":"assistant","session_id":session,"message":message,"uuid":str(uuid.uuid4()),"parent_tool_use_id":None}
        base=pathlib.Path(os.environ.get("CLAUDE_CONFIG_DIR","/scratch/home/.claude"))
        assert str(base).startswith("/scratch/")
        slug="".join(c if c.isalnum() else "-" for c in os.getcwd())
        target=base/"projects"/slug/(str(uuid.UUID(session))+".jsonl")
        target.parent.mkdir(parents=True,exist_ok=True)
        with target.open("a") as transcript:
            transcript.write(json.dumps(answer)+"\n")
        prompt=json.dumps(frame["message"]["content"])
        oauth=os.environ.get("CLAUDE_CODE_OAUTH_TOKEN","")
        retry_once=next((msg for marker,msg in (("fixture-result-overload","Overloaded"),("fixture-result-limit","You've hit your session limit")) if marker in prompt),None)
        seen=base/("retry-"+session)
        if retry_once and not seen.exists():
            seen.touch()
            send({"type":"result","subtype":"error_during_execution","session_id":session,"uuid":str(uuid.uuid4()),"is_error":True,"num_turns":1,"errors":[retry_once]})
            break
        # A rate limit or a server error on the first try only, the way the CLI reports one (an assistant message
        # carrying `error`, closed by a `success` result): a turn with no PPM account waits and tries again (ppm/57).
        once=next((code for marker,code in (("fixture-assistant-rate-once","rate_limit"),("fixture-assistant-overload-once","server_error")) if marker in prompt),None)
        if once and not (base/("once-"+session)).exists():
            (base/("once-"+session)).touch()
            message["content"][0]["text"]="API Error: 429 rate limited" if once=="rate_limit" else "API Error: 529 Overloaded"
            answer["error"]=once
            answer["isApiErrorMessage"]=True
            send(answer)
            send({"type":"result","subtype":"success","session_id":session,"uuid":str(uuid.uuid4()),"is_error":False,"duration_ms":1,"duration_api_ms":1,"num_turns":1,"result":message["content"][0]["text"],"total_cost_usd":0,"usage":message["usage"],"modelUsage":{},"permission_denials":[]})
            continue
        # The follow-up steered into a refused turn is what a retry sends again.
        if "steer-followup" in prompt and "fixture-switch-steer" not in prompt:
            label=account_label+"-followup"
            message["content"][0]["text"]=label
        # One account refused twice in one turn: a 429, then (after the backoff) a 401.
        if "fixture-escalate" in prompt:
            seen=base/("escalate-"+session)
            refusal="API Error: 401 Unauthorized" if seen.exists() else "API Error: 429 rate limited"
            seen.touch()
            send({"type":"result","subtype":"error_during_execution","session_id":session,"uuid":str(uuid.uuid4()),"is_error":True,"num_turns":1,"errors":[refusal]})
            break
        # A retry after the turn has produced output sends the reference's continuation nudge.
        if "Continue from where you left off." in prompt:
            label=account_label+"-continued"
            message["content"][0]["text"]=label
        # Only bob's key gets through: every other credential is refused the same way each time.
        # An attachment the retry carried over.
        if '"type": "image"' in prompt and "fixture-switch-delta" in prompt:
            label=label+"-image"
            message["content"][0]["text"]=label
        # Session-trace scenarios: a turn that ends in an error, and one that waits on an approval and runs a tool.
        if "fixture-trace-error" in prompt:
            send({"type":"result","subtype":"error_during_execution","session_id":session,"uuid":str(uuid.uuid4()),"is_error":True,"num_turns":1,"errors":["fixture boom"]})
            continue
        if "fixture-trace-approval" in prompt:
            # Not a read: Smart approvals run reads without a card (TS 76b70b9d1), and this turn must wait on one.
            tool={"command":"touch fixture"}
            def await_answer(request_id):
                for extra in sys.stdin:
                    extra=json.loads(extra)
                    if extra.get("type")=="control_response" and extra["response"].get("request_id")==request_id:
                        return extra["response"]
                    if extra.get("type")=="control_request":
                        send({"type":"control_response","response":{"subtype":"success","request_id":extra["request_id"],"response":{}}})
                raise SystemExit(0)
            for n,hook in enumerate(hooks):
                send({"type":"control_request","request_id":"fixture-hook-%d"%n,"request":{"subtype":"hook_callback","callback_id":hook,"tool_use_id":"fixture-tool","input":{"hook_event_name":"PreToolUse","session_id":session,"cwd":os.getcwd(),"tool_name":"Bash","tool_input":tool,"tool_use_id":"fixture-tool"}}})
                await_answer("fixture-hook-%d"%n)
            send({"type":"control_request","request_id":"fixture-approval","request":{"subtype":"can_use_tool","tool_name":"Bash","input":tool,"tool_use_id":"fixture-tool"}})
            await_answer("fixture-approval")
            use={"role":"assistant","model":"fixture","type":"message","id":str(uuid.uuid4()),"content":[{"type":"tool_use","id":"fixture-tool","name":"Bash","input":tool}],"stop_reason":"tool_use","usage":{"input_tokens":1,"output_tokens":1}}
            send({"type":"assistant","session_id":session,"message":use,"uuid":str(uuid.uuid4()),"parent_tool_use_id":None})
            send({"type":"user","session_id":session,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"fixture-tool","content":"fixture","is_error":False}]},"uuid":str(uuid.uuid4()),"parent_tool_use_id":None})
        # An MCP tool answers a block array, as Slack's does: the chat must get it as text (ppm/56).
        if "fixture-mcp-blocks" in prompt:
            use={"role":"assistant","model":"fixture","type":"message","id":str(uuid.uuid4()),"content":[{"type":"tool_use","id":"fixture-mcp","name":"mcp__slack__conversations_replies","input":{"channel_id":"C1"}}],"stop_reason":"tool_use","usage":{"input_tokens":1,"output_tokens":1}}
            send({"type":"assistant","session_id":session,"message":use,"uuid":str(uuid.uuid4()),"parent_tool_use_id":None})
            blocks=[{"type":"text","text":"MsgID,UserID\n1,U1"},{"type":"text","text":"two"}]
            send({"type":"user","session_id":session,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"fixture-mcp","content":blocks,"is_error":False}]},"uuid":str(uuid.uuid4()),"parent_tool_use_id":None})
        # ppm/68: an image the API refuses stays in the transcript the CLI replays, so the same refusal comes back on every
        # try until the server takes the image out of the file. `tool`: an oversized image in a tool result (the first strip
        # pass takes it); `attach`: a small attachment (only the last pass, which takes in-range images too); `none`: no
        # image in the transcript, so no pass finds anything to remove. `bare`: as `tool`, but the refusal carries no `error`
        # code, only `isApiErrorMessage` (ppm/79): it is still no progress, so the retry sends the prompt again, not the nudge.
        image_marker=next((m for m in ("fixture-image-tool","fixture-image-attach","fixture-image-none","fixture-image-bare") if m in prompt),None)
        if image_marker:
            import base64, struct
            def png(w,h):
                return base64.b64encode(b"\x89PNG\r\n\x1a\n"+struct.pack(">I",13)+b"IHDR"+struct.pack(">II",w,h)+bytes(12)).decode()
            poisoned=base/("image-poisoned-"+session)
            if image_marker!="fixture-image-none" and not poisoned.exists():
                poisoned.touch()
                if image_marker in ("fixture-image-tool","fixture-image-bare"):
                    held={"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"fixture-img","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":png(2500,100)}}]}]}}
                else:
                    held={"type":"user","message":{"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":png(40,30)}}]}}
                with target.open("a") as transcript:
                    transcript.write(json.dumps(held)+"\n")
            def has_image(node):
                if isinstance(node,dict): return node.get("type")=="image" or any(has_image(v) for k,v in node.items() if k!="toolUseResult")
                if isinstance(node,list): return any(has_image(v) for v in node)
                return False
            replayed=any(has_image(json.loads(line)) for line in target.read_text().splitlines() if line.strip())
            if replayed or image_marker=="fixture-image-none":
                message["content"][0]["text"]="An image in the conversation exceeds the dimension limit for many-image requests (2000px). Start a new session with fewer images."
                if image_marker!="fixture-image-bare": answer["error"]="invalid_request"
                answer["isApiErrorMessage"]=True
                send(answer)
                send({"type":"result","subtype":"success","session_id":session,"uuid":str(uuid.uuid4()),"is_error":False,"duration_ms":1,"duration_api_ms":1,"num_turns":1,"result":message["content"][0]["text"],"total_cost_usd":0,"usage":message["usage"],"modelUsage":{},"permission_denials":[]})
                continue
        # Refused after it wrote text (ppm/200): the CLI that resumes is told to carry on, and first closes out the shell that
        # died with the old one, as below.
        mid=base/("orphan-mid-"+session)
        if mid.exists():
            mid.unlink()
            send({"type":"result","subtype":"success","session_id":session,"uuid":str(uuid.uuid4()),"is_error":False,"duration_ms":0,"duration_api_ms":0,"num_turns":0,"result":"","total_cost_usd":0,"usage":{"input_tokens":0,"output_tokens":0},"modelUsage":{},"permission_denials":[],"origin":{"kind":"task-notification"}})
            label="carried-on"
            message["content"][0]["text"]=label
        elif "fixture-401-orphan-mid" in prompt:
            mid.touch()
            send({"type":"stream_event","session_id":session,"uuid":str(uuid.uuid4()),"parent_tool_use_id":None,"event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"partial "}}})
            message["content"][0]["text"]="partial "
            send(answer)
            send({"type":"result","subtype":"error_during_execution","session_id":session,"uuid":str(uuid.uuid4()),"is_error":True,"num_turns":1,"errors":["API Error: 401 Unauthorized"]})
            break
        switch=next((kind for kind in ("429","401","limit","mid","approval","steer","delta") if "fixture-switch-"+kind in prompt),None)
        if switch and key!="fixture-bob":
            if switch=="delta":
                # Text streamed but never committed as an assistant message: nothing reached the transcript.
                send({"type":"stream_event","session_id":session,"uuid":str(uuid.uuid4()),"parent_tool_use_id":None,"event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"partial "}}})
                send({"type":"result","subtype":"error_during_execution","session_id":session,"uuid":str(uuid.uuid4()),"is_error":True,"num_turns":1,"errors":["API Error: 429 rate limited"]})
                break
            if switch=="approval":
                # Refused while an approval card is open for this turn.
                # As the CLI asks: each PreToolUse hook first, then the permission prompt.
                # Not a read: Smart approvals run reads without a card (TS 76b70b9d1).
                tool={"command":"touch fixture"}
                for n,hook in enumerate(hooks):
                    send({"type":"control_request","request_id":"fixture-hook-%d"%n,"request":{"subtype":"hook_callback","callback_id":hook,"tool_use_id":"fixture-tool","input":{"hook_event_name":"PreToolUse","session_id":session,"cwd":os.getcwd(),"tool_name":"Bash","tool_input":tool,"tool_use_id":"fixture-tool"}}})
                time.sleep(.3)
                send({"type":"control_request","request_id":"fixture-approval","request":{"subtype":"can_use_tool","tool_name":"Bash","input":tool,"tool_use_id":"fixture-tool"}})
                time.sleep(.5)
            if switch=="steer":
                # Refused once a follow-up has been steered into the turn.
                for extra in sys.stdin:
                    extra=json.loads(extra)
                    if extra["type"]=="control_request":
                        send({"type":"control_response","response":{"subtype":"success","request_id":extra["request_id"],"response":{}}})
                    elif extra["type"]=="user":
                        duplicate(extra)
                        break
            if switch in ("approval","steer"):
                send({"type":"result","subtype":"error_during_execution","session_id":session,"uuid":str(uuid.uuid4()),"is_error":True,"num_turns":1,"errors":["API Error: 429 rate limited"]})
                break
            if switch=="mid":
                # Refused after the turn has already shown text: the retry must not repeat the prompt.
                send({"type":"stream_event","session_id":session,"uuid":str(uuid.uuid4()),"parent_tool_use_id":None,"event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"partial "}}})
                message["content"][0]["text"]="partial "
                send(answer)
                send({"type":"result","subtype":"error_during_execution","session_id":session,"uuid":str(uuid.uuid4()),"is_error":True,"num_turns":1,"errors":["API Error: 429 rate limited"]})
                break
            if switch=="limit":
                message["content"][0]["text"]="You've hit your session limit · resets at 10:10am"
                send(answer)
                send({"type":"result","subtype":"error_during_execution","session_id":session,"uuid":str(uuid.uuid4()),"is_error":True,"num_turns":1,"errors":[]})
                continue
            send({"type":"result","subtype":"error_during_execution","session_id":session,"uuid":str(uuid.uuid4()),"is_error":True,"num_turns":1,"errors":["API Error: 401 Unauthorized" if switch=="401" else "API Error: 429 rate limited"]})
            break
        if "fixture-401" in prompt and "fixture-401-rejected" not in prompt and oauth.endswith("-renewed"):
            # The retry's CLI resumes a session whose background shell died with the old CLI: as CLI 2.1.332 does, it
            # first reports that orphaned task in the transcript only, closing it with a result of its own that ran
            # no turn (origin task-notification, num_turns 0), and only then answers the prompt (ppm/62).
            if "fixture-401-orphan" in prompt:
                send({"type":"result","subtype":"success","session_id":session,"uuid":str(uuid.uuid4()),"is_error":False,"duration_ms":0,"duration_api_ms":0,"num_turns":0,"result":"","total_cost_usd":0,"usage":{"input_tokens":0,"output_tokens":0},"modelUsage":{},"permission_denials":[],"origin":{"kind":"task-notification"}})
            label="same-account-renewed"
            message["content"][0]["text"]=label
        elif "fixture-429" in prompt or "fixture-401" in prompt:
            send({"type":"result","subtype":"error_during_execution","session_id":session,"uuid":str(uuid.uuid4()),"is_error":True,"num_turns":1,"errors":["API Error: 401 Unauthorized" if "fixture-401" in prompt else "API Error: 429 rate limited"]})
            break
        elif "fixture-api-refusal" in prompt or "fixture-api-billing" in prompt:
            # An API error the CLI then closes with a `success` result (ppm/57): a refusal arrives as invalid_request
            # with the CLI's own words, a billing error as its code. Neither is retried; the turn ends in error.
            refusal="fixture-api-refusal" in prompt
            message["content"][0]["text"]="Claude Code is unable to respond to this request, which appears to violate our Usage Policy." if refusal else "Credit balance is too low"
            message["stop_reason"]="refusal" if refusal else "stop_sequence"
            answer["error"]="invalid_request" if refusal else "billing_error"
            answer["isApiErrorMessage"]=True
            send(answer)
            send({"type":"result","subtype":"success","session_id":session,"uuid":str(uuid.uuid4()),"is_error":False,"duration_ms":1,"duration_api_ms":1,"num_turns":1,"result":message["content"][0]["text"],"total_cost_usd":0,"usage":message["usage"],"modelUsage":{},"permission_denials":[]})
            continue
        elif "fixture-reset-time" in prompt or "fixture-overloaded" in prompt:
            message["content"][0]["text"]="You've hit your session limit · resets at 10:10am" if "fixture-reset-time" in prompt else "API Error: 529 Overloaded"
            send(answer)
            send({"type":"result","subtype":"error_during_execution","session_id":session,"uuid":str(uuid.uuid4()),"is_error":True,"num_turns":1,"errors":[]})
            continue
        # An answer longer than a trace row may hold, streamed in small deltas: the row keeps its head and length. The
        # emoji sits where the reference's 64 Ki head cuts the row's JSON, between its two UTF-16 halves.
        if "trace-long" in prompt:
            label="a"*(65535-26)+"\U0001F600"+("tail \"y\"\n"*130000)
            message["content"][0]["text"]=label
            for at in range(0,len(label),997):
                send({"type":"stream_event","session_id":session,"uuid":str(uuid.uuid4()),"parent_tool_use_id":None,"event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":label[at:at+997]}}})
        else:
            send({"type":"stream_event","session_id":session,"uuid":str(uuid.uuid4()),"parent_tool_use_id":None,"event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":label}}})
        send(answer)
        send({"type":"result","subtype":"success","session_id":session,"uuid":str(uuid.uuid4()),"is_error":False,"duration_ms":1,"duration_api_ms":1,"num_turns":1,"result":label,"total_cost_usd":0,"usage":message["usage"],"modelUsage":{},"permission_denials":[]})
