#!/usr/bin/python3
"""Deterministic fake Claude CLI for paired p8-digest & chat lifecycle contract tests.
Runs inside bwrap with HOME=/scratch/home and never touches the host."""
import json
import os
import pathlib
import select
import sys
import time
import uuid

assert os.environ["HOME"] == "/scratch/home"

if sys.argv[1:3] == ["auth", "status"]:
    print(json.dumps({
        "loggedIn": True,
        "authMethod": "api_key",
        "email": "digest-fixture@example.invalid",
    }), flush=True)
    sys.exit(0)

args = sys.argv[1:]
session = next(
    (args[args.index(k) + 1] for k in ("--session-id", "--resume") if k in args),
    str(uuid.uuid4()),
)
side = "rs" if os.environ.get("PPM_RS_PORT") and str(os.getcwd()).endswith("-rs") else (
    "ts" if str(os.getcwd()).endswith("-ts") else "any"
)
log_path = pathlib.Path("/scratch/digest-claude-log.jsonl")


def send(frame):
    print(json.dumps(frame), flush=True)


def append_log(entry):
    with log_path.open("a", encoding="utf-8") as f:
        f.write(json.dumps(entry, ensure_ascii=False) + "\n")


last_uuid_by_session = {}


def _transcript_target(sid):
    base = pathlib.Path(os.environ.get("CLAUDE_CONFIG_DIR", "/scratch/home/.claude"))
    assert str(base).startswith("/scratch/")
    slug = "".join(c if c.isalnum() else "-" for c in os.getcwd())
    try:
        file_sid = str(uuid.UUID(sid))
    except Exception:
        file_sid = sid
    target = base / "projects" / slug / f"{file_sid}.jsonl"
    target.parent.mkdir(parents=True, exist_ok=True)
    parent = last_uuid_by_session.get(file_sid)
    if parent is None and target.exists():
        for line in reversed(target.read_text(encoding="utf-8").splitlines()):
            if line.strip():
                try:
                    parent = json.loads(line).get("uuid")
                    if parent:
                        break
                except Exception:
                    pass
    return file_sid, target, parent


def record_user_record(sid, user_text):
    file_sid, target, parent = _transcript_target(sid)
    u_rec = {
        "type": "user",
        "sessionId": sid,
        "uuid": str(uuid.uuid4()),
        "parentUuid": parent,
        "timestamp": "2026-12-01T08:00:00.000Z",
        "message": {"role": "user", "content": user_text},
    }
    last_uuid_by_session[file_sid] = u_rec["uuid"]
    with target.open("a", encoding="utf-8") as f:
        f.write(json.dumps(u_rec, ensure_ascii=False) + "\n")


def record_assistant_record(sid, assistant_text):
    file_sid, target, parent = _transcript_target(sid)
    a_rec = {
        "type": "assistant",
        "sessionId": sid,
        "uuid": str(uuid.uuid4()),
        "parentUuid": parent,
        "timestamp": "2026-12-01T08:00:01.000Z",
        "message": {
            "role": "assistant",
            "model": "fixture",
            "type": "message",
            "id": str(uuid.uuid4()),
            "content": [{"type": "text", "text": assistant_text}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 10, "output_tokens": 5},
        },
    }
    last_uuid_by_session[file_sid] = a_rec["uuid"]
    with target.open("a", encoding="utf-8") as f:
        f.write(json.dumps(a_rec, ensure_ascii=False) + "\n")


def record_transcript(sid, user_text, assistant_text):
    record_user_record(sid, user_text)
    record_assistant_record(sid, assistant_text)


def emit_turn_finish(sid, reply, subtype="success", is_error=False):
    msg = {
        "role": "assistant",
        "model": "fixture",
        "type": "message",
        "id": str(uuid.uuid4()),
        "content": [{"type": "text", "text": reply}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 10, "output_tokens": 5},
    }
    if reply:
        send({
            "type": "stream_event",
            "session_id": sid,
            "uuid": str(uuid.uuid4()),
            "parent_tool_use_id": None,
            "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": reply}},
        })
        send({
            "type": "assistant",
            "session_id": sid,
            "uuid": str(uuid.uuid4()),
            "parent_tool_use_id": None,
            "message": msg,
        })
    send({
        "type": "result",
        "subtype": subtype,
        "session_id": sid,
        "uuid": str(uuid.uuid4()),
        "is_error": is_error,
        "duration_ms": 1,
        "duration_api_ms": 1,
        "num_turns": 1,
        "result": reply,
        "total_cost_usd": 0,
        "usage": msg["usage"],
        "modelUsage": {},
        "permission_denials": [],
    })


def extract_text(content):
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        parts = [b.get("text", "") for b in content if isinstance(b, dict) and b.get("type") == "text"]
        return "\n".join(parts)
    return json.dumps(content, ensure_ascii=False)


def read_frame_nonblocking(timeout_s=0.02):
    r, _, _ = select.select([sys.stdin], [], [], timeout_s)
    if not r:
        return None
    line = sys.stdin.readline()
    if not line:
        return "EOF"
    line = line.strip()
    if not line:
        return None
    return json.loads(line)


