#!/usr/bin/python3
"""A scripted stdio peer for notifications that need deterministic ordering."""
import json, sys, uuid, os
from pathlib import Path
assert os.environ["CODEX_HOME"] == "/scratch/codex"
thread = None
turn = None
scenario = None
def emit(frame):
    print(json.dumps(frame),flush=True)
def notice(method,params):
    emit({"method":method,"params":dict(threadId=thread,**params)})
def done():
    notice("turn/completed",{"turn":{"id":turn,"status":"completed","items":[],"error":None}})
for line in sys.stdin:
    frame=json.loads(line)
    method=frame.get("method")
    p=frame.get("params",{})
    i=frame.get("id")
    if method is None:
        if i=="approval-fixture":
            decision=frame["result"]["decision"]
            if decision=="accept":
                with open(Path.cwd()/"fixture-marker","a") as marker: marker.write("x")
            notice("item/agentMessage/delta",{"delta":decision,"itemId":"answer","turnId":turn})
            done()
        continue
    if i is None: continue
    def reply(result): emit({"id":i,"result":result})
    if method=="initialize": reply({"userAgent":"ppm-replay","platformFamily":"unix","platformOs":"linux"})
    elif method in ("thread/start","thread/resume"):
        thread=p.get("threadId",str(uuid.uuid4()))
        reply({"thread":{"id":thread,"turns":[],"cwd":str(Path.cwd())},"model":"fixture","reasoningEffort":"low"})
    elif method=="turn/start":
        turn=str(uuid.uuid4())
        scenario=" ".join(part.get("text","") for part in p["input"]).strip()
        reply({"turn":{"id":turn,"status":"inProgress","items":[]}})
        notice("turn/started",{"turn":{"id":turn,"status":"inProgress","items":[]}})
        if scenario.endswith("approval fixture"):
            emit({"id":"approval-fixture","method":"item/commandExecution/requestApproval","params":{"threadId":thread,"turnId":turn,"itemId":"marker","command":"printf fixture","cwd":str(Path.cwd()),"reason":"fixture decision"}})
        elif scenario.endswith("routing fixture"):
            emit({"method":"item/agentMessage/delta","params":{"threadId":str(uuid.uuid4()),"itemId":"foreign","turnId":turn,"delta":"foreign-thread"}})
            notice("error",{"willRetry":True,"error":{"message":"Retry fixture"}})
            child=str(uuid.uuid4())
            for m,k in [("item/started","started"),("item/completed","completed")]:
                notice(m,{"item":{"type":"subAgentActivity","id":k,"agentThreadId":child,"agentPath":"/root/fixture","kind":k},"turnId":turn})
            notice("item/agentMessage/delta",{"delta":"right thread","itemId":"a","turnId":turn})
            done()
        else:
            notice("item/agentMessage/delta",{"delta":"open turn","itemId":"a","turnId":turn})
    elif method=="turn/steer":
        assert p["expectedTurnId"]==turn
        reply({"turnId":turn})
        notice("item/agentMessage/delta",{"delta":" steered","itemId":"a","turnId":turn})
        done()
    elif method=="turn/interrupt":
        assert p["turnId"]==turn
        reply({})
        notice("turn/completed",{"turn":{"id":turn,"status":"interrupted","items":[]}})
    elif method=="skills/list":reply({"data":[]})
    elif method=="account/read":reply({"account":None,"requiresOpenaiAuth":False})
    else:reply({})
