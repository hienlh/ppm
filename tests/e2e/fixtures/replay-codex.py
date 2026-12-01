#!/usr/bin/python3
"""A scripted stdio peer for notifications that need deterministic ordering."""
import json, sys, uuid, os
from pathlib import Path
assert os.environ["CODEX_HOME"] == "/scratch/codex"
thread = None
turn = None
scenario = None
limits = {"primary":{"usedPercent":25,"windowDurationMins":300,"resetsAt":1700000000},
          "secondary":{"usedPercent":50,"windowDurationMins":10080,"resetsAt":1700000000000},"planType":"plus"}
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
        config=p.get("config") or {}
        thread=p.get("threadId",str(uuid.uuid4()))
        if method=="thread/resume": (Path.cwd()/"resumed-thread").write_text(thread)
        reply({"thread":{"id":thread,"turns":[],"cwd":str(Path.cwd())},"model":"fixture","reasoningEffort":"low"})
    elif method=="turn/start":
        turn=str(uuid.uuid4())
        scenario=" ".join(part.get("text","") for part in p["input"]).strip()
        reply({"turn":{"id":turn,"status":"inProgress","items":[]}})
        notice("turn/started",{"turn":{"id":turn,"status":"inProgress","items":[]}})
        if scenario.endswith("queue fixture"):
            notice("item/agentMessage/delta",{"delta":"queue open","itemId":"a","turnId":turn})
            import time
            time.sleep(0.4)
            done()
        elif scenario.endswith("queued followup"):
            notice("item/agentMessage/delta",{"delta":"queued answer","itemId":"b","turnId":turn})
            done()
        elif scenario.endswith("death fixture"):
            # The real CLI persists session_meta before streaming. TS verifies its cwd on resume.
            folder=Path(os.environ["CODEX_HOME"])/"sessions/2026/01/01"
            folder.mkdir(parents=True,exist_ok=True)
            rollout=folder/f"rollout-2026-01-01T00-00-00-{thread}.jsonl"
            rollout.write_text(json.dumps({"type":"session_meta","timestamp":"2026-01-01T00:00:00Z","payload":{"id":thread,"cwd":str(Path.cwd()),"timestamp":"2026-01-01T00:00:00Z"}})+"\n")
            with rollout.open("a") as out:
                for role, content in [("user_message","death fixture"),("agent_message","waiting for kill")]:
                    print(json.dumps({"type":"event_msg","timestamp":"2026-01-01T00:00:01Z","payload":{"type":role,"message":content}}),file=out)
            (Path.cwd()/"child.pid").write_text(str(os.getpid()))
            notice("item/agentMessage/delta",{"delta":"waiting for kill","itemId":"a","turnId":turn})
        elif scenario.endswith("recovered fixture"):
            notice("item/agentMessage/delta",{"delta":"recovered","itemId":"b","turnId":turn})
            done()
        elif "paired new child" in scenario and "<ppm-from-session-v1>" in scenario:
            import urllib.request
            metadata=scenario.split("<ppm-from-session-v1>")[-1].split("</ppm-from-session-v1>")[0].strip().splitlines()
            parent=json.loads(metadata[-1])["sessionId"]
            sessions=config["mcp_servers.ppm_sessions"]
            req=urllib.request.Request(sessions["url"],data=json.dumps({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"send_to_session","arguments":{"session_id":parent,"message":"paired child reply"}}}).encode(),headers={"Content-Type":"application/json","Authorization":"Bearer "+os.environ[sessions["bearer_token_env_var"]]})
            (Path.cwd()/"spawned-thread").write_text(thread)
            with urllib.request.urlopen(req,timeout=5) as response:
                sent=json.loads(json.load(response)["result"]["content"][0]["text"])
                assert sent["delivered"]=="inserted"
            notice("item/agentMessage/delta",{"delta":"child receipt","itemId":"c","turnId":turn})
            done()
        elif "paired third party" in scenario and "<ppm-from-session-v1>" in scenario:
            import time, urllib.request
            for _ in range(200):
                if (Path.cwd()/"child-holding").exists(): break
                time.sleep(0.025)
            assert (Path.cwd()/"child-holding").exists()
            parent=json.loads(scenario.split("<ppm-from-session-v1>")[-1].split("</ppm-from-session-v1>")[0].strip().splitlines()[-1])["sessionId"]
            sessions=config["mcp_servers.ppm_sessions"]
            message={"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"send_to_session","arguments":{"session_id":parent,"message":"third party update"}}}
            req=urllib.request.Request(sessions["url"],data=json.dumps(message).encode(),headers={"Content-Type":"application/json","Authorization":"Bearer "+os.environ[sessions["bearer_token_env_var"]]})
            with urllib.request.urlopen(req,timeout=5) as response:
                result=json.load(response)["result"]
                assert not result.get("isError"),result
            done()
        elif "paired hold the child" in scenario and "<ppm-from-session-v1>" in scenario:
            import time
            (Path.cwd()/"child-holding").touch()
            for _ in range(300):
                if (Path.cwd()/"parent-interrupted").exists(): break
                time.sleep(0.025)
            assert (Path.cwd()/"parent-interrupted").exists()
            done()
        elif "paired collab delivery" in scenario and "<ppm-from-session-v1>" in scenario:
            metadata=scenario.split("<ppm-from-session-v1>")[-1].split("</ppm-from-session-v1>")[0].strip().splitlines()
            ref=json.loads(metadata[-1])
            assert ref["projectName"]=="controls" and ref["providerId"]=="codex"
            assert "not the user" in metadata[0]
            (Path.cwd()/"delivery-provenance").write_text(ref["sessionId"])
            notice("item/agentMessage/delta",{"delta":"collab receipt","itemId":"r","turnId":turn})
            done()
        elif scenario.endswith("approval fixture") or ("paired child needs approval" in scenario and "<ppm-from-session-v1>" in scenario):
            emit({"id":"approval-fixture","method":"item/commandExecution/requestApproval","params":{"threadId":thread,"turnId":turn,"itemId":"marker","command":"printf fixture","cwd":str(Path.cwd()),"reason":"fixture decision"}})
        elif scenario.endswith("specs fixture"):
            import urllib.request
            server=config["mcp_servers.ppm_specs"]
            assert server["bearer_token_env_var"] == "PPM_SPECS_MCP_TOKEN"
            assert {"spec_create","spec_status"} <= set(server["enabled_tools"])
            headers={"Content-Type":"application/json","Authorization":"Bearer "+os.environ["PPM_SPECS_MCP_TOKEN"]}
            def advertised(server,headers):
                req=urllib.request.Request(server["url"],data=json.dumps({"jsonrpc":"2.0","id":10,"method":"tools/list"}).encode(),headers=headers)
                with urllib.request.urlopen(req,timeout=5) as response:
                    return {x["name"]:x for x in json.load(response)["result"]["tools"]}
            specs=advertised(server,headers)
            specs.pop("spec_open_design",None)
            # The two private peers share /scratch only inside this disposable run.
            record=Path("/scratch/paired-spec-definitions")
            if server["url"].split(":")[-1].startswith("8303/"):
                record.write_text(json.dumps(specs,sort_keys=True))
            else:
                assert json.loads(record.read_text())==specs
            try:
                sessions=config["mcp_servers.ppm_sessions"]
                assert "session_status" in sessions["enabled_tools"]
                session_headers={"Content-Type":"application/json","Authorization":"Bearer "+os.environ[sessions["bearer_token_env_var"]]}
                session_defs=advertised(sessions,session_headers)
                defs={n:session_defs[n] for n in ["send_to_session","session_status","create_session"]}
                record=Path("/scratch/paired-session-definitions")
                if sessions["url"].split(":")[-1].startswith("8303/"):
                    record.write_text(json.dumps(defs,sort_keys=True))
                else:
                    assert json.loads(record.read_text())==defs
                for arguments, expected_error in [({},False),({"session_ids":["bad!"]},True),({"session_ids":[thread]},True)]:
                    message={"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"session_status","arguments":arguments}}
                    wire=json.dumps(message).encode()
                    req=urllib.request.Request(sessions["url"],data=wire,headers=session_headers)
                    with urllib.request.urlopen(req,timeout=5) as response:
                        result=json.load(response)["result"]
                        assert bool(result.get("isError")) == expected_error
                        assert json.loads(result["content"][0]["text"])["sessions"] == []
                foreign=(Path.cwd()/"foreign-peer").read_text()
                message["params"]["arguments"]={"session_ids":[foreign]}
                req=urllib.request.Request(sessions["url"],data=json.dumps(message).encode(),headers=session_headers)
                with urllib.request.urlopen(req,timeout=5) as response:
                    result=json.load(response)["result"]
                    assert result["isError"]
                    refused=json.loads(result["content"][0]["text"])
                    assert refused=={"sessions":[],"errors":[foreign+": That session belongs to another project; the session tools reach your own project only."]}
                peer=(Path.cwd()/"status-peer").read_text()
                message["params"]["arguments"]={"session_ids":[peer]}
                req=urllib.request.Request(sessions["url"],data=json.dumps(message).encode(),headers=session_headers)
                with urllib.request.urlopen(req,timeout=5) as response:
                    status=json.loads(json.load(response)["result"]["content"][0]["text"])["sessions"][0]
                    assert status["sessionId"]==peer and status["phase"]=="idle"
                    assert status["providerId"]=="codex" and status["lastAssistantText"]=="accept"
                    assert status["updatedAt"] and status["waitingFor"] is None
                send={"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"send_to_session","arguments":{"session_id":peer,"message":"paired collab delivery","wait":True}}}
                denied=dict(send,params={"name":"send_to_session","arguments":{"session_id":peer,"message":"do not deliver this fixture message"}})
                req=urllib.request.Request(sessions["url"],data=json.dumps(denied).encode(),headers=session_headers)
                with urllib.request.urlopen(req,timeout=8) as response:
                    refusal=json.load(response)["result"]
                    assert refusal["isError"] and "The user said no" in refusal["content"][0]["text"]
                request=urllib.request.Request(sessions["url"],data=json.dumps(send).encode(),headers=session_headers)
                with urllib.request.urlopen(request,timeout=12) as response:
                    delivered=json.loads(json.load(response)["result"]["content"][0]["text"])
                    assert delivered["delivered"]=="started"
                    assert delivered["reply"]["reason"]=="turn_ended_without_reply"
                    assert delivered["status"]["sessionId"]==peer
                assert (Path.cwd()/"delivery-provenance").read_text()==thread
                create={"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"create_session","arguments":{"title":"Fixture child","task":"paired new child","wait":True}}}
                req=urllib.request.Request(sessions["url"],data=json.dumps(create).encode(),headers=session_headers)
                with urllib.request.urlopen(req,timeout=12) as response:
                    output=json.load(response)["result"]
                    assert not output.get("isError")
                    child=json.loads(output["content"][0]["text"])
                    assert child["title"]=="Fixture child" and child["providerId"]=="codex"
                    assert child["status"]["spawnedBy"]==thread and child["status"]["depth"]==1
                    assert child["reply"]["replied"] and child["reply"]["text"]=="paired child reply"
                    assert child["status"]["sessionId"]==(Path.cwd()/"spawned-thread").read_text()
                for target,body,wait in [(peer,"paired third party",False),(child["status"]["sessionId"],"paired hold the child",True)]:
                    send["params"]["arguments"]={"session_id":target,"message":body,"wait":wait}
                    request=urllib.request.Request(sessions["url"],data=json.dumps(send).encode(),headers=session_headers)
                    with urllib.request.urlopen(request,timeout=10) as response:
                        result=json.loads(json.load(response)["result"]["content"][0]["text"])
                    if wait:
                        interrupted=result["reply"]
                        assert interrupted["reason"]=="interrupted" and interrupted["replied"] is False,interrupted
                        assert interrupted["by"]["kind"]=="session" and interrupted["by"]["sessionId"]==peer,interrupted
                        assert "was not stopped" in interrupted["note"]
                        (Path.cwd()/"parent-interrupted").touch()
                import time
                child_status=dict(send,params={"name":"session_status","arguments":{"session_ids":[child["status"]["sessionId"]]}})
                for _ in range(100):
                    request=urllib.request.Request(sessions["url"],data=json.dumps(child_status).encode(),headers=session_headers)
                    with urllib.request.urlopen(request,timeout=5) as response:
                        status=json.loads(json.load(response)["result"]["content"][0]["text"])["sessions"][0]
                    if status["phase"]=="idle": break
                    time.sleep(0.025)
                assert status["phase"]=="idle",status["phase"]
                send["params"]["arguments"]={"session_id":child["status"]["sessionId"],"message":"paired child needs approval","wait":True}
                request=urllib.request.Request(sessions["url"],data=json.dumps(send).encode(),headers=session_headers)
                with urllib.request.urlopen(request,timeout=10) as response:
                    outcome=json.loads(json.load(response)["result"]["content"][0]["text"])
                    assert outcome["reply"]=={"replied":False,"reason":"waiting_for_user","card":{"kind":"approval","title":"Bash"}}, outcome
                role_args={"title":"Role fixture","task":"paired role child","role":{"title":"Reviewer","rules":"Check fixtures."}}
                req=urllib.request.Request(sessions["url"],data=json.dumps(dict(create,params={"name":"create_session","arguments":role_args})).encode(),headers=session_headers)
                with urllib.request.urlopen(req,timeout=10) as response:
                    result=json.load(response)["result"]
                    assert not result.get("isError"), result
                    agent=json.loads(result["content"][0]["text"])["agent"]
                    assert agent=={"title":"Reviewer","icon":"bot","department":None,"reportsTo":"Team lead"},agent
                try:
                    urllib.request.urlopen(urllib.request.Request(sessions["url"],data=wire,headers=headers),timeout=5)
                    raise AssertionError("sessions endpoint accepted a specs token")
                except urllib.error.HTTPError as error:
                    assert error.code==401
            except Exception as error:
                import traceback
                failure=[frame for frame in traceback.extract_tb(error.__traceback__) if frame.filename==__file__][-1]
                notice("item/agentMessage/delta",{"delta":f"session fixture failed at {failure.lineno}: {type(error).__name__}","itemId":"a","turnId":turn})
                done()
                continue
            for tool,args,expected in [("spec_create",{"title":"Codex plan"},"started in specs/codex-plan/"),("spec_status",{},"Phase: requirements."),("spec_submit",{"phase":"requirements"},"requirements is submitted"),("task_start",{"task":"1"},"Tasks start once every phase is approved"),("task_done",{"task":"1"},"is not running"),("suite_check",{},"There is no approved suite command"),("task_red",{"task":"1"},"there is no red step"),("task_green",{"task":"1"},"not waiting for its green check"),("spec_run_sessions",{},"Approve requirements first.")]:
                body={"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":args}}
                req=urllib.request.Request(server["url"],data=json.dumps(body).encode(),headers=headers)
                with urllib.request.urlopen(req,timeout=5) as response:
                    result=json.load(response)["result"]
                    assert expected in result["content"][0]["text"]
            notice("item/agentMessage/delta",{"delta":"spec tools verified","itemId":"a","turnId":turn})
            done()
        elif scenario.endswith("tab tools fixture"):
            # The tab-tools server as the thread was given it: its registration, the token in the environment, tools/list and two
            # calls. The token is kept in the scratch folder (never printed) so the test can show it stops working with the chat.
            import urllib.request
            server=config["mcp_servers.ppm_tabs"]
            port=server["url"].rsplit(":",1)[1].split("/")[0]
            token=os.environ[server["bearer_token_env_var"]]
            Path("/scratch/tab-token-"+port).write_text(token)
            headers={"Content-Type":"application/json","Authorization":"Bearer "+token}
            def rpc(body):
                req=urllib.request.Request(server["url"],data=json.dumps(body).encode(),headers=headers)
                with urllib.request.urlopen(req,timeout=30) as response: return json.load(response)["result"]
            out={"registration":{k:v for k,v in server.items() if k!="url"}}
            out["listed"]=[t["name"] for t in rpc({"jsonrpc":"2.0","id":1,"method":"tools/list"})["tools"]]
            out["calls"]=[]
            for args in ({"path":"src/a.txt"},{"path":"src/a.txt","line":2},{"path":"nope.txt"}):
                result=rpc({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"open_file","arguments":args}})
                out["calls"].append([args,result.get("isError",False),result["content"][0]["text"]])
            notice("item/agentMessage/delta",{"delta":json.dumps(out),"itemId":"a","turnId":turn})
            done()
        elif scenario.endswith("routing fixture"):
            emit({"method":"item/agentMessage/delta","params":{"threadId":str(uuid.uuid4()),"itemId":"foreign","turnId":turn,"delta":"foreign-thread"}})
            notice("error",{"willRetry":True,"error":{"message":"Retry fixture"}})
            notice("account/rateLimits/updated",{"rateLimits":limits})
            notice("thread/tokenUsage/updated",{"tokenUsage":{"last":{"inputTokens":100,"cachedInputTokens":60,"outputTokens":3},"modelContextWindow":1000}})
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
    elif method=="account/rateLimits/read":reply({"rateLimits":limits})
    elif method=="skills/list":reply({"data":[]})
    elif method=="account/read":reply({"account":None,"requiresOpenaiAuth":False})
    else:reply({})
