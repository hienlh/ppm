#!/usr/bin/python3
"""Fixture-only agy entry point (login, /usage, and ACP stdio peer). Unexpected calls fail."""
import json
import os
import re
import sys
import threading
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path

assert os.environ["HOME"].startswith("/scratch/")
argv = sys.argv[1:]

if argv == ["acp", "--login"]:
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

if argv == ["-p", "/usage", "--output-format", "json"]:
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

if argv and argv[0] == "acp":
    assert os.environ["PPM_AI_CHAT"] == "1"
    home = Path(os.environ["HOME"])
    store = "antigravity-cli"
    if "--app-data-dir" in argv:
        idx = argv.index("--app-data-dir")
        if idx + 1 < len(argv):
            store = argv[idx + 1]

    write_lock = threading.Lock()

    def send(obj):
        with write_lock:
            sys.stdout.write(json.dumps(obj) + "\n")
            sys.stdout.flush()

    def notify_update(sid, update):
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": update}})

    MODELS = {
        "currentModelId": "gemini-4-neon-high",
        "availableModels": [
            {"modelId": "gemini-4-neon-low", "name": "Gemini 4 Neon (Low)"},
            {"modelId": "gemini-4-neon-high", "name": "Gemini 4 Neon (High)"},
            {"modelId": "gemini-4-carbon-high", "name": "Gemini 4 Carbon (High)"},
        ],
    }
    COMMANDS = [
        {"name": "goal", "description": "Run until goal is met"},
        {"name": "compact", "description": "Compact conversation"},
    ]

    state = {
        "sid": None,
        "model": "gemini-4-neon-high",
        "mode": "default",
        "step_idx": 0,
        "perm_events": {},
        "cancel_events": {},
        "mcp_servers": [],
        "open_method": None,
    }

    def append_transcript(sid, user_text, reply_text):
        logs_dir = home / ".gemini" / store / "brain" / sid / ".system_generated" / "logs"
        logs_dir.mkdir(parents=True, exist_ok=True)
        path = logs_dir / "transcript.jsonl"
        now = "2026-12-01T12:00:00.000Z"
        i0 = state["step_idx"]
        state["step_idx"] += 2
        with path.open("a") as f:
            f.write(
                json.dumps(
                    {
                        "step_index": i0,
                        "type": "USER_INPUT",
                        "created_at": now,
                        "content": f"<USER_REQUEST>\n{user_text}\n</USER_REQUEST>",
                    }
                )
                + "\n"
            )
            f.write(
                json.dumps(
                    {
                        "step_index": i0 + 1,
                        "type": "PLANNER_RESPONSE",
                        "status": "DONE",
                        "created_at": now,
                        "content": reply_text,
                    }
                )
                + "\n"
            )

    def handle_prompt(rpc_id, params):
        sid = params.get("sessionId") or state["sid"]
        blocks = params.get("prompt") or []
        raw_text = "".join(b.get("text", "") for b in blocks if b.get("type") == "text").strip()
        text = re.sub(r"<ppm-shared-context>[\s\S]*?</ppm-shared-context>\s*", "", raw_text).strip()

        if text == "CRASH":
            sys.stderr.write("fixture crash stderr\n")
            sys.stderr.flush()
            os._exit(42)

        if text == "ERR_RPC":
            send({"jsonrpc": "2.0", "id": rpc_id, "error": {"code": -32000, "message": "fixture prompt failure"}})
            return

        if text == "ERR_MAX_TOKENS":
            notify_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "partial..."}})
            send({"jsonrpc": "2.0", "id": rpc_id, "result": {"stopReason": "max_tokens"}})
            return

        if text == "/compact":
            time.sleep(0.05)
            send({"jsonrpc": "2.0", "id": rpc_id, "result": {"stopReason": "end_turn"}})
            return

        if text == "SLOW_CANCEL":
            ev = threading.Event()
            state["cancel_events"][sid] = ev
            notify_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "working..."}})
            cancelled = ev.wait(timeout=10.0)
            state["cancel_events"].pop(sid, None)
            if cancelled:
                with Path("/scratch/agy-cancel.log").open("a") as f:
                    f.write(f"CANCELLED:{sid}\n")
                send({"jsonrpc": "2.0", "id": rpc_id, "result": {"stopReason": "cancelled"}})
            else:
                send({"jsonrpc": "2.0", "id": rpc_id, "result": {"stopReason": "end_turn"}})
            return

        if text == "ASK_PERM":
            perm_rpc_id = 9001 + state["step_idx"]
            ev = threading.Event()
            holder = {"result": None}
            state["perm_events"][perm_rpc_id] = (ev, holder)
            send(
                {
                    "jsonrpc": "2.0",
                    "id": perm_rpc_id,
                    "method": "session/request_permission",
                    "params": {
                        "sessionId": sid,
                        "toolCall": {
                            "toolCallId": f"perm-{perm_rpc_id}",
                            "name": "run_command",
                            "args": {"CommandLine": "touch ask-perm-marker", "toolSummary": "Echo test"},
                        },
                        "options": [
                            {"optionId": "opt-allow", "kind": "allow_once"},
                            {"optionId": "opt-deny", "kind": "reject_once"},
                        ],
                    },
                }
            )
            ev.wait(timeout=10.0)
            state["perm_events"].pop(perm_rpc_id, None)
            outcome = (holder["result"] or {}).get("outcome") or {}
            chosen = outcome.get("optionId") or outcome.get("outcome") or "none"
            reply = f"PERM:{chosen}"
            notify_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}})
            append_transcript(sid, text, reply)
            send({"jsonrpc": "2.0", "id": rpc_id, "result": {"stopReason": "end_turn"}})
            return

        if text == "TEXT_THEN_THINK":
            # A thought after the answer started: the chat goes back to the thinking phase, then streams again.
            notify_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "lead "}})
            notify_update(sid, {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "mid"}})
            notify_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "tail"}})
            append_transcript(sid, text, "lead tail")
            send({"jsonrpc": "2.0", "id": rpc_id, "result": {"stopReason": "end_turn"}})
            return

        if text == "WHOAMI":
            reply = f"PID:{os.getpid()} SID:{sid}"
            notify_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}})
            append_transcript(sid, text, reply)
            send({"jsonrpc": "2.0", "id": rpc_id, "result": {"stopReason": "end_turn"}})
            return

        if text == "MCP_INFO":
            names = sorted(s.get("name", "") for s in state["mcp_servers"] if isinstance(s, dict))
            reply = json.dumps({"method": state["open_method"], "names": names})
            notify_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}})
            append_transcript(sid, text, reply)
            send({"jsonrpc": "2.0", "id": rpc_id, "result": {"stopReason": "end_turn"}})
            return

        if text.startswith("PROBE_MCP "):
            target = text.split(" ", 1)[1].strip()
            entry = next((s for s in state["mcp_servers"] if isinstance(s, dict) and s.get("name") == target), None)
            if not entry:
                reply = f"MCP_PROBE:{target}:MISSING"
            else:
                headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
                for h in entry.get("headers") or []:
                    if isinstance(h, dict) and h.get("name") and h.get("value"):
                        headers[h["name"]] = h["value"]
                body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}).encode("utf-8")
                req = urllib.request.Request(entry["url"], data=body, headers=headers, method="POST")
                try:
                    with urllib.request.urlopen(req, timeout=5) as resp:
                        raw = resp.read().decode("utf-8")
                        parsed = json.loads(raw)
                        tools = sorted(t.get("name", "") for t in (parsed.get("result") or {}).get("tools") or [])
                        reply = f"MCP_PROBE:{target}:{resp.status}:{','.join(tools)}"
                except urllib.error.HTTPError as e:
                    reply = f"MCP_PROBE:{target}:HTTP_{e.code}"
                except Exception as e:
                    reply = f"MCP_PROBE:{target}:ERR_{type(e).__name__}"
            notify_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}})
            append_transcript(sid, text, reply)
            send({"jsonrpc": "2.0", "id": rpc_id, "result": {"stopReason": "end_turn"}})
            return

        if text == "BG_TASK":
            sys_dir = home / ".gemini" / store / "brain" / sid / ".system_generated"
            (sys_dir / "tasks").mkdir(parents=True, exist_ok=True)
            (sys_dir / "messages").mkdir(parents=True, exist_ok=True)
            (sys_dir / "tasks" / "task-1.log").write_text("running\n")
            reply = "started bg task"
            notify_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}})
            append_transcript(sid, text, reply)
            send({"jsonrpc": "2.0", "id": rpc_id, "result": {"stopReason": "end_turn"}})

            def report_later(conv_id, msg_dir):
                time.sleep(0.3)
                (msg_dir / "report-1.json").write_text(json.dumps({"sender": f"{conv_id}/task-1", "content": "done"}))

            threading.Thread(target=report_later, args=(sid, sys_dir / "messages"), daemon=True).start()
            return

        if text == "A background task you started has finished. Continue from where you left off.":
            reply = "BG_CONTINUED"
            notify_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}})
            append_transcript(sid, text, reply)
            send({"jsonrpc": "2.0", "id": rpc_id, "result": {"stopReason": "end_turn"}})
            return

        if text == "OUT_OF_TURN":
            reply = "initial reply"
            notify_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}})
            append_transcript(sid, text, reply)
            send({"jsonrpc": "2.0", "id": rpc_id, "result": {"stopReason": "end_turn"}})

            def stream_late(conv_id):
                time.sleep(0.15)
                notify_update(conv_id, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "STREAMED_LATE"}})

            threading.Thread(target=stream_late, args=(sid,), daemon=True).start()
            return

        if text == "Continue from where you left off.":
            reply = "OOT_DONE"
            notify_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}})
            append_transcript(sid, text, reply)
            send({"jsonrpc": "2.0", "id": rpc_id, "result": {"stopReason": "end_turn"}})
            return

        # Default / HELLO turn: thinking + tool_call + tool_result + text + usage
        # Two chunks, as the agent streams its thought (ppm/30: each reaches the chat as its own `thinking` event).
        notify_update(sid, {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "think"}})
        notify_update(sid, {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "ing..."}})
        notify_update(
            sid,
            {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-1",
                "name": "read_file",
                "args": {"Path": "/scratch/hello.txt"},
            },
        )
        notify_update(
            sid,
            {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc-1",
                "status": "completed",
                "rawOutput": {"output": "file contents", "exit_code": 0},
            },
        )
        reply = f"Hello from ACP {state['model']} mode={state['mode']} prompt={text}"
        notify_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}})
        append_transcript(sid, text, reply)
        send(
            {
                "jsonrpc": "2.0",
                "id": rpc_id,
                "result": {
                    "stopReason": "end_turn",
                    "usage": {
                        "inputTokens": 100,
                        "outputTokens": 25,
                        "cachedReadTokens": 40,
                        "cachedWriteTokens": 10,
                    },
                },
            }
        )

    for raw_line in sys.stdin:
        line = raw_line.strip()
        if not line:
            continue
        msg = json.loads(line)
        rpc_id = msg.get("id")
        method = msg.get("method")
        params = msg.get("params") or {}

        # Response from PPM to our server request (e.g. session/request_permission)
        if rpc_id is not None and method is None:
            entry = state["perm_events"].get(rpc_id)
            if entry:
                ev, holder = entry
                holder["result"] = msg.get("result")
                ev.set()
            continue

        if method == "initialize":
            send(
                {
                    "jsonrpc": "2.0",
                    "id": rpc_id,
                    "result": {
                        "protocolVersion": 1,
                        "agentCapabilities": {},
                        "agentInfo": {"name": "fixture-agy", "version": "1.0.0"},
                    },
                }
            )
        elif method == "session/new":
            sid = str(uuid.uuid4())
            state["sid"] = sid
            state["open_method"] = "new"
            state["mcp_servers"] = params.get("mcpServers") or []
            notify_update(sid, {"sessionUpdate": "available_commands_update", "availableCommands": COMMANDS})
            send(
                {
                    "jsonrpc": "2.0",
                    "id": rpc_id,
                    "result": {
                        "sessionId": sid,
                        "models": MODELS,
                        "modes": {"currentModeId": state["mode"]},
                    },
                }
            )
        elif method == "session/load":
            sid = params["sessionId"]
            state["sid"] = sid
            state["open_method"] = "load"
            state["mcp_servers"] = params.get("mcpServers") or []
            # Emit available_commands_update (kept) AND historical replay updates (must be dropped!)
            notify_update(sid, {"sessionUpdate": "available_commands_update", "availableCommands": COMMANDS})
            notify_update(
                sid,
                {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "OLD_REPLAY_TEXT_MUST_NOT_APPEAR"},
                },
            )
            notify_update(
                sid,
                {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "old-tool-1",
                    "name": "read_file",
                    "args": {"Path": "/scratch/old.txt"},
                },
            )
            send(
                {
                    "jsonrpc": "2.0",
                    "id": rpc_id,
                    "result": {
                        "sessionId": sid,
                        "models": MODELS,
                        "modes": {"currentModeId": state["mode"]},
                    },
                }
            )
        elif method == "session/set_model":
            state["model"] = params["modelId"]
            send({"jsonrpc": "2.0", "id": rpc_id, "result": {}})
        elif method == "session/set_mode":
            state["mode"] = params["modeId"]
            send({"jsonrpc": "2.0", "id": rpc_id, "result": {}})
        elif method == "session/prompt":
            threading.Thread(target=handle_prompt, args=(rpc_id, params), daemon=True).start()
        elif method == "session/cancel":
            sid = params.get("sessionId") or state["sid"]
            ev = state["cancel_events"].get(sid)
            if ev:
                ev.set()
        elif rpc_id is not None:
            send({"jsonrpc": "2.0", "id": rpc_id, "error": {"code": -32601, "message": f"Unknown method {method}"}})
    sys.exit(0)

sys.exit("unexpected agy fixture command: " + repr(argv))
