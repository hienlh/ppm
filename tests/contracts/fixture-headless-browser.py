#!/usr/bin/python3
"""Fixture-only headless Chromium speaking real CDP (pipe + port) for paired p8-design-screenshot."""
import base64
import hashlib
import json
import os
import re
import socket
import struct
import sys
import threading
import urllib.parse
import urllib.request
from pathlib import Path

PNG_1X1_B64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/bCkAAAAASUVORK5CYII="
PNG_2X1_B64 = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAQAAABeK7cBAAAAC0lEQVR42mP8z8AAAgABAAH8f3sKAAAAAElFTkSuQmCC"

profile = None
mode = None
for a in sys.argv[1:]:
    if a.startswith("--user-data-dir="):
        profile = Path(a.split("=", 1)[1])
    elif a == "--remote-debugging-pipe":
        mode = "pipe"
    elif a.startswith("--remote-debugging-port="):
        mode = "port"

if mode not in ("pipe", "port"):
    sys.exit(2)


class CdpSession:
    def __init__(self, send_fn):
        self.send = send_fn
        self.cur_url = "about:blank"
        self.cur_html = ""
        self.resized = None
        self.download_denied = False
        self.pending_fetch = {}
        self.target_seq = 0

    def handle(self, msg):
        mid = msg.get("id")
        meth = msg.get("method")
        params = msg.get("params") or {}
        sid = msg.get("sessionId")

        if meth == "Browser.getVersion":
            self.send({"id": mid, "result": {"product": "FixtureChromium/1.0"}})
        elif meth == "Browser.setDownloadBehavior":
            if params.get("behavior") == "deny":
                self.download_denied = True
            self.send({"id": mid, "result": {}})
        elif meth == "Browser.close":
            self.send({"id": mid, "result": {}})
            return False
        elif meth == "Target.createTarget":
            self.target_seq += 1
            self.send({"id": mid, "result": {"targetId": f"target-{self.target_seq}"}})
        elif meth == "Target.attachToTarget":
            self.send({"id": mid, "result": {"sessionId": f"sess-{self.target_seq}"}})
        elif meth in ("Page.enable", "Fetch.enable", "Target.closeTarget"):
            self.send({"id": mid, "result": {}})
        elif meth == "Emulation.setDeviceMetricsOverride":
            self.resized = (params.get("width"), params.get("height"))
            self.send({"id": mid, "result": {}})
        elif meth == "Fetch.continueRequest":
            rid = params.get("requestId")
            entry = self.pending_fetch.get(rid)
            if entry:
                entry["action"] = "continue"
                entry["ev"].set()
            self.send({"id": mid, "result": {}})
        elif meth == "Fetch.failRequest":
            rid = params.get("requestId")
            entry = self.pending_fetch.get(rid)
            if entry:
                entry["action"] = f"fail:{params.get('errorReason')}"
                entry["ev"].set()
            self.send({"id": mid, "result": {}})
        elif meth == "Page.navigate":
            url = params.get("url", "")
            self.cur_url = url
            parsed = urllib.parse.urlparse(url)
            port = parsed.port or 0
            # Fetch the real standalone preview HTML from the live server under test.
            with urllib.request.urlopen(url, timeout=5) as resp:
                self.cur_html = resp.read().decode("utf-8", "replace")
                csp = resp.headers.get("content-security-policy", "")
                assert "sandbox allow-scripts" in csp, f"missing sandbox CSP on preview: {csp!r}"

            if "<!--NAV_ERR-->" in self.cur_html:
                self.send({"id": mid, "result": {"frameId": "f-1", "errorText": "net::ERR_BLOCKED_BY_CLIENT"}})
                return True

            checks = [
                ("own", url),
                ("cdn_https", "https://fonts.googleapis.com/css2?family=Inter"),
                ("cdn_http", "http://cdn.tailwindcss.com/"),
                ("ssrf_meta", "http://169.254.169.254/latest/meta-data/"),
            ]
            for rid, target in checks:
                self.pending_fetch[rid] = {"ev": threading.Event(), "action": None}
                self.send({
                    "method": "Fetch.requestPaused",
                    "sessionId": sid,
                    "params": {"requestId": rid, "request": {"url": target}},
                })

            def finish():
                parts = []
                for rid, _ in checks:
                    self.pending_fetch[rid]["ev"].wait(timeout=5)
                    parts.append(f"{rid}={self.pending_fetch[rid]['action']}")
                parts.append(f"dl_deny={self.download_denied}")
                Path(f"/scratch/shot-fetch-{port}.log").open("a").write(";".join(parts) + "\n")
                self.send({"method": "Page.loadEventFired", "sessionId": sid, "params": {}})

            threading.Thread(target=finish, daemon=True).start()
            self.send({"id": mid, "result": {"frameId": "f-1"}})
        elif meth == "Runtime.evaluate":
            expr = params.get("expression", "")
            if "scrollHeight" in expr:
                m = re.search(r"<!--HEIGHT:(\d+)-->", self.cur_html)
                val = int(m.group(1)) if m else 900
                self.send({"id": mid, "result": {"result": {"value": val}}})
            elif expr == "location.href":
                href = "http://169.254.169.254/escaped" if "<!--REDIRECT_AWAY-->" in self.cur_html else self.cur_url
                self.send({"id": mid, "result": {"result": {"value": href}}})
            else:
                self.send({"id": mid, "result": {"result": {"value": 1}}})
        elif meth == "Page.captureScreenshot":
            clip = params.get("clip") or {}
            assert clip.get("width") == 1280, f"expected 1280 clip width, got {clip}"
            assert self.resized == (1280, clip.get("height")), f"resize mismatch: {self.resized} vs {clip}"
            data = PNG_2X1_B64 if "<!--PNG2-->" in self.cur_html else PNG_1X1_B64
            self.send({"id": mid, "result": {"data": data}})
        else:
            self.send({"id": mid, "result": {}})
        return True


