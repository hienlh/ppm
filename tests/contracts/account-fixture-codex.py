#!/usr/bin/python3
import http.server
import json
import os
import pathlib
import sys
import threading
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
        rollout.write_text(json.dumps({"type":"session_meta","timestamp":"2026-01-01T00:00:00Z","payload":{"id":thread,"cwd":cwd,"timestamp":"2026-01-01T00:00:00Z"}})+"\n")
        result={"thread":{"id":thread,"turns":[],"cwd":cwd,"path":str(rollout)},"model":"fixture","reasoningEffort":"low"}
    elif method=="turn/start":
        if "pause-account-turn" in json.dumps(params):
            pathlib.Path("/scratch/turn-started").touch()
            for _ in range(500):
                if pathlib.Path("/scratch/turn-release").exists(): break
                time.sleep(.02)
            else: raise TimeoutError("fixture never released the turn")
        turn=str(uuid.uuid4())
        label=json.loads(auth.read_text()).get("fixture","") if auth.is_file() else ""
        label={"fixture-next":"next","fixture-full":"full","fixture-room":"room","fixture-reset":"reset"}.get(label,"unbound")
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
        switch=next((kind for kind in ("auth","limit") if "fixture-codex-switch-"+kind in prompt),None)
        if "fixture-codex-auth" in prompt or "fixture-codex-limit" in prompt or (switch and label!="next"):
            auth_error="fixture-codex-auth" in prompt or switch=="auth"
            error={"message":"Reconnecting...","additionalDetails":"401 Unauthorized"} if auth_error else {"message":"You have hit your usage limit. Try again in 3 minutes"}
            send({"method":"error","params":{"threadId":thread,"turnId":turn,"willRetry":auth_error,"error":error}})
            send({"method":"turn/completed","params":{"threadId":thread,"turn":{"id":turn,"status":"failed","error":error,"items":[]}}})
            continue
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
    elif method == "account/read":
        info=json.loads(auth.read_text()) if auth.is_file() else {}
        result={"account":({"type":"chatgpt","email":"demo@example.invalid","planType":"plus"} if info.get("fixture")=="chatgpt" else {"type":"apiKey"}) if info else None}
    elif method == "account/rateLimits/read":
        full=auth.is_file() and "fixture-full" in auth.read_text()
        result={"rateLimits":{"primary":{"usedPercent":100 if full else 10,"windowDurationMins":300},"planType":"plus"},
                "rateLimitResetCredits":{"credits":[{"id":"fixture-credit","title":"Full","status":"available"}]}}
    elif method == "account/rateLimitResetCredit/consume":
        auth.write_text(json.dumps({"fixture":"fixture-reset"}))
        result={"outcome":"reset"}
    send({"id":request["id"],"result":result})
