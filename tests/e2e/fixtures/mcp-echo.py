"""Disposable stdio MCP fixture; each successful call appends its marker."""
import json
from pathlib import Path
import sys

for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request["method"]
    if method == "initialize":
        result = {"protocolVersion": request["params"]["protocolVersion"],
                  "capabilities": {"tools": {}}, "serverInfo": {"name": "fixture", "version": "1"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "echo", "description": "Echo a fixture marker",
                             "inputSchema": {"type": "object", "properties": {"marker": {"type": "string"}}, "required": ["marker"]}}]}
    elif method == "tools/call" and request["params"]["name"] == "echo":
        marker = request["params"]["arguments"]["marker"]
        with Path("/scratch/mcp-calls").open("a") as calls:
            calls.write(marker + "\n")
        result = {"content": [{"type": "text", "text": marker}]}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
