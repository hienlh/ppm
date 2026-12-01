#!/usr/bin/python3
"""Fixture-only agy entry point. Unexpected CLI calls must fail the contract."""
import os
import sys
import json

assert os.environ["HOME"].startswith("/scratch/")
if sys.argv[1:] == ["acp", "--login"]:
    assert os.environ["BROWSER"] == "echo" and os.environ["DISPLAY"] == ""
    assert os.environ["WSL_DISTRO_NAME"] == "ppm"
    print("https://accounts.google.com/o/oauth2/auth?state=fixture", flush=True)
    if input().strip() != "fixture-code":
        sys.exit("Couldn't sign in: fixture rejected the code")
    from pathlib import Path
    folder = Path(os.environ["HOME"]) / ".gemini"
    folder.mkdir(exist_ok=True)
    (folder / "jetski-standalone-oauth-token").write_text("fixture-only")
    sys.exit(0)
if sys.argv[1:] == ["-p", "/usage", "--output-format", "json"]:
    assert os.environ["PPM_AI_CHAT"] == "1"
    print(json.dumps({"status":"SUCCESS","command":{"data":{"groups":[{"name":"Gemini","buckets":[{"window":"weekly","remaining_fraction":0.75},{"window":"5h","remaining_fraction":0.5}]}]}}}))
    sys.exit(0)
sys.exit("unexpected agy fixture command: " + repr(sys.argv[1:]))
