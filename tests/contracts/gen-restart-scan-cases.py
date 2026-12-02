#!/usr/bin/env python3
"""Writes restart-scan-traces/cases.json: session traces and session facts for the restart scans.

Usage: python3 gen-restart-scan-cases.py > restart-scan-traces/cases.json
Then:  PPM_HOME=$(mktemp -d) bun restart-scan-trace.ts restart-scan-traces/cases.json > restart-scan-traces/cases.golden.json
The Rust scans (ppm-server/src/assistant/restart_scan.rs, `the_scans_match_the_pinned_reference`) replay the same cases.
A row is [trace_id, turn_id, ts_offset, source, origin, provider_id, type, payload]; seq counts per trace; ts is restartAt + offset.
"""
import json

R = 1_800_000_000_000
HOUR = 3_600_000
PROJ = "/work/shop"


def rows(trace, items, start=-HOUR // 2, origin="ws", provider="claude"):
    out = []
    for i, item in enumerate(items):
        turn, kind, payload = item[:3]
        o = item[3] if len(item) > 3 else origin
        ts = item[4] if len(item) > 4 else start + i * 1000
        source = "server" if kind in ("user_message", "approval_resolved") else ("browser" if o == "browser" else "agent")
        out.append([trace, turn, ts, source, o, provider, kind, {"type": kind, **payload}])
    return out


def facts(*ids, **extra):
    f = {"paths": {i: PROJ for i in ids}, "projects": {PROJ: "shop"}}
    f["paths"].update(extra.pop("unregistered", {}))
    f.update(extra)
    return f


cases = []

# Cut-off turns and the turns that are not.
cases.append({
    "name": "mid-turn chats, ended turns and the chats left out",
    "since": -HOUR, "runEnd": None,
    "rows": [
        *rows("a-tool", [["t1", "user_message", {"text": "\n  Fix the build with token sk-abcdefghijklmnopqrstuvwxyz0123  \nsecond"}], ["t1", "thinking", {"content": "hm"}], ["t1", "tool_use", {"tool": "Bash", "toolUseId": "u1"}], ["t1", "tool_result", {"toolUseId": "u1", "output": "x"}]]),
        *rows("a-approval", [["t1", "user_message", {"text": "Write it"}], ["t1", "approval_request", {"tool": "Write", "requestId": "r1"}], ["t1", "approval_request", {"tool": "Edit", "requestId": "r2"}], ["t1", "approval_resolved", {"requestId": "r2", "approved": True}]]),
        *rows("a-resolved", [["t1", "user_message", {"text": "Go"}], ["t1", "approval_request", {"tool": "Write", "requestId": "r1"}], ["t1", "approval_resolved", {"requestId": "r1"}], ["t1", "text", {"content": "ok"}]]),
        *rows("a-queued", [["t1", "user_message", {"text": "First"}], ["t1", "text", {"content": "a"}], ["t2", "user_message", {"text": "Second, queued"}], ["t1", "done", {}], ["t2", "tool_use", {"tool": "Read"}]]),
        *rows("a-continued", [["t1", "user_message", {"text": "Run it"}], ["t1", "done", {}], [None, "text", {"content": "the job ended"}]]),
        *rows("a-error-mid", [["t1", "user_message", {"text": "Try"}], ["t1", "error", {"message": "retrying"}], ["t1", "text", {"content": "again"}]]),
        *rows("a-error-last", [["t1", "user_message", {"text": "Try"}], ["t1", "text", {"content": "x"}], ["t1", "error", {"message": "dead"}]]),
        *rows("a-just-opened", [["t1", "user_message", {"text": "Only asked"}]]),
        *rows("a-ended", [["t1", "user_message", {"text": "Done"}], ["t1", "text", {"content": "ok"}], ["t1", "done", {}]]),
        *rows("a-closed", [["t1", "user_message", {"text": "Closed"}], ["t1", "text", {"content": "ok"}], ["t1", "run_closed", {}]]),
        *rows("a-cli", [["t1", "user_message", {"text": "cli"}], ["t1", "text", {"content": "x"}]], origin="cli"),
        *rows("a-extension", [["t1", "user_message", {"text": "ext"}], ["t1", "text", {"content": "x"}]], origin="extension"),
        *rows("a-subagent", [["t1", "user_message", {"text": "Parent turn"}], ["t1", "done", {}], ["t1", "text", {"content": "sub", "parentToolUseId": "p1"}]]),
        *rows("a-taken-up", [["t1", "user_message", {"text": "Taken up"}], ["t1", "text", {"content": "x"}], ["t2", "user_message", {"text": "after", }, "ws", 5000]]),
        *rows("a-design", [["t1", "user_message", {"text": "Draw"}], ["t1", "text", {"content": "x"}]]),
        *rows("a-assistant", [["t1", "user_message", {"text": "Assist"}], ["t1", "text", {"content": "x"}]]),
        *rows("a-stranger", [["t1", "user_message", {"text": "Not ours"}], ["t1", "text", {"content": "x"}]]),
        *rows("a-unregistered", [["t1", "user_message", {"text": "Elsewhere"}], ["t1", "text", {"content": "x"}]]),
        *rows("a-old", [["t1", "user_message", {"text": "Before the window"}], ["t1", "text", {"content": "x"}]], start=-2 * HOUR),
        *rows("a-draft", [["t1", "user_message", {"text": "Codex draft"}], ["t1", "text", {"content": "x"}]], start=-HOUR // 3),
        *rows("a-thread", [["t2", "user_message", {"text": "Codex thread"}], ["t2", "tool_use", {"tool": "shell"}]], start=-HOUR // 4, provider="codex"),
        *rows("a-browser", [["t1", "user_message", {"text": "b"}], ["t1", "text", {"content": "x"}], [None, "render_error", {}, "browser"]]),
        *rows("a-many-lines", [["t1", "user_message", {"text": "\r\n\r\n" + "é" * 200}], ["t1", "context_added", {"via": "provider"}]]),
        *rows("a-renamed", [["t1", "user_message", {"text": "Typed prompt"}], ["t1", "system", {"subtype": "status"}]]),
        *rows("a-untitled", [["t1", "context_added", {"via": "provider"}], ["t1", "text", {"content": "x"}]]),
    ],
    "facts": facts(
        "a-tool", "a-approval", "a-resolved", "a-queued", "a-continued", "a-error-mid", "a-error-last", "a-just-opened", "a-ended", "a-closed",
        "a-cli", "a-extension", "a-subagent", "a-taken-up", "a-design", "a-assistant", "a-old", "thread-9", "a-browser", "a-many-lines",
        "a-renamed", "a-untitled",
        sessions={"a-draft": "thread-9", "a-thread": "thread-9"},
        unregistered={"a-unregistered": "/elsewhere"},
        providers={"thread-9": "codex", "a-approval": "claude"},
        titles={"a-renamed": "  Renamed chat\nignored", "a-resolved": ""},
        designs=["a-design"], assistants=["a-assistant"],
        managers={PROJ: "a-tool"}, parents={"a-queued": "a-tool"}, cards={"a-approval": 2},
    ),
})

# More cut-off chats than the list holds.
many = []
for i in range(33):
    many += rows("m-%02d" % i, [["t", "user_message", {"text": "chat %d" % i}], ["t", "text", {"content": "x"}]], start=-HOUR // 2 + i * 10)
cases.append({"name": "more chats than the list holds", "since": -HOUR, "runEnd": None, "rows": many, "facts": facts(*["m-%02d" % i for i in range(33)])})

# Background work.
def task(trace, items, start=-HOUR // 2, origin="ws"):
    return rows(trace, items, start=start, origin=origin)

started = lambda tid, use=None: ["t", "system", {"subtype": "task_started", "taskId": tid, **({"taskToolUseId": use} if use else {})}]
status = lambda tid, s, off=None: ["t", "system", {"subtype": "task_updated", "taskId": tid, "taskStatus": s}, "ws"] + ([off] if off is not None else [])
bash = lambda use, cmd, **more: ["t", "tool_use", {"tool": "Bash", "toolUseId": use, "input": {"command": cmd, **more}}]

cases.append({
    "name": "background work between turns, and the shutdown's kills",
    "since": -HOUR, "runEnd": -10_000,
    "rows": [
        *task("b-shell", [["t", "user_message", {"text": "Serve it"}], bash("u1", "PGPASSWORD=hunter2 npm run dev\nnext line"), started("task01", "u1"), ["t", "done", {}]]),
        *task("b-described", [bash("u1", "docker compose up", description="Start the stack with token=abc123secret"), started("task02", "u1"), ["t", "done", {}]]),
        *task("b-agent", [["t", "tool_use", {"tool": "Agent", "toolUseId": "u1", "input": {"description": "Review the diff"}}], started("task03", "u1"),
                          ["t", "tool_use", {"tool": "SendMessage", "toolUseId": "u2", "input": {"to": "reviewer"}}], started("task04", "u2"), ["t", "done", {}]]),
        *task("b-alive", [bash("u1", "tail -f log"), started("task05", "u1"), ["t", "done", {}]]),
        *task("b-ended", [bash("u1", "make"), started("task06", "u1"), status("task06", "completed"), ["t", "done", {}]]),
        *task("b-closed", [bash("u1", "make"), started("task07", "u1"), ["t", "run_closed", {}]]),
        *task("b-restarted", [started("task08"), status("task08", "completed"), started("task08"), ["t", "done", {}]]),
        *task("b-odd-id", [started("../etc"), started("ok_id.1-x"), ["t", "done", {}]]),
        *task("b-killed", [bash("u1", "mysql -uroot -pSecret shop"), started("task09", "u1"), status("task09", "killed", -30_000), ["t", "done", {}, "ws", -29_000]]),
        *task("b-killed-quiet", [bash("u1", "sshpass -p pw ssh host"), started("task10", "u1"), status("task10", "failed", -20_000)]),
        *task("b-killed-early", [bash("u1", "sleep"), started("task11", "u1"), status("task11", "killed", -200_000)]),
        *task("b-many", [started("k%d" % i) for i in range(7)] + [["t", "done", {}]]),
        *task("b-cli", [started("task12"), ["t", "done", {}]], origin="cli"),
        *task("b-cut", [["t", "user_message", {"text": "Mid-turn"}], bash("u1", "curl -u me:pw https://x"), started("task13", "u1"), status("task13", "killed", -5_000),
                        started("task14"), ["t", "tool_use", {"tool": "Read"}, "ws", -4_000]]),
        *task("b-design", [started("task15"), ["t", "done", {}]]),
        *rows("b-cli-late", [["t", "text", {"content": "late cli"}, "cli", -1_000]]),
    ],
    "facts": facts("b-shell", "b-described", "b-agent", "b-alive", "b-ended", "b-closed", "b-restarted", "b-odd-id", "b-killed", "b-killed-quiet",
                   "b-killed-early", "b-many", "b-cli", "b-cut", "b-design",
                   designs=["b-design"], outputs=[["b-alive", "task05"]], titles={"b-agent": "Agent chat"}, parents={"b-shell": "b-agent"}, cards={"b-shell": 1}),
})

cases.append({
    "name": "background work with no stop written: the run's end is its last row, cli rows aside",
    "since": -HOUR, "runEnd": None,
    "rows": [
        *task("c-killed", [bash("u1", "make"), started("task01", "u1"), status("task01", "killed", -100_000)]),
        *task("c-last", [["t", "text", {"content": "last word"}, "ws", -50_000]]),
        *rows("c-cli", [["t", "text", {"content": "cli keeps writing"}, "cli", -1_000]]),
    ],
    "facts": facts("c-killed", "c-last"),
})

commands = [
    "mysql -uroot -pSecret shop", "mysql -p shop", "mysqldump --password=hunter2 db", "psql postgres://me:pw@host/db",
    "curl -u me:secret https://x", "curl --user me:secret https://x", "tool --token abc --other 1", "tool --api-key=xyz", "x -Token 'quoted value'",
    "sshpass -p pw ssh host", "docker login -u me -p s3cret registry", "FOO_TOKEN=abc ./run", "$env:API_KEY = 'x'; run",
    "curl -H 'Authorization: Bearer abc.def'", "export PASSWORD=\"a b\"", "ls -p /tmp", "git push", "echo sk-abcdefghijklmnopqrstuvwxyz",
    "mariadb -pAlready[REDACTED] -pNext", "KEY=v cmd --key: value",
]
lines = [["", 10], ["\n\n  a  \n b", 10], ["x" * 12, 10], ["é" * 11, 10], ["😀" * 11, 10], ["\r\n\tline\r\nnext", 160], ["  nbsp  ", 5], ["﻿bom", 10]]

print(json.dumps({"restartAt": R, "cases": cases, "commands": commands, "lines": lines}, indent=1, ensure_ascii=False))
