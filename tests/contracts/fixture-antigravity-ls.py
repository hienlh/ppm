#!/usr/bin/python3
"""Fixture-only Antigravity Language Server peer for paired contract tests."""
import http.server
import json
import os
import signal
import sys
import threading
from pathlib import Path

home = Path(os.environ["HOME"])
assert str(home).startswith("/scratch/"), f"unexpected HOME: {home}"

args = sys.argv[1:]
csrf_token = None
ambient_mode = False
for i, arg in enumerate(args):
    if arg == "--csrf_token" and i + 1 < len(args):
        csrf_token = args[i + 1]
    elif arg == "--ambient-fixture":
        ambient_mode = True

if not ambient_mode:
    assert os.environ.get("WSL_DISTRO_NAME") == "ppm", "isolated LS must set WSL_DISTRO_NAME=ppm"
    assert os.environ.get("PPM_AI_CHAT") == "1", "isolated LS must set PPM_AI_CHAT=1"
assert csrf_token, "csrf_token is required"

token_file = home / ".gemini" / "jetski-standalone-oauth-token"
token_kind = token_file.read_text().strip() if token_file.is_file() else "ambient"

if token_kind == "fixture-ls-down" or Path("/scratch/agy-ls-offline").is_file():
    sys.exit(1)

if token_kind == "fixture-relogin":
    profile = {
        "name": "Relogin User",
        "email": "relogin@example.invalid",
        "plan": "Google AI Ultra",
        "tier": "ultra",
        "gemini_5h": 0.6,
        "gemini_weekly": 0.85,
        "other_weekly": 0.9,
    }
elif ambient_mode:
    profile = {
        "name": "Ambient Desktop",
        "email": "ambient@example.invalid",
        "plan": "Google AI Pro",
        "tier": "pro",
        "gemini_5h": 0.7,
        "gemini_weekly": 0.9,
        "other_weekly": 0.8,
    }
else:
    profile = {
        "name": "Fixture LS User",
        "email": "ls@example.invalid",
        "plan": "Google AI Pro",
        "tier": "pro",
        "gemini_5h": 0.8,
        "gemini_weekly": 0.95,
        "other_weekly": 0.75,
    }

RESET_5H = "2099-01-01T05:00:00.000Z"
RESET_WEEKLY = "2099-01-08T00:00:00.000Z"


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, format, *args):
        pass

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        if length:
            self.rfile.read(length)
        if self.headers.get("x-codeium-csrf-token") != csrf_token:
            body = b'{"error":"invalid csrf"}'
            self.send_response(403)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return

        if self.path == "/exa.language_server_pb.LanguageServerService/GetUserStatus":
            payload = {
                "userStatus": {
                    "name": profile["name"],
                    "email": profile["email"],
                    "userTier": {
                        "id": profile["tier"],
                        "name": profile["plan"],
                    },
                }
            }
        elif self.path == "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary":
            payload = {
                "response": {
                    "groups": [
                        {
                            "displayName": "Gemini 3",
                            "buckets": [
                                {
                                    "bucketId": "gemini-5h",
                                    "window": "5h",
                                    "remainingFraction": profile["gemini_5h"],
                                    "resetTime": RESET_5H,
                                },
                                {
                                    "bucketId": "gemini-weekly",
                                    "window": "weekly",
                                    "remainingFraction": profile["gemini_weekly"],
                                    "resetTime": RESET_WEEKLY,
                                },
                            ],
                        },
                        {
                            "displayName": "Claude Models",
                            "buckets": [
                                {
                                    "bucketId": "claude-weekly",
                                    "window": "weekly",
                                    "remainingFraction": profile["other_weekly"],
                                    "resetTime": RESET_WEEKLY,
                                }
                            ],
                        },
                    ]
                }
            }
        else:
            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return

        body = json.dumps(payload).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
port = server.server_address[1]

daemon_dir = home / ".gemini" / "antigravity" / "daemon"
daemon_dir.mkdir(parents=True, exist_ok=True)
daemon_file = daemon_dir / f"ls_fixture_{os.getpid()}.json"
daemon_file.write_text(
    json.dumps({"pid": os.getpid(), "httpPort": port, "csrfToken": csrf_token})
)


def cleanup_and_exit(*_args):
    try:
        daemon_file.unlink(missing_ok=True)
    except Exception:
        pass
    os._exit(0)


signal.signal(signal.SIGTERM, cleanup_and_exit)
signal.signal(signal.SIGINT, cleanup_and_exit)

if "--exit_on_stdin_close" in args:
    def watch_stdin():
        try:
            sys.stdin.read()
        except Exception:
            pass
        cleanup_and_exit()

    threading.Thread(target=watch_stdin, daemon=True).start()

try:
    server.serve_forever()
finally:
    cleanup_and_exit()
