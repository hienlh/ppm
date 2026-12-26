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
def server_token(server):
    """PPM hands a server's token in the thread config's `http_headers`, never in the app-server's environment."""
    return server["http_headers"]["Authorization"].split(" ", 1)[1]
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
        thread_params=dict(p)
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
        elif scenario.endswith("takeback fixture"):
            # ppm/48: a turn long enough for a message queued behind it to be taken back.
            notice("item/agentMessage/delta",{"delta":"takeback open","itemId":"a","turnId":turn})
            import time
            time.sleep(1.5)
            done()
        elif scenario.endswith("takeback followup"):
            notice("item/agentMessage/delta",{"delta":"taken answer","itemId":"b","turnId":turn})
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
        elif scenario.endswith("assistant lifecycle fixture"):
            meta_line=json.dumps({"type":"session_meta","timestamp":"2026-01-02T00:00:00Z","payload":{"id":thread,"cwd":str(Path.cwd()),"timestamp":"2026-01-02T00:00:00Z"}})+"\n"
            body_lines="".join(json.dumps({"type":"event_msg","timestamp":"2026-01-02T00:00:01Z","payload":{"type":role,"message":content}})+"\n" for role, content in [("user_message","assistant lifecycle fixture"),("agent_message","assistant codex ok")])
            for base in (Path(os.environ["CODEX_HOME"]), Path(os.environ["HOME"])/".codex"):
                folder=base/"sessions/2026/01/02"
                folder.mkdir(parents=True,exist_ok=True)
                (folder/f"rollout-2026-01-02T00-00-00-{thread}.jsonl").write_text(meta_line+body_lines)
            mcp_keys=sorted(k for k in config.keys() if k.startswith("mcp_servers.") and not k.endswith(".enabled"))
            (Path.cwd()/"assistant-codex-start.json").write_text(json.dumps({
                "sandbox":thread_params.get("sandbox"),
                "approvalPolicy":thread_params.get("approvalPolicy"),
                "model":thread_params.get("model"),
                "effort":p.get("effort"),
                "mcpServers":mcp_keys,
            },sort_keys=True))
            notice("item/agentMessage/delta",{"delta":"assistant codex ok","itemId":"a","turnId":turn})
            done()
        elif scenario.endswith("assistant resume fixture"):
            (Path.cwd()/"resumed-turn-thread").write_text(thread)
            extra="".join(json.dumps({"type":"event_msg","timestamp":"2026-01-02T00:00:02Z","payload":{"type":role,"message":content}})+"\n" for role, content in [("user_message","assistant resume fixture"),("agent_message","assistant codex resumed")])
            for base in (Path(os.environ["CODEX_HOME"]), Path(os.environ["HOME"])/".codex"):
                rollout=base/f"sessions/2026/01/02/rollout-2026-01-02T00-00-00-{thread}.jsonl"
                if rollout.exists():
                    with rollout.open("a") as out: out.write(extra)
            notice("item/agentMessage/delta",{"delta":"assistant codex resumed","itemId":"b","turnId":turn})
            done()
        elif "assistant to ordinary approved" in scenario and "<ppm-from-session-v1>" in scenario:
            metadata=scenario.split("<ppm-from-session-v1>")[-1].split("</ppm-from-session-v1>")[0].strip().splitlines()
            ref=json.loads(metadata[-1])
            assert "Message from PPM Assistant, another AI" in metadata[0], metadata[0]
            assert ref["kind"]=="assistant" and ref["projectName"]=="__assistant__", ref
            (Path.cwd()/"assistant-delivery.json").write_text(json.dumps({"sessionId":ref["sessionId"],"kind":ref["kind"],"projectName":ref["projectName"]},sort_keys=True))
            notice("item/agentMessage/delta",{"delta":"ordinary ack","itemId":"oa","turnId":turn})
            done()
        elif "paired assistant created" in scenario and "<ppm-from-session-v1>" in scenario:
            metadata=scenario.split("<ppm-from-session-v1>")[-1].split("</ppm-from-session-v1>")[0].strip().splitlines()
            ref=json.loads(metadata[-1])
            assert "Message from PPM Assistant, another AI" in metadata[0], metadata[0]
            assert ref["kind"]=="assistant" and ref["projectName"]=="__assistant__", ref
            (Path.cwd()/"assistant-created-thread").write_text(thread)
            notice("item/agentMessage/delta",{"delta":"created ack","itemId":"ca","turnId":turn})
            done()
        elif scenario.endswith("assistant collab fixture"):
            import urllib.request
            try:
                assert "mcp_servers.ppm_assistant" in config, config.keys()
                assert "mcp_servers.ppm_sessions" in config, config.keys()
                for forbidden in ("mcp_servers.ppm_specs","mcp_servers.ppm_db","mcp_servers.ppm_design","mcp_servers.ppm_tabs"):
                    assert forbidden not in config, forbidden
                sessions=config["mcp_servers.ppm_sessions"]
                session_headers={"Content-Type":"application/json","Authorization":"Bearer "+server_token(sessions)}
                def call_tool(name,arguments):
                    wire=json.dumps({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}).encode()
                    req=urllib.request.Request(sessions["url"],data=wire,headers=session_headers)
                    with urllib.request.urlopen(req,timeout=15) as response:
                        return json.load(response)["result"]
                fixture_info=json.loads((Path.cwd()/"assistant-collab-targets.json").read_text())
                mgr_id=fixture_info["managerId"]
                peer_id=fixture_info["peerId"]
                other_assistant=fixture_info["otherAssistantId"]
                # 1. Default session_status lists project managers.
                res=call_tool("session_status",{})
                assert not res.get("isError"), res
                listed=json.loads(res["content"][0]["text"])["sessions"]
                assert [s["sessionId"] for s in listed]==[mgr_id], listed
                # 2. session_status refuses targeting another Assistant session.
                res=call_tool("session_status",{"session_ids":[other_assistant]})
                assert res.get("isError"), res
                refused=json.loads(res["content"][0]["text"])
                assert refused=={"sessions":[],"errors":[other_assistant+": That is a PPM Assistant chat; the session tools never message the Assistant."]}, refused
                # 3. send_to_session to project manager goes without any approval card.
                res=call_tool("send_to_session",{"session_id":mgr_id,"message":"assistant to manager check"})
                assert not res.get("isError"), res
                sent_mgr=json.loads(res["content"][0]["text"])
                assert sent_mgr["delivered"] in ("started","queued"), sent_mgr
                assert sent_mgr["project"]=="controls" and sent_mgr["status"]["sessionId"]==mgr_id, sent_mgr
                # 3b. Duplicate body to the same manager within an hour is refused.
                res=call_tool("send_to_session",{"session_id":mgr_id,"message":"assistant to manager check"})
                assert res.get("isError") and "Already sent:" in res["content"][0]["text"], res
                # 3c. Secret-looking text to manager requires the ordinary approval card (denied here).
                res=call_tool("send_to_session",{"session_id":mgr_id,"message":"manager secret sk-fixture01234567890123456789"})
                assert res.get("isError") and "The message was not sent." in res["content"][0]["text"], res
                # 4. send_to_session to ordinary chat requires card -> denied.
                res=call_tool("send_to_session",{"session_id":peer_id,"message":"assistant to ordinary denied"})
                assert res.get("isError"), res
                assert "The message was not sent." in res["content"][0]["text"] and "The user said no" in res["content"][0]["text"], res
                # 5. send_to_session to ordinary chat -> approved with wait.
                res=call_tool("send_to_session",{"session_id":peer_id,"message":"assistant to ordinary approved","wait":True})
                assert not res.get("isError"), res
                sent_ord=json.loads(res["content"][0]["text"])
                assert sent_ord["delivered"]=="started" and sent_ord["project"]=="controls", sent_ord
                assert sent_ord["reply"]["reason"]=="turn_ended_without_reply", sent_ord
                # 6. create_session without project refuses.
                res=call_tool("create_session",{"title":"Missing","task":"x"})
                assert res.get("isError") and "`project` is required" in res["content"][0]["text"], res
                # 7. create_session targeting __assistant__ refuses.
                res=call_tool("create_session",{"project":"__assistant__","title":"Bad","task":"x"})
                assert res.get("isError") and "The Assistant's own chats are not a project." in res["content"][0]["text"], res
                # 8. create_session in other-controls approved -> user chat (depth 0, spawnedBy null).
                res=call_tool("create_session",{"project":"other-controls","title":"Assistant opened","task":"paired assistant created","provider":"codex","wait":True})
                assert not res.get("isError"), res
                created=json.loads(res["content"][0]["text"])
                assert created["project"]=="other-controls" and created["providerId"]=="codex", created
                assert created["status"]["spawnedBy"] is None and created["status"]["depth"]==0, created
                # 9. create_session manager:true in other-controls approved -> manager created; second call refuses.
                res=call_tool("create_session",{"project":"other-controls","manager":True,"title":"QL other-controls","task":"hello new manager"})
                assert not res.get("isError"), res
                created_mgr=json.loads(res["content"][0]["text"])
                assert created_mgr["project"]=="other-controls" and created_mgr["manager"] is True and created_mgr["providerId"]=="claude", created_mgr
                res=call_tool("create_session",{"project":"other-controls","manager":True,"title":"Again","task":"dup"})
                assert res.get("isError") and "other-controls already has a manager chat" in res["content"][0]["text"], res
                # 10. create_session with role by Assistant reports to the project's manager chat.
                res=call_tool("create_session",{"project":"other-controls","title":"Assistant Scout","task":"paired assistant created","provider":"codex","role":{"title":"Assistant Scout"}})
                assert not res.get("isError"), res
                created_agent=json.loads(res["content"][0]["text"])
                assert created_agent["project"]=="other-controls", created_agent
                assert created_agent["agent"]=={"title":"Assistant Scout","icon":"bot","department":None,"reportsTo":"The project's manager chat"}, created_agent
                notice("item/agentMessage/delta",{"delta":"assistant collab verified","itemId":"ac","turnId":turn})
                done()
            except Exception as error:
                import traceback
                failure=[frame for frame in traceback.extract_tb(error.__traceback__) if frame.filename==__file__][-1]
                notice("item/agentMessage/delta",{"delta":f"assistant collab failed at {failure.lineno}: {type(error).__name__}: {error}","itemId":"ac","turnId":turn})
                done()
        elif "[PPM] News about a chat you asked me to watch" in scenario:
            import urllib.request
            try:
                sessions=config["mcp_servers.ppm_sessions"]
                session_headers={"Content-Type":"application/json","Authorization":"Bearer "+server_token(sessions)}
                def call_tool(name,arguments):
                    wire=json.dumps({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}).encode()
                    req=urllib.request.Request(sessions["url"],data=wire,headers=session_headers)
                    with urllib.request.urlopen(req,timeout=15) as response:
                        return json.load(response)["result"]
                fixture_info=json.loads((Path.cwd()/"assistant-collab-targets.json").read_text())
                mgr_id=fixture_info["managerId"]
                peer_id=fixture_info["peerId"]
                api_base=fixture_info["apiBase"]
                api_headers={"Content-Type":"application/json","Authorization":"Bearer "+fixture_info["apiToken"]}
                def put_assistant_settings(body):
                    req=urllib.request.Request(api_base+"/api/assistant/settings",data=json.dumps(body).encode(),headers=api_headers,method="PUT")
                    with urllib.request.urlopen(req,timeout=10) as response:
                        assert response.status==200
                # 1. Background secret-looking send to manager -> refused without card or delivery.
                res=call_tool("send_to_session",{"session_id":mgr_id,"message":"bg-blocked-marker secret sk-fixture01234567890123456789"})
                assert res.get("isError"), res
                assert res["content"][0]["text"]=="Refused: the message looks like it holds a secret (a key, a token or a password), and nobody is here to approve it. Tell the user instead, without the secret.", res
                # 2. Background send to ordinary chat -> refused without card or delivery.
                res=call_tool("send_to_session",{"session_id":peer_id,"message":"bg-blocked-marker ordinary"})
                assert res.get("isError"), res
                assert "PPM started this turn on its own to report news" in res["content"][0]["text"] and "only ask a project's manager chat for status." in res["content"][0]["text"], res
                # 3. Background create_session -> refused without card.
                res=call_tool("create_session",{"project":"controls","title":"Bg","task":"nope"})
                assert res.get("isError") and "PPM started this turn on its own to report news" in res["content"][0]["text"], res
                # 4. Background send to manager during quiet hours -> held without delivery or pause.
                put_assistant_settings({"timezone":"UTC","quiet_hours":{"enabled":True,"start":fixture_info["quietStart"],"end":fixture_info["quietEnd"]}})
                res=call_tool("send_to_session",{"session_id":mgr_id,"message":"bg-blocked-marker quiet"})
                assert res.get("isError"), res
                assert res["content"][0]["text"]=="Quiet hours: nothing PPM started on its own may reach a manager chat now, so nothing was sent. Report to the user instead; they read it when quiet hours end.", res
                # 5. Quiet hours off: 2 unattended sends succeed (pairLimit=2), 3rd hits pair budget & pauses, 4th gets paused refusal.
                put_assistant_settings({"timezone":"UTC","quiet_hours":{"enabled":False,"start":fixture_info["quietStart"],"end":fixture_info["quietEnd"]}})
                for idx in (1,2):
                    res=call_tool("send_to_session",{"session_id":mgr_id,"message":f"bg-budget-ok-{idx}"})
                    assert not res.get("isError"), res
                res=call_tool("send_to_session",{"session_id":mgr_id,"message":"bg-blocked-marker over-budget"})
                assert res.get("isError"), res
                assert res["content"][0]["text"]=="Refused: PPM Assistant has used the limit of messages to one manager chat on its own and is paused until the user replies. Tell the user what you wanted to ask.", res
                res=call_tool("send_to_session",{"session_id":mgr_id,"message":"bg-blocked-marker while-paused"})
                assert res.get("isError"), res
                assert res["content"][0]["text"]=="Refused: PPM Assistant has paused messaging manager chats on its own until the user replies. Tell the user what you wanted to ask.", res
                # Re-enable quiet hours before the attended follow-up turn.
                put_assistant_settings({"timezone":"UTC","quiet_hours":{"enabled":True,"start":fixture_info["quietStart"],"end":fixture_info["quietEnd"]}})
                notice("item/agentMessage/delta",{"delta":"assistant unattended verified","itemId":"au","turnId":turn})
                done()
            except Exception as error:
                import traceback
                failure=[frame for frame in traceback.extract_tb(error.__traceback__) if frame.filename==__file__][-1]
                notice("item/agentMessage/delta",{"delta":f"assistant unattended failed at {failure.lineno}: {type(error).__name__}: {error}","itemId":"au","turnId":turn})
                done()
        elif "[PPM] News from manager chats" in scenario:
            # A manager's answer nobody waited for, told to the Assistant in a turn PPM starts (late-reply news). In
            # p6-controls only ppm-rs gets here: the reference's Claude manager turn never ends under this harness's
            # fake API (it stays `thinking`), so it has no answer to report; p8-assistant-tools-manager-news pairs the news.
            notice("item/agentMessage/delta",{"delta":"news noted","itemId":"an","turnId":turn})
            done()
        elif scenario.endswith("assistant attended quiet fixture"):
            import urllib.request
            try:
                sessions=config["mcp_servers.ppm_sessions"]
                session_headers={"Content-Type":"application/json","Authorization":"Bearer "+server_token(sessions)}
                def call_tool(name,arguments):
                    wire=json.dumps({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}).encode()
                    req=urllib.request.Request(sessions["url"],data=wire,headers=session_headers)
                    with urllib.request.urlopen(req,timeout=15) as response:
                        return json.load(response)["result"]
                fixture_info=json.loads((Path.cwd()/"assistant-collab-targets.json").read_text())
                mgr_id=fixture_info["managerId"]
                # Attended plain send during quiet hours succeeds with zero cards.
                res=call_tool("send_to_session",{"session_id":mgr_id,"message":"attended-quiet-ok"})
                assert not res.get("isError"), res
                # Attended secret-looking send opens an approval card (approved by fixture) and delivers.
                res=call_tool("send_to_session",{"session_id":mgr_id,"message":"attended-secret-approved sk-fixture01234567890123456789"})
                assert not res.get("isError"), res
                notice("item/agentMessage/delta",{"delta":"assistant attended verified","itemId":"aa","turnId":turn})
                done()
            except Exception as error:
                import traceback
                failure=[frame for frame in traceback.extract_tb(error.__traceback__) if frame.filename==__file__][-1]
                notice("item/agentMessage/delta",{"delta":f"assistant attended failed at {failure.lineno}: {type(error).__name__}: {error}","itemId":"aa","turnId":turn})
                done()
        elif scenario.endswith("recovered fixture") or scenario.endswith("watch prime") or scenario.endswith("watch fire"):
            notice("item/agentMessage/delta",{"delta":"recovered","itemId":"b","turnId":turn})
            done()
        elif "paired new child" in scenario and "<ppm-from-session-v1>" in scenario:
            import urllib.request
            metadata=scenario.split("<ppm-from-session-v1>")[-1].split("</ppm-from-session-v1>")[0].strip().splitlines()
            parent=json.loads(metadata[-1])["sessionId"]
            sessions=config["mcp_servers.ppm_sessions"]
            req=urllib.request.Request(sessions["url"],data=json.dumps({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"send_to_session","arguments":{"session_id":parent,"message":"paired child reply"}}}).encode(),headers={"Content-Type":"application/json","Authorization":"Bearer "+server_token(sessions)})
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
            req=urllib.request.Request(sessions["url"],data=json.dumps(message).encode(),headers={"Content-Type":"application/json","Authorization":"Bearer "+server_token(sessions)})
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
        elif scenario.endswith("incomplete patch fixture"):
            emit({"id":"approval-fixture","method":"item/fileChange/requestApproval","params":{"threadId":thread,"turnId":turn,"itemId":"patch","files":["a.txt"],"reason":"fixture patch"}})
        elif scenario.endswith("mcp methods fixture"):
            import http.client, urllib.parse
            def probe(url, method, headers, body=None):
                parsed = urllib.parse.urlparse(url)
                conn = http.client.HTTPConnection(parsed.hostname, parsed.port, timeout=10)
                try:
                    conn.request(method, parsed.path, body=body, headers=headers)
                    res = conn.getresponse()
                    raw = b"" if method == "HEAD" else res.read()
                    parsed_body = None
                    if raw:
                        try: parsed_body = json.loads(raw.decode("utf-8"))
                        except Exception: parsed_body = raw.decode("utf-8", errors="replace")
                    return {
                        "status": res.status,
                        "allow": res.getheader("allow"),
                        "acao": res.getheader("access-control-allow-origin"),
                        "acam": res.getheader("access-control-allow-methods"),
                        "acah": res.getheader("access-control-allow-headers"),
                        "vary": res.getheader("vary"),
                        "body": parsed_body,
                    }
                finally:
                    conn.close()
            report = {}
            for key in ("mcp_servers.ppm_specs", "mcp_servers.ppm_sessions", "mcp_servers.ppm_assistant"):
                if key not in config:
                    continue
                server = config[key]
                url = server["url"]
                token = server_token(server)
                auth = {"Content-Type": "application/json", "Authorization": "Bearer " + token}
                init_body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}})
                ping_body = json.dumps({"jsonrpc": "2.0", "id": 2, "method": "ping"})
                list_body = json.dumps({"jsonrpc": "2.0", "id": 3, "method": "tools/list"})
                notif_body = json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"})
                listed = probe(url, "POST", auth, list_body)
                listed_ok = isinstance(listed["body"], dict) and isinstance((listed["body"].get("result") or {}).get("tools"), list) and len(listed["body"]["result"]["tools"]) > 0
                report[key] = {
                    "OPTIONS": probe(url, "OPTIONS", {"Origin": "http://localhost:5173", "Access-Control-Request-Method": "POST", "Access-Control-Request-Headers": "content-type , Authorization"}),
                    "POST_init": probe(url, "POST", auth, init_body),
                    "POST_ping": probe(url, "POST", auth, ping_body),
                    "POST_ping_multi_space": probe(url, "POST", {"Content-Type": "application/json", "Authorization": "bearer   " + token}, ping_body),
                    "POST_ping_trailing_word": probe(url, "POST", {"Content-Type": "application/json", "Authorization": "Bearer " + token + " extra"}, ping_body),
                    "POST_list_status": listed["status"],
                    "POST_list_nonempty": listed_ok,
                    "POST_notif": probe(url, "POST", auth, notif_body),
                    "POST_bad_json": probe(url, "POST", auth, "{"),
                    "POST_bad_rpc": probe(url, "POST", auth, json.dumps({"jsonrpc": "1.0", "id": 4, "method": "ping"})),
                    "POST_origin_with_token": probe(url, "POST", {**auth, "Origin": "http://example.test"}, ping_body),
                    "POST_empty_origin_with_token": probe(url, "POST", {**auth, "Origin": ""}, ping_body),
                    "DELETE": probe(url, "DELETE", {"Authorization": "Bearer " + token}),
                    "GET": probe(url, "GET", {"Authorization": "Bearer " + token}),
                    "HEAD": probe(url, "HEAD", {"Authorization": "Bearer " + token}),
                    "PUT": probe(url, "PUT", auth, ping_body),
                    "PATCH": probe(url, "PATCH", auth, ping_body),
                }
            notice("item/agentMessage/delta", {"delta": json.dumps(report, sort_keys=True), "itemId": "mcp", "turnId": turn})
            done()
        elif scenario.endswith("specs fixture"):
            import urllib.request
            server=config["mcp_servers.ppm_specs"]
            assert "bearer_token_env_var" not in server and "PPM_SPECS_MCP_TOKEN" not in os.environ
            assert {"spec_create","spec_status"} <= set(server["enabled_tools"])
            headers={"Content-Type":"application/json","Authorization":"Bearer "+server_token(server)}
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
                # A mismatch is reported as the turn's answer: an exception here would end the fixture and leave the turn hanging.
                rust_specs=json.loads(record.read_text())
                # ppm-rs only (docs/deviations.md, ppm/39): spec_submit takes phase "drawing" too. Compare the rest, and check it is there.
                submit=rust_specs.get("spec_submit") or {}
                phases=submit.get("inputSchema",{}).get("properties",{}).get("phase",{}).get("enum",[])
                drawing=' Phase "drawing" says the UI drawing (UI: yes) is ready for approval; write design.md meanwhile.'
                if "drawing" in phases and submit.get("description","").endswith(drawing):
                    phases.remove("drawing")
                    submit["description"]=submit["description"][:-len(drawing)]
                else:
                    rust_specs["spec_submit"]={"missing":"the drawing phase ppm-rs adds"}
                if rust_specs!=specs:
                    differ=sorted(n for n in set(rust_specs)|set(specs) if rust_specs.get(n)!=specs.get(n))
                    notice("item/agentMessage/delta",{"delta":"spec definitions differ: "+",".join(differ),"itemId":"a","turnId":turn})
                    for name in differ:
                        notice("item/agentMessage/delta",{"delta":"\n"+name+" rs="+json.dumps(rust_specs.get(name),sort_keys=True)+" ts="+json.dumps(specs.get(name),sort_keys=True),"itemId":"a","turnId":turn})
                    done()
                    continue
            try:
                sessions=config["mcp_servers.ppm_sessions"]
                assert "session_status" in sessions["enabled_tools"]
                session_headers={"Content-Type":"application/json","Authorization":"Bearer "+server_token(sessions)}
                session_defs=advertised(sessions,session_headers)
                for name in ["send_to_session","session_status","create_session"]:
                    session_defs[name]
                # Every tool the server advertises is compared, so a tool one side has and the other lacks fails too.
                defs=session_defs
                record=Path("/scratch/paired-session-definitions")
                if sessions["url"].split(":")[-1].startswith("8303/"):
                    record.write_text(json.dumps(defs,sort_keys=True))
                else:
                    rust_defs=json.loads(record.read_text())
                    # The reference (76b70b9d1) predates ppm/96, which added to `wait` of both tools what a message does to a card of PPM's own
                    # (since ppm/444 it never withdraws one: waitingBehindCard). Compare the rest, and check the text is there, so a tool that lost it still fails.
                    withdrawn=" That holds for PPM's own cards too (a session tool's card, a database change, a vault unlock): your message never withdraws one, and `waitingBehindCard` in the result says which card your message waits behind. That chat stays blocked until the user answers the card or it times out, so tell the user which card holds it and that it needs their answer."
                    for tool in ("send_to_session","create_session"):
                        wait=rust_defs.get(tool,{}).get("inputSchema",{}).get("properties",{}).get("wait",{})
                        wait["description"]=wait.get("description","").replace("Your message waits in that session's queue and is read once the user has answered, so do not send it again while it waits; a PPM restart before then drops it unread, and PPM tells you after the restart so you can send it again.",'Your message is not lost: that session goes on with it once the user has answered, so do not send it again unless the user stops that session instead.')
                        if wait.get("description","").endswith(withdrawn):
                            wait["description"]=wait["description"][:-len(withdrawn)]
                        else:
                            rust_defs[tool]={"missing":"the withdrawn-card text ppm-rs adds to wait"}
                    if rust_defs!=defs:
                        # Reported as the turn's answer: an exception here would end the fixture and leave the turn hanging.
                        differ=sorted(n for n in set(rust_defs)|set(defs) if rust_defs.get(n)!=defs.get(n))
                        notice("item/agentMessage/delta",{"delta":"session definitions differ: "+",".join(differ),"itemId":"a","turnId":turn})
                        for name in differ:
                            notice("item/agentMessage/delta",{"delta":"\n"+name+" rs="+json.dumps(rust_defs.get(name),sort_keys=True)+" ts="+json.dumps(defs.get(name),sort_keys=True),"itemId":"a","turnId":turn})
                        done()
                        continue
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
                if (Path.cwd()/"assistant-peer").exists():
                    apeer=(Path.cwd()/"assistant-peer").read_text()
                    message["params"]["arguments"]={"session_ids":[apeer]}
                    req=urllib.request.Request(sessions["url"],data=json.dumps(message).encode(),headers=session_headers)
                    with urllib.request.urlopen(req,timeout=5) as response:
                        result=json.load(response)["result"]
                        assert result["isError"]
                        refused=json.loads(result["content"][0]["text"])
                        assert refused=={"sessions":[],"errors":[apeer+": That is a PPM Assistant chat; the session tools never message the Assistant."]}, refused
                    send_a={"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"send_to_session","arguments":{"session_id":apeer,"message":"nope"}}}
                    req=urllib.request.Request(sessions["url"],data=json.dumps(send_a).encode(),headers=session_headers)
                    with urllib.request.urlopen(req,timeout=5) as response:
                        result=json.load(response)["result"]
                        assert result["isError"] and result["content"][0]["text"]=="That is a PPM Assistant chat; the session tools never message the Assistant.", result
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
                try:
                    with urllib.request.urlopen(req,timeout=5) as response:
                        result=json.load(response)["result"]
                    answer=result["content"][0]["text"]
                except Exception as error:
                    answer=type(error).__name__+": "+str(error)
                if expected not in answer:
                    notice("item/agentMessage/delta",{"delta":"spec tool "+tool+" answered "+json.dumps(answer[:400]),"itemId":"a","turnId":turn})
                    break
            else:
                notice("item/agentMessage/delta",{"delta":"spec tools verified","itemId":"a","turnId":turn})
            done()
        elif scenario.endswith("tab tools fixture"):
            # The tab-tools server as the thread was given it: its registration, the token in the environment, tools/list and two
            # calls. The token is kept in the scratch folder (never printed) so the test can show it stops working with the chat.
            import urllib.request
            server=config["mcp_servers.ppm_tabs"]
            port=server["url"].rsplit(":",1)[1].split("/")[0]
            token=server_token(server)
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
            foreign=str(uuid.uuid4())
            emit({"method":"item/agentMessage/delta","params":{"threadId":foreign,"itemId":"foreign","turnId":turn,"delta":"foreign-thread"}})
            # A spawned thread's reasoning after its text: its Agent card's, the chat's phase left alone (ppm/30).
            emit({"method":"item/reasoning/summaryTextDelta","params":{"threadId":foreign,"itemId":"rs-foreign","turnId":turn,"delta":"foreign-think","summaryIndex":0}})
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
    elif method=="thread/name/set":
        # ppm/82: what codex is told to call a thread, in the order it is told (the scratch folder is the thread's project).
        with open(Path.cwd()/"names.jsonl","a") as names: names.write(json.dumps(p,sort_keys=True)+"\n")
        reply({})
    elif method=="account/rateLimits/read":reply({"rateLimits":limits})
    elif method=="skills/list":reply({"data":[]})
    elif method=="mcpServerStatus/list":reply({"data":[]})
    elif method=="account/read":reply({"account":None,"requiresOpenaiAuth":False})
    else:reply({})
