"""Run inside an isolated namespace with the installed Codex binary and a synthetic home."""
import json
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import sys
import subprocess
import threading

assert os.environ["CODEX_HOME"] == "/scratch/codex"
assert os.environ["HOME"] == "/scratch/home"
text = "loopback Codex fixture"
requests = []

class Backend(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        requests.append((self.path, body["model"]))
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        prompt = json.dumps(body.get("input", []))
        answer = text
        if "structured retry fixture" in prompt:
            answer = '{"marker":"ok"}' if "previous answer did not fit" in prompt else "missing JSON"
        # ppm/30: "think fixture" streams a reasoning summary first, in two sections of two deltas, but only when the
        # request asks for the `detailed` summary TS's `turn/start` asks for: codex sends its own default otherwise, so a
        # server that left `summary` out of `turn/start` gets no reasoning here.
        summary = (body.get("reasoning") or {}).get("summary")
        thoughts = [["Weighing ", "the question."], ["Then ", "the answer."]] if "think fixture" in prompt and summary == "detailed" else []
        at = 1 if thoughts else 0
        message = {"id":"msg_one","type":"message","role":"assistant","status":"completed",
                   "content":[{"type":"output_text","text":answer,"annotations":[]}]}
        reasoning = {"id":"rs_one","type":"reasoning","summary":[{"type":"summary_text","text":"".join(t)} for t in thoughts]}
        response = {"id":"resp_one","object":"response","status":"completed","output":([reasoning] if thoughts else [])+[message],
                    "usage":{"input_tokens":5,"output_tokens":4,"total_tokens":9}}
        events = [{"type":"response.created","response":dict(response,status="in_progress",output=[])}]
        if thoughts:
            events.append({"type":"response.output_item.added","output_index":0,"item":dict(reasoning,summary=[])})
            for i, parts in enumerate(thoughts):
                events.append({"type":"response.reasoning_summary_part.added","item_id":"rs_one","output_index":0,"summary_index":i,"part":{"type":"summary_text","text":""}})
                for part in parts:
                    events.append({"type":"response.reasoning_summary_text.delta","item_id":"rs_one","output_index":0,"summary_index":i,"delta":part})
                events.append({"type":"response.reasoning_summary_text.done","item_id":"rs_one","output_index":0,"summary_index":i,"text":"".join(parts)})
                events.append({"type":"response.reasoning_summary_part.done","item_id":"rs_one","output_index":0,"summary_index":i,"part":{"type":"summary_text","text":"".join(parts)}})
            events.append({"type":"response.output_item.done","output_index":0,"item":reasoning})
        events += [
            {"type":"response.output_item.added","output_index":at,"item":dict(message,content=[],status="in_progress")},
            {"type":"response.output_text.delta","item_id":"msg_one","output_index":at,"content_index":0,"delta":answer},
            {"type":"response.output_item.done","output_index":at,"item":message},
            {"type":"response.completed","response":response},
        ]
        for event in events:
            self.wfile.write(("event: "+event["type"]+"\ndata: "+json.dumps(event)+"\n\n").encode())
            self.wfile.flush()

backend = ThreadingHTTPServer(("127.0.0.1",0), Backend)
threading.Thread(target=backend.serve_forever,daemon=True).start()
Path("/scratch/codex/config.toml").write_text(f"""
model_provider = "fixture"
model = "gpt-5.1-codex-mini"
[model_providers.fixture]
name = "fixture"
base_url = "http://127.0.0.1:{backend.server_port}/v1"
wire_api = "responses"
supports_websockets = false
""")
if "--serve" in sys.argv:
    threading.Event().wait()

child = subprocess.Popen(["/tools/codex","app-server"],stdin=subprocess.PIPE,stdout=subprocess.PIPE,
                         stderr=subprocess.DEVNULL,text=True)
frames = []
def send(frame):
    child.stdin.write(json.dumps(frame)+"\n")
    child.stdin.flush()

def receive():
    line = child.stdout.readline()
    if not line:
        raise RuntimeError("app-server exited")
    frame=json.loads(line)
    frames.append(frame)
    return frame

def rpc(i,method,params):
    send({"id":i,"method":method,"params":params})
    while True:
        frame=receive()
        if frame.get("id")==i and "method" not in frame:
            assert "error" not in frame,(method,frame.get("error"))
            return frame["result"]

try:
    rpc(1,"initialize",{"clientInfo":{"name":"ppm_rs_fixture","version":"1"},"capabilities":{"experimentalApi":True}})
    send({"method":"initialized"})
    thread=rpc(2,"thread/start",{"cwd":"/scratch/project","approvalPolicy":"on-request","sandbox":"read-only"})["thread"]["id"]
    rpc(3,"turn/start",{"threadId":thread,"input":[{"type":"text","text":"Say fixture hello","text_elements":[]}]})
    while not any(f.get("method")=="turn/completed" for f in frames):
        receive()
    assert any(f.get("method")=="item/agentMessage/delta" and f["params"]["delta"]==text for f in frames), [f.get("method") for f in frames]
    assert requests==[("/v1/responses","gpt-5.1-codex-mini")],requests
    print("PASS installed Codex app-server streamed a turn from the loopback Responses fixture")
finally:
    child.stdin.close()
    try:
        child.wait(timeout=3)
    except subprocess.TimeoutExpired:
        child.kill()
        child.wait()
    backend.shutdown()
