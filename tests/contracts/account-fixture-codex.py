#!/usr/bin/python3
import http.server
import json
import os
import pathlib
import sys
import threading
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
for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request.get("method")
    params = request.get("params") or {}
    result = {}
    if method == "account/login/start":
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
