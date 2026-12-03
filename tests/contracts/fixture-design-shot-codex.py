#!/usr/bin/python3
"""Scripted Codex app-server for paired p8-design-screenshot: forwards SESSIONS_RPC JSON-RPC calls to ppm_sessions."""
import json
import os
import sys
import urllib.error
import urllib.request
import uuid
from pathlib import Path

threads = {}


def emit(frame):
    print(json.dumps(frame), flush=True)


for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    frame = json.loads(line)
    method = frame.get("method")
    p = frame.get("params") or {}
    mid = frame.get("id")
    if mid is None:
        continue

    if method == "initialize":
        emit({"id": mid, "result": {"userAgent": "ppm-shot-codex", "platformFamily": "unix", "platformOs": "linux"}})
    elif method in ("thread/start", "thread/resume"):
        tid = p.get("threadId") or str(uuid.uuid4())
        cfg = p.get("config") or {}
        sessions = cfg.get("mcp_servers.ppm_sessions")
        cache = Path(f"/scratch/shot-codex-{tid}.json")
        if sessions:
            info = {"url": sessions["url"], "token": os.environ.get(sessions.get("bearer_token_env_var", ""), ""), "enabled_tools": sessions.get("enabled_tools")}
            threads[tid] = info
            cache.write_text(json.dumps(info))
        elif method == "thread/resume" and cache.is_file():
            threads[tid] = json.loads(cache.read_text())
        elif tid not in threads:
            threads[tid] = None
        emit({"id": mid, "result": {"thread": {"id": tid, "turns": [], "cwd": p.get("cwd") or str(Path.cwd())}, "model": "fixture", "reasoningEffort": "low"}})
    elif method == "turn/start":
        tid = p.get("threadId")
        turn = str(uuid.uuid4())
        emit({"id": mid, "result": {"turn": {"id": turn, "status": "inProgress", "items": []}}})
        emit({"method": "turn/started", "params": {"threadId": tid, "turn": {"id": turn, "status": "inProgress", "items": []}}})

        text = "\n".join(part.get("text", "") for part in p.get("input", []))
        rpc = None
        for ln in text.splitlines():
            if ln.startswith("SESSIONS_RPC: "):
                rpc = json.loads(ln[len("SESSIONS_RPC: "):])
                break

        info = threads.get(tid)
        if rpc is None:
            out = {"attached": info is not None}
        elif info is None:
            out = {"attached": False}
        else:
            req = urllib.request.Request(
                info["url"],
                data=json.dumps(rpc).encode("utf-8"),
                method="POST",
                headers={
                    "Content-Type": "application/json",
                    "Accept": "application/json, text/event-stream",
                    "Authorization": "Bearer " + info["token"],
                },
            )
            try:
                with urllib.request.urlopen(req, timeout=30) as resp:
                    out = {"attached": True, "status": resp.status, "body": json.loads(resp.read().decode("utf-8"))}
            except urllib.error.HTTPError as e:
                out = {"attached": True, "status": e.code, "body": e.read().decode("utf-8", "replace")}

        emit({"method": "item/agentMessage/delta", "params": {"threadId": tid, "turnId": turn, "itemId": "ans", "delta": json.dumps(out)}})
        emit({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn, "status": "completed", "items": [], "error": None}}})
    else:
        emit({"id": mid, "result": {}})