pending_users = []
user_prompt_submit_cb = None


def fire_user_prompt_submit(prompt_text):
    if not user_prompt_submit_cb:
        return
    req_id = f"ups-{uuid.uuid4().hex[:8]}"
    send({
        "type": "control_request",
        "request_id": req_id,
        "request": {
            "subtype": "hook_callback",
            "callback_id": user_prompt_submit_cb,
            "input": {
                "hook_event_name": "UserPromptSubmit",
                "prompt_id": str(uuid.uuid4()),
                "prompt": prompt_text,
            },
        },
    })
    deadline = time.monotonic() + 5.0
    while time.monotonic() < deadline:
        nxt = read_frame_nonblocking(0.02)
        if nxt == "EOF":
            return
        if nxt is None:
            continue
        if nxt.get("type") == "control_response" and nxt.get("response", {}).get("request_id") == req_id:
            return
        if nxt.get("type") == "user":
            pending_users.append(nxt)
        elif nxt.get("type") == "control_request":
            send({"type": "control_response", "response": {"subtype": "success", "request_id": nxt["request_id"], "response": {}}})


def handle_user(frame):
    global session
    session = frame.get("session_id") or session
    text = extract_text(frame.get("message", {}).get("content", ""))
    prio = frame.get("priority")
    fire_user_prompt_submit(text)
    append_log({
        "kind": "user",
        "cwd": os.getcwd(),
        "session": session,
        "priority": prio,
        "content": text,
    })

    if "fixture-hold:" in text:
        tag = text.split("fixture-hold:", 1)[1].strip().split()[0]
        record_user_record(session, text)
        send({
            "type": "stream_event",
            "session_id": session,
            "uuid": str(uuid.uuid4()),
            "parent_tool_use_id": None,
            "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": f"hold-open:{tag}"}},
        })
        pathlib.Path(f"/scratch/hold-open-{tag}").write_text(session, encoding="utf-8")
        steered_texts = []
        interrupted = False
        deadline = time.monotonic() + 90.0
        while time.monotonic() < deadline:
            if pathlib.Path(f"/scratch/hold-release-{tag}").exists():
                break
            nxt = read_frame_nonblocking(0.02)
            if nxt == "EOF":
                return False
            if nxt is None:
                continue
            if nxt.get("type") == "control_request":
                sub = (nxt.get("request") or {}).get("subtype")
                req_id = nxt["request_id"]
                if sub == "background_tasks":
                    send({"type": "control_response", "response": {"subtype": "success", "request_id": req_id, "response": {"backgrounded": True}}})
                elif sub == "interrupt":
                    send({"type": "control_response", "response": {"subtype": "success", "request_id": req_id, "response": {}}})
                    interrupted = True
                    break
                else:
                    send({"type": "control_response", "response": {"subtype": "success", "request_id": req_id, "response": {}}})
            elif nxt.get("type") == "user":
                s_text = extract_text(nxt.get("message", {}).get("content", ""))
                s_prio = nxt.get("priority")
                append_log({
                    "kind": "mid_turn_user",
                    "cwd": os.getcwd(),
                    "session": session,
                    "priority": s_prio,
                    "content": s_text,
                    "held_tag": tag,
                })
                if s_prio == "later":
                    # A `later` message never joins the running turn; run it as its own turn after this one finishes.
                    pending_users.append(nxt)
                else:
                    if nxt.get("uuid"):
                        send({"type": "command_lifecycle", "state": "started", "command_uuid": nxt["uuid"]})
                    fire_user_prompt_submit(s_text)
                    steered_texts.append(s_text)
                    send({
                        "type": "stream_event",
                        "session_id": session,
                        "uuid": str(uuid.uuid4()),
                        "parent_tool_use_id": None,
                        "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": f" steered:{s_text}"}},
                    })
                    break
        if interrupted:
            record_assistant_record(session, f"hold-interrupted:{tag}")
            emit_turn_finish(session, f"hold-interrupted:{tag}", subtype="error_during_execution", is_error=True)
            return True
        reply = f"hold-done:{tag}" + (f" steered={','.join(steered_texts)}" if steered_texts else "")
        record_assistant_record(session, reply)
        emit_turn_finish(session, reply)
        return True

    if "fixture-bg:" in text:
        # A turn that starts a background task and ends while the task still runs, as `run_in_background` does.
        # The turn holds until /scratch/bg-turn-release-<tag>; the task runs until /scratch/bg-release-<tag>.
        # Between the two, the CLI is idle: a prompt it gets runs as its own turn at once. When the task ends, the
        # CLI says so (task_notification) and carries on by itself with a turn no message opened.
        tag = text.split("fixture-bg:", 1)[1].strip().split()[0]
        task, tool = f"bg-{tag}", f"tu-bg-{tag}"
        record_user_record(session, text)
        send({"type": "system", "subtype": "task_started", "session_id": session, "task_id": task,
              "tool_use_id": tool, "description": "background wait", "task_type": "local_bash"})
        send({
            "type": "stream_event",
            "session_id": session,
            "uuid": str(uuid.uuid4()),
            "parent_tool_use_id": None,
            "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": f"bg-open:{tag}"}},
        })
        pathlib.Path(f"/scratch/bg-open-{tag}").write_text(session, encoding="utf-8")
        deadline = time.monotonic() + 90.0
        while time.monotonic() < deadline and not pathlib.Path(f"/scratch/bg-turn-release-{tag}").exists():
            nxt = read_frame_nonblocking(0.02)
            if nxt == "EOF":
                return False
            if nxt is None:
                continue
            if nxt.get("type") == "control_request":
                send({"type": "control_response", "response": {"subtype": "success", "request_id": nxt["request_id"], "response": {}}})
            elif nxt.get("type") == "user":
                append_log({"kind": "mid_turn_user", "cwd": os.getcwd(), "session": session,
                            "priority": nxt.get("priority"), "content": extract_text(nxt.get("message", {}).get("content", "")), "held_tag": tag})
                pending_users.append(nxt)
        record_assistant_record(session, f"bg-turn-done:{tag}")
        emit_turn_finish(session, f"bg-turn-done:{tag}")
        deadline = time.monotonic() + 90.0
        while time.monotonic() < deadline and not pathlib.Path(f"/scratch/bg-release-{tag}").exists():
            nxt = pending_users.pop(0) if pending_users else read_frame_nonblocking(0.02)
            if nxt == "EOF":
                return False
            if nxt is None:
                continue
            if nxt.get("type") == "control_request":
                send({"type": "control_response", "response": {"subtype": "success", "request_id": nxt["request_id"], "response": {}}})
            elif nxt.get("type") == "user":
                if nxt.get("uuid"):
                    send({"type": "command_lifecycle", "state": "started", "command_uuid": nxt["uuid"]})
                if not handle_user(nxt):
                    return False
        send({"type": "system", "subtype": "task_notification", "session_id": session, "task_id": task,
              "tool_use_id": tool, "status": "completed", "output_file": f"/scratch/{task}.output", "summary": "background wait done"})
        record_assistant_record(session, f"bg-followup:{tag}")
        emit_turn_finish(session, f"bg-followup:{tag}")
        return True

    if "fixture-ask-approval:" in text:
        tag = text.split("fixture-ask-approval:", 1)[1].strip().split()[0]
        req_id = f"ask-{tag}-{uuid.uuid4().hex[:8]}"
        send({
            "type": "control_request",
            "request_id": req_id,
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "AskUserQuestion",
                "tool_use_id": f"tu-{tag}",
                "input": {
                    "questions": [{
                        "question": f"Approve {tag}?",
                        "header": "Check",
                        "options": [
                            {"label": "Yes", "description": "Proceed"},
                            {"label": "No", "description": "Stop"},
                        ],
                        "multiSelect": False,
                    }]
                },
            },
        })
        behavior = "timeout"
        deadline = time.monotonic() + 15.0
        while time.monotonic() < deadline:
            nxt = read_frame_nonblocking(0.02)
            if nxt == "EOF":
                return False
            if nxt is None:
                continue
            if nxt.get("type") == "control_response" and nxt.get("response", {}).get("request_id") == req_id:
                resp = nxt["response"].get("response") or {}
                behavior = resp.get("behavior", "unknown")
                updated = resp.get("updatedInput") or {}
                has_answers = 1 if isinstance(updated.get("answers"), dict) and len(updated.get("answers")) > 0 else 0
                behavior = f"{behavior}:{has_answers}"
                break
            if nxt.get("type") == "control_request":
                sub = (nxt.get("request") or {}).get("subtype")
                send({"type": "control_response", "response": {"subtype": "success", "request_id": nxt["request_id"], "response": {}}})
                if sub == "interrupt":
                    behavior = "interrupted"
                    break
            elif nxt.get("type") == "user":
                pending_users.append(nxt)
        reply = f"approval-outcome:{tag}:{behavior}"
        record_transcript(session, text, reply)
        emit_turn_finish(session, reply)
        return True

    if "Morning digest." in text:
        reply = "Digest ask noted."
        record_transcript(session, text, reply)
        emit_turn_finish(session, reply)
        return True

    reply = f"ok:{text[:48]}"
    record_transcript(session, text, reply)
    emit_turn_finish(session, reply)
    return True


while True:
    if pending_users:
        nxt = pending_users.pop(0)
        if not handle_user(nxt):
            break
        continue
    line = sys.stdin.readline()
    if not line:
        break
    line = line.strip()
    if not line:
        continue
    frame = json.loads(line)
    if frame.get("type") == "control_request":
        req = frame.get("request") or {}
        sub = req.get("subtype")
        if sub == "initialize":
            hooks = req.get("hooks") or {}
            ups = hooks.get("UserPromptSubmit") or []
            if ups and isinstance(ups[0], dict):
                cbs = ups[0].get("hookCallbackIds") or []
                if cbs:
                    user_prompt_submit_cb = cbs[0]
        send({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": frame["request_id"],
                "response": {"commands": [], "models": [], "agents": [], "account": {}},
            },
        })
        if sub == "initialize":
            send({"type": "system", "subtype": "init", "session_id": session, "mcp_servers": []})
    elif frame.get("type") == "user":
        if not handle_user(frame):
            break
