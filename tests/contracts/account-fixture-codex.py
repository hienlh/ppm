#!/usr/bin/python3
import http.server
import json
import os
import pathlib
import sys
import threading
import urllib.request
import uuid
import time
from urllib.parse import urlencode

home = pathlib.Path(os.environ.get("CODEX_HOME", "/scratch/home"))
assert str(home).startswith("/scratch/")
auth = home / "auth.json"
lock = threading.Lock()
def send(frame):
    with lock:
        print(json.dumps(frame), flush=True)
def complete():
    auth.write_text(json.dumps({"fixture":"chatgpt"}))
    send({"method":"account/login/completed","params":{"success":True}})
server = None
steer_turn = None
# The MCP servers this app-server's account reports, and which of them the last thread/start or
# thread/resume set to ask: a switch's new app-server must read its own account's config again.
prompt_keys = {}
def account_label():
    label=json.loads(auth.read_text()).get("fixture","") if auth.is_file() else ""
    return {"fixture-next":"next","fixture-full":"full","fixture-room":"room","fixture-reset":"reset","fixture-guard":"guard","fixture-free":"free"}.get(label,"unbound")
for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request.get("method")
    params = request.get("params") or {}
    result = {}
    if method in ("thread/start","thread/resume"):
        thread=params.get("threadId") or str(uuid.uuid4())
        cwd=params.get("cwd") or os.getcwd()
        folder=home/"sessions/2026/01/01"
        folder.mkdir(parents=True,exist_ok=True)
        rollout=folder/("rollout-2026-01-01T00-00-00-"+str(uuid.UUID(thread))+".jsonl")
        if method=="thread/resume" and not rollout.is_file():
            send({"id":request["id"],"error":{"code":-1,"message":"No rollout in chosen account home"}})
            continue
        prompt_keys={k:v for k,v in sorted((params.get("config") or {}).items()) if k.endswith(".default_tools_approval_mode")}
        rollout.write_text(json.dumps({"type":"session_meta","timestamp":"2026-01-01T00:00:00Z","payload":{"id":thread,"cwd":cwd,"timestamp":"2026-01-01T00:00:00Z"}})+"\n")
        # Where the thread's PPM session tools answer, for a fixture that calls them as the model would.
        sessions=(params.get("config") or {}).get("mcp_servers.ppm_sessions")
        if sessions:
            pathlib.Path("/scratch/codex-sessions-"+thread+".json").write_text(json.dumps({"url":sessions["url"],"token":os.environ.get(sessions.get("bearer_token_env_var",""),"")}))
        result={"thread":{"id":thread,"turns":[],"cwd":cwd,"path":str(rollout)},"model":"fixture","reasoningEffort":"low"}
    elif method=="turn/start":
        if "pause-account-turn" in json.dumps(params):
            pathlib.Path("/scratch/turn-started").touch()
            for _ in range(500):
                if pathlib.Path("/scratch/turn-release").exists(): break
                time.sleep(.02)
            else: raise TimeoutError("fixture never released the turn")
        turn=str(uuid.uuid4())
        label=account_label()
        prompt=json.dumps(params.get("input",[]))
        # A refusal returned by turn/start itself rather than as an error notification.
        if "fixture-codex-switch-start" in prompt and label!="next":
            send({"id":request["id"],"error":{"code":-32000,"message":"You have hit your usage limit. Try again in 3 minutes"}})
            continue
        send({"id":request["id"],"result":{"turn":{"id":turn,"status":"inProgress","items":[]}}})
        # The turn waits for a follow-up steered into it; room then refuses, next answers it.
        if "fixture-codex-switch-steer" in prompt:
            send({"method":"turn/started","params":{"threadId":thread,"turn":{"id":turn,"status":"inProgress","items":[]}}})
            steer_turn={"thread":thread,"turn":turn,"label":label}
            continue
        # Only the "next" account gets through a switch scenario.
        switch=next((kind for kind in ("auth","limit","mcp") if "fixture-codex-switch-"+kind in prompt),None)
        if "fixture-codex-auth" in prompt or "fixture-codex-limit" in prompt or (switch and label!="next"):
            auth_error="fixture-codex-auth" in prompt or switch=="auth"
            error={"message":"Reconnecting...","additionalDetails":"401 Unauthorized"} if auth_error else {"message":"You have hit your usage limit. Try again in 3 minutes"}
            # The trace scenarios get the turn/started the real app-server sends before refusing the turn.
            if "trace" in prompt:
                send({"method":"turn/started","params":{"threadId":thread,"turn":{"id":turn,"status":"inProgress","items":[]}}})
            send({"method":"error","params":{"threadId":thread,"turnId":turn,"willRetry":auth_error,"error":error}})
            send({"method":"turn/completed","params":{"threadId":thread,"turn":{"id":turn,"status":"failed","error":error,"items":[]}}})
            continue
        # A turn codex fails at once because the account cannot use the model: no refusal, no retry, nothing answered. The
        # "-bare" turn ends with no error on its turn/completed, so the error notification is the turn's only word.
        if "fixture-codex-model" in prompt:
            error={"message":"400 invalid_request_error: \"The 'gpt-fixture' model is not supported when using Codex with a ChatGPT account.\" code=model_not_found","codexErrorInfo":"other"}
            send({"method":"turn/started","params":{"threadId":thread,"turn":{"id":turn,"status":"inProgress","items":[]}}})
            send({"method":"error","params":{"threadId":thread,"turnId":turn,"willRetry":False,"error":error}})
            failed=None if "fixture-codex-model-bare" in prompt else error
            # The model answers a little after the error, then the turn fails with an error of its own.
            if "fixture-codex-model-then-other" in prompt:
                send({"method":"item/agentMessage/delta","params":{"threadId":thread,"delta":"partial","itemId":"answer","turnId":turn}})
                failed={"message":"stream disconnected before completion","codexErrorInfo":"other"}
            send({"method":"turn/completed","params":{"threadId":thread,"turn":{"id":turn,"status":"failed","error":failed,"items":[]}}})
            continue
        # A fake key in codex's own words: a retry notice over 256 characters the turn recovers from, and a failed turn whose
        # only error is on its turn/completed.
        fake_key="sk-fixtureFAKEtoken0123456789"
        if "fixture-codex-retry-key" in prompt:
            send({"method":"turn/started","params":{"threadId":thread,"turn":{"id":turn,"status":"inProgress","items":[]}}})
            send({"method":"error","params":{"threadId":thread,"turnId":turn,"willRetry":True,"error":{"message":"Reconnecting... 1/5 key "+fake_key+" "+"x"*300}}})
            send({"method":"item/agentMessage/delta","params":{"threadId":thread,"delta":"recovered","itemId":"answer","turnId":turn}})
            send({"method":"turn/completed","params":{"threadId":thread,"turn":{"id":turn,"status":"completed","items":[],"error":None}}})
            continue
        if "fixture-codex-completed-only" in prompt:
            send({"method":"turn/started","params":{"threadId":thread,"turn":{"id":turn,"status":"inProgress","items":[]}}})
            send({"method":"turn/completed","params":{"threadId":thread,"turn":{"id":turn,"status":"failed","error":{"message":"stream lost with key "+fake_key},"items":[]}}})
            continue
        # The model reading a vault item through the thread's session tools, as it would call vault_read mid-turn; the call
        # waits for the user's card. What it was handed is kept for the echo below.
        ask=pathlib.Path("/scratch/vault-request-"+thread+".json")
        if "trace-codex-vault" in prompt and ask.is_file():
            ask=json.loads(ask.read_text())
            tools=json.loads(pathlib.Path("/scratch/codex-sessions-"+thread+".json").read_text())
            body=json.dumps({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"vault_read","arguments":{"items":[ask["item"]],"purpose":"trace fixture"}}}).encode()
            call=urllib.request.Request(tools["url"],data=body,method="POST",headers={"Content-Type":"application/json","Accept":"application/json, text/event-stream","Authorization":"Bearer "+tools["token"]})
            answer=json.loads(urllib.request.urlopen(call,timeout=60).read())["result"]["content"][0]["text"]
            value=answer.rsplit(": ",1)[1].strip()
            pathlib.Path("/scratch/vault-echo-"+thread).write_text("the key is "+value+" and the tag is "+ask["tag"])
        # The model repeating what a tool gave it earlier in the thread.
        echo=pathlib.Path("/scratch/vault-echo-"+thread)
        if "trace-codex-echo" in prompt and echo.is_file():
            label=echo.read_text()
        if "fixture-codex-switch-mcp" in prompt:
            label=label+" "+json.dumps(prompt_keys)
        for event,fields in [("turn/started",{"turn":{"id":turn,"status":"inProgress","items":[]}}),("item/agentMessage/delta",{"delta":label,"itemId":"answer","turnId":turn}),("turn/completed",{"turn":{"id":turn,"status":"completed","items":[],"error":None}})]:
            send({"method":event,"params":{"threadId":thread,**fields}})
        continue
    elif method=="turn/steer" and steer_turn:
        send({"id":request["id"],"result":{"turnId":steer_turn["turn"]}})
        thread,turn,label=steer_turn["thread"],steer_turn["turn"],steer_turn["label"]
        steer_turn=None
        if label!="next":
            error={"message":"You have hit your usage limit. Try again in 3 minutes"}
            send({"method":"error","params":{"threadId":thread,"turnId":turn,"willRetry":False,"error":error}})
            send({"method":"turn/completed","params":{"threadId":thread,"turn":{"id":turn,"status":"failed","error":error,"items":[]}}})
            continue
        steered="steered" if "steer-followup" in json.dumps(params.get("input",[])) else "unknown"
        for event,fields in [("item/agentMessage/delta",{"delta":label+"-"+steered,"itemId":"answer","turnId":turn}),("turn/completed",{"turn":{"id":turn,"status":"completed","items":[],"error":None}})]:
            send({"method":event,"params":{"threadId":thread,**fields}})
        continue
    elif method == "account/login/start":
        if params["type"] == "apiKey":
            assert params["apiKey"].startswith("fixture-")
            auth.write_text(json.dumps({"fixture":params["apiKey"]}))
        elif params["type"] == "chatgptDeviceCode":
            result = {"userCode":"DEMO-1234","verificationUrl":"https://example.invalid/device"}
            threading.Timer(1.0, complete).start()
        else:
            class Callback(http.server.BaseHTTPRequestHandler):
                def do_GET(self):
                    self.send_response(200)
                    self.end_headers()
                    threading.Timer(0.1, complete).start()
                def log_message(self,*args):
                    pass
            server=http.server.ThreadingHTTPServer(("127.0.0.1",1455),Callback)
            threading.Thread(target=server.serve_forever,daemon=True).start()
            result={"authUrl":"https://auth.openai.com/authorize?"+urlencode({"redirect_uri":"http://localhost:1455/auth/callback","state":"fixture-state"})}
    elif method == "config/read":
        label=account_label()
        result={"config":{"mcp_servers":{label+"_tools":{"command":label+"-mcp"},"ppm_tabs":{"url":"http://127.0.0.1:1/x"}}}}
    elif method == "account/read":
        info=json.loads(auth.read_text()) if auth.is_file() else {}
        result={"account":({"type":"chatgpt","email":"demo@example.invalid","planType":"plus"} if info.get("fixture")=="chatgpt" else {"type":"apiKey"}) if info else None}
    elif method == "model/list":
        # The model list names the login it was read on: an account's label, or "unbound" for the machine's own.
        label=account_label()
        result={"data":[{"id":"model-"+label,"displayName":"Model "+label,"isDefault":True}],"nextCursor":None}
    elif method == "account/rateLimits/read":
        full=auth.is_file() and "fixture-full" in auth.read_text()
        # A weekly-only plan, as codex reports a Business account: one 10080-minute window, no five-hour one. The week
        # started today 00:00 UTC, so in any zone the daily guard counts at most two dates and allows at most 40%: half
        # used is over it on any day, yet under the 95% that would skip the account anyway.
        weekly=auth.is_file() and next((k for k in ("fixture-guard","fixture-free") if k in auth.read_text()),None)
        if weekly:
            resets=(int(time.time()//86400)+7)*86400
            result={"rateLimits":{"secondary":{"usedPercent":50 if weekly=="fixture-guard" else 0,"windowDurationMins":10080,"resetsAt":resets},"planType":"business"}}
            send({"id":request["id"],"result":result})
            continue
        result={"rateLimits":{"primary":{"usedPercent":100 if full else 10,"windowDurationMins":300},"planType":"plus"},
                "rateLimitResetCredits":{"credits":[{"id":"fixture-credit","title":"Full","status":"available"}]}}
    elif method == "account/rateLimitResetCredit/consume":
        auth.write_text(json.dumps({"fixture":"fixture-reset"}))
        result={"outcome":"reset"}
    send({"id":request["id"],"result":result})
