#!/usr/bin/python3
"""Fixture-only agy entry point. Unexpected CLI calls must fail the contract."""
import json
import os
import sys
import time
from pathlib import Path

assert os.environ["HOME"].startswith("/scratch/")
if sys.argv[1:] == ["acp", "--login"]:
    assert os.environ["BROWSER"] == "echo" and os.environ["DISPLAY"] == ""
    assert os.environ["WSL_DISTRO_NAME"] == "ppm"
    print("https://accounts.google.com/o/oauth2/auth?state=fixture", flush=True)
    code = input().strip()
    if code == "fixture-slow-code":
        time.sleep(0.5)
        token_text = "fixture-only"
    elif code == "fixture-code":
        token_text = "fixture-only"
    elif code == "fixture-relogin-code":
        token_text = "fixture-relogin"
    elif code == "fixture-ls-down-code":
        token_text = "fixture-ls-down"
    else:
        sys.exit("Couldn't sign in: fixture rejected the code")
    folder = Path(os.environ["HOME"]) / ".gemini"
    folder.mkdir(exist_ok=True)
    (folder / "jetski-standalone-oauth-token").write_text(token_text)
    sys.exit(0)
if sys.argv[1:] == ["-p", "/usage", "--output-format", "json"]:
    assert os.environ["PPM_AI_CHAT"] == "1"
    if Path("/scratch/agy-usage-offline").is_file():
        sys.exit("fixture agy usage offline")
    delay_file = Path("/scratch/agy-usage-delay-ms")
    if delay_file.is_file():
        try:
            ms = int(delay_file.read_text().strip())
            if ms > 0:
                time.sleep(ms / 1000.0)
        except Exception:
            pass
    log_file = Path("/scratch/agy-usage-calls.log")
    if log_file.parent.is_dir():
        with log_file.open("a") as f:
            f.write(f"{os.environ['HOME']}\n")
    print(
        json.dumps(
            {
                "status": "SUCCESS",
                "command": {
                    "data": {
                        "groups": [
                            {
                                "name": "Gemini",
                                "buckets": [
                                    {"window": "weekly", "remaining_fraction": 0.75},
                                    {"window": "5h", "remaining_fraction": 0.5},
                                ],
                            }
                        ]
                    }
                },
            }
        )
    )
    sys.exit(0)
sys.exit("unexpected agy fixture command: " + repr(sys.argv[1:]))