if mode == "pipe":
    lock = threading.Lock()

    def send_pipe(obj):
        data = (json.dumps(obj) + "\0").encode("utf-8")
        with lock:
            os.write(4, data)

    sess = CdpSession(send_pipe)
    buf = b""
    while True:
        chunk = os.read(3, 65536)
        if not chunk:
            break
        buf += chunk
        while b"\0" in buf:
            raw, buf = buf.split(b"\0", 1)
            if not raw:
                continue
            if not sess.handle(json.loads(raw.decode("utf-8"))):
                sys.exit(0)
else:
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 0))
    srv.listen(4)
    port = srv.getsockname()[1]
    ws_path = "/devtools/browser/fixture-1"
    (profile / "DevToolsActivePort").write_text(f"{port}\n{ws_path}\n")
    conn, _ = srv.accept()
    hdr = b""
    while b"\r\n\r\n" not in hdr:
        c = conn.recv(4096)
        if not c:
            sys.exit(1)
        hdr += c
    m = re.search(rb"Sec-WebSocket-Key:\s*(\S+)", hdr, re.I)
    acc = base64.b64encode(hashlib.sha1(m.group(1) + b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest()).decode()
    conn.sendall(
        f"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {acc}\r\n\r\n".encode()
    )
    lock = threading.Lock()

    def send_ws(obj):
        payload = json.dumps(obj).encode("utf-8")
        n = len(payload)
        if n < 126:
            frame = bytes([0x81, n]) + payload
        elif n <= 0xFFFF:
            frame = bytes([0x81, 126]) + struct.pack("!H", n) + payload
        else:
            frame = bytes([0x81, 127]) + struct.pack("!Q", n) + payload
        with lock:
            conn.sendall(frame)

    def recv_exact(k):
        out = b""
        while len(out) < k:
            d = conn.recv(k - len(out))
            if not d:
                return None
            out += d
        return out

    sess = CdpSession(send_ws)
    while True:
        h = recv_exact(2)
        if not h:
            break
        op = h[0] & 0x0F
        masked = (h[1] & 0x80) != 0
        ln = h[1] & 0x7F
        if ln == 126:
            ln = struct.unpack("!H", recv_exact(2))[0]
        elif ln == 127:
            ln = struct.unpack("!Q", recv_exact(8))[0]
        mask = recv_exact(4) if masked else None
        payload = recv_exact(ln)
        if payload is None:
            break
        if mask:
            payload = bytes(b ^ mask[i & 3] for i, b in enumerate(payload))
        if op == 8:
            break
        if op == 1:
            if not sess.handle(json.loads(payload.decode("utf-8"))):
                break
    conn.close()
    srv.close()
