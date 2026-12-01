#!/usr/bin/python3
"""Fixture-only agy entry point. Unexpected CLI calls must fail the contract."""
import os
import sys
import json

assert os.environ["HOME"].startswith("/scratch/")
if sys.argv[1:] == ["-p", "/usage", "--output-format", "json"]:
    assert os.environ["PPM_AI_CHAT"] == "1"
    print(json.dumps({"status":"SUCCESS","command":{"data":{"groups":[{"name":"Gemini","buckets":[{"window":"weekly","remaining_fraction":0.75},{"window":"5h","remaining_fraction":0.5}]}]}}}))
    sys.exit(0)
sys.exit("unexpected agy fixture command: " + repr(sys.argv[1:]))
