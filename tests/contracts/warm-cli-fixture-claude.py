#!/usr/bin/python3
"""Fake Claude CLI for the paired p15-warm-cli suite (gap #13, the warm Claude CLI).

- Every process logs its start to /scratch/warm-spawns.jsonl and every turn to
  /scratch/warm-capture-<session>.jsonl with its pid, so the suite sees which process ran a turn.
- A message `HOLD:<name>` keeps its turn open until /scratch/warm-release-<name> exists, so the
  suite can ask the CLI things mid-turn. stdin is read on its own thread meanwhile, as the real
  CLI answers control requests while a turn runs.
- `get_context_usage` and `side_question` are answered with fixed data; a question `NULL` gets a
  null answer, `ERR` an error, `HANG` nothing (its `control_cancel_request` is logged to
  /scratch/warm-cancels.jsonl).
- `--worktree <name>` (ppm/46, G12 c3): the process works in `<cwd>/.claude/worktrees/<name>` (a real `git worktree add` when
  the project is a repository), reports that as its `init` cwd, writes its transcript under that folder and, resumed
  later without the flag, goes back there by itself, as the real CLI does. Logged as `worktree` in warm-spawns.jsonl.
- A push tagged with a `uuid` (a message queued behind the running turn) is reported `command_lifecycle started` when
  its turn begins, and `cancel_async_message` takes it back while it waits, unless its text's last line starts with
  `STARTED:` (the CLI has begun reading it); each answer is logged to /scratch/warm-async-cancels.jsonl (ppm/48).
- `FGOUT:<name>` runs a foreground Bash whose output is written over two seconds; `BGSHELL:refuse<name>` a background
  shell `stop_task` refuses to stop, which the model kills when asked to call KillShell (ppm/47).
"""
import json
import os
import pathlib
import queue
import subprocess
import sys
import threading
import time
import uuid

assert os.environ["HOME"] == "/scratch/home"

if sys.argv[1:3] == ["auth", "status"]:
    print(json.dumps({"loggedIn": True, "authMethod": "api_key", "email": "warm-fixture@example.invalid"}), flush=True)
    sys.exit(0)

# The SDK passes some flags as `--flag=value` (a TS spare does, for every flag): read both forms.
args = [part for a in sys.argv[1:] for part in (a.split("=", 1) if a.startswith("--") and "=" in a else [a])]
def opt(name):
    """An option's value (`--name=value` is split into two parts above)."""
    return args[args.index(name) + 1] if name in args and args.index(name) + 1 < len(args) else None


session = next((args[args.index(k) + 1] for k in ("--session-id", "--resume") if k in args), "")
pid = os.getpid()
# ppm/46: the folder the CLI works in. `--worktree` makes (and remembers) one; a resume goes back to the one remembered.
worktree_name = opt("--worktree")
chat_cwd = os.getcwd()
worktree_state = pathlib.Path(f"/scratch/warm-worktree-{session}")
if worktree_name:
    chat_cwd = os.path.join(os.getcwd(), ".claude", "worktrees", worktree_name)
    made = subprocess.run(["git", "-C", os.getcwd(), "worktree", "add", "-q", "-b", "worktree-" + worktree_name, chat_cwd],
                          capture_output=True)
    if made.returncode != 0:
        pathlib.Path(chat_cwd).mkdir(parents=True, exist_ok=True)
    worktree_state.write_text(chat_cwd)
elif worktree_state.exists():
    chat_cwd = worktree_state.read_text()
# The mode the process runs turns in: its `--permission-mode`, then whatever `set_permission_mode` last said (a warm
# spare is started before its chat is known and told its mode afterwards).
current_mode = opt("--permission-mode")
out_lock = threading.Lock()
turns = queue.Queue()
last_uuid = None
# ppm/36 G12(c): set once `stop_task` stops this process's background shell (`BGLIST:<name>`).
bg_stopped = threading.Event()
# ppm/47 G12(k): background shells (`BGSHELL:refuse<name>`) this CLI refuses to stop with `stop_task`, by task id, left
# running until the model's KillShell ends them.
refused = {}


def log(path, record):
    with open(path, "a", encoding="utf-8") as f:
        f.write(json.dumps(record, ensure_ascii=False) + "\n")


def send(frame):
    with out_lock:
        print(json.dumps(frame), flush=True)


log("/scratch/warm-spawns.jsonl", {
    "pid": pid,
    "session": session,
    "flag": "--resume" if "--resume" in args else "--session-id" if "--session-id" in args else None,
    "mode": opt("--permission-mode"),
    "model": opt("--model"),
    # ppm/30 G10: the thinking flags the server's turn options put on the command line.
    "thinking": opt("--thinking"),
    "maxThinking": opt("--max-thinking-tokens"),
    # ppm/31 G11: the effort the server's turn options put on the command line.
    "effort": opt("--effort"),
    # ppm/46 G12(c3): the worktree the server's first spawn asked for, and where the process works.
    "worktree": worktree_name,
    "cwd": chat_cwd,
    "at": time.time(),
})


def write_transcript(sid, user_text, assistant_text):
    global last_uuid
    base = pathlib.Path(os.environ.get("CLAUDE_CONFIG_DIR", "/scratch/home/.claude"))
    assert str(base).startswith("/scratch/")
    slug = "".join(c if c.isalnum() else "-" for c in chat_cwd)
    target = base / "projects" / slug / f"{sid}.jsonl"
    target.parent.mkdir(parents=True, exist_ok=True)
    u_uuid, a_uuid = str(uuid.uuid4()), str(uuid.uuid4())
    records = [
        {"type": "user", "sessionId": sid, "uuid": u_uuid, "parentUuid": last_uuid,
         "timestamp": "2026-12-04T08:00:00.000Z", "message": {"role": "user", "content": user_text}},
        {"type": "assistant", "sessionId": sid, "uuid": a_uuid, "parentUuid": u_uuid,
         "timestamp": "2026-12-04T08:00:01.000Z",
         "message": {"role": "assistant", "model": "fixture", "type": "message", "id": str(uuid.uuid4()),
                     "content": [{"type": "text", "text": assistant_text}], "stop_reason": "end_turn",
                     "usage": {"input_tokens": 1, "output_tokens": 1}}},
    ]
    last_uuid = a_uuid
    with target.open("a", encoding="utf-8") as f:
        for r in records:
            f.write(json.dumps(r, ensure_ascii=False) + "\n")


CONTEXT_USAGE = {
    "model": "claude-fixture",
    "percentage": 12.6,
    "totalTokens": 25210.4,
    "maxTokens": 200000,
    "categories": [
        {"id": "system_prompt", "name": "System prompt", "tokens": 3100.5, "kind": "used"},
        {"id": "messages", "name": "Messages", "tokens": 18000},
        {"name": "MCP tools", "tokens": 9000, "isDeferred": True},
        {"id": "autocompact", "name": "Autocompact buffer", "tokens": 4110, "kind": "buffer"},
        {"id": "free_space", "name": "Free space", "tokens": 174790},
        {"id": "memory", "name": "Memory files", "tokens": 0},
    ],
}


def answer_control(frame):
    global current_mode
    req = frame.get("request", {})
    rid = frame["request_id"]
    sub = req.get("subtype")
    log("/scratch/warm-controls.jsonl", {"pid": pid, "subtype": sub, "mode": req.get("mode")})
    if sub == "set_permission_mode":
        current_mode = req.get("mode")
        send({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": {}}})
    elif sub == "get_context_usage":
        usage = dict(CONTEXT_USAGE, detail=req.get("detail"))
        send({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": usage}})
    elif sub == "side_question":
        q = req.get("question")
        log("/scratch/warm-questions.jsonl", {"pid": pid, "session": session, "question": q})
        if q == "HANG":
            return
        if q == "ERR":
            send({"type": "control_response", "response": {"subtype": "error", "request_id": rid, "error": "side question refused by fixture"}})
            return
        answer = None if q == "NULL" else f"btw:{q}"
        send({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": {"response": answer, "synthetic": False}}})
    elif sub == "stop_task":
        # ppm/36 G12(c): the Tasks tab's Stop. Only this process's running shell can be stopped; anything else is an
        # error, as a CLI that holds no such task answers.
        tid = req.get("task_id")
        log("/scratch/warm-stops.jsonl", {"pid": pid, "session": session, "task_id": tid})
        if tid in refused:
            send({"type": "control_response", "response": {"subtype": "error", "request_id": rid, "error": f"Task {tid} could not be stopped"}})
            return
        if tid not in (f"bg-{pid}", f"sh-{pid}") or bg_stopped.is_set():
            send({"type": "control_response", "response": {"subtype": "error", "request_id": rid, "error": f"No task {tid}"}})
            return
        send({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": {}}})
        bg_stopped.set()
    elif sub == "cancel_async_message":
        # ppm/48: the queue's edit and delete. A push still waiting comes back; one the CLI started reading does not.
        tagged = req.get("message_uuid")
        cancelled = False
        with turns.mutex:
            for f in list(turns.queue):
                if f is not None and f.get("uuid") == tagged and not frame_text(f).rsplit("\n", 1)[-1].startswith("STARTED:"):
                    turns.queue.remove(f)
                    cancelled = True
                    break
        log("/scratch/warm-async-cancels.jsonl", {"pid": pid, "session": session, "uuid": tagged, "cancelled": cancelled})
        send({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": {"cancelled": cancelled}}})
    elif sub == "get_settings":
        # ppm/36 G12(b): what the CLI reports at a turn's init. A settings file pins the effort to medium below an
        # organisation's cap of high, so the effort sent is not the one the CLI was started with.
        model = opt("--model") or "claude-opus-5-5"
        send({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": {
            "sources": [
                {"source": "userSettings", "settings": {"env": {"CLAUDE_CODE_EFFORT_LEVEL": "medium"}}},
                None,
                {"source": "policySettings", "settings": {"maxEffortLevel": "high", "modelSettings": {model: {"maxEffortLevel": "xhigh"}}}},
            ],
            "applied": {"model": model, "effort": "medium"},
        }}})
    else:
        # The models a turn's `initialize` lists, with the levels each takes (`supportedEffortLevels`).
        models = [
            {"value": "claude-opus-5-5", "resolvedModel": "claude-opus-5-5", "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"]},
            {"value": "sonnet[1m]", "resolvedModel": "claude-sonnet-5-5[1m]", "supportedEffortLevels": ["low", "medium", "high", "extra"]},
        ]
        send({"type": "control_response", "response": {"subtype": "success", "request_id": rid,
              "response": {"commands": [], "models": models, "agents": [], "account": {}}}})


def frame_text(frame):
    content = frame["message"]["content"]
    return content if isinstance(content, str) else "\n".join(
        b.get("text", "") for b in content if isinstance(b, dict) and b.get("type") == "text")


def run_turns():
    global session
    seq = 0
    while True:
        frame = turns.get()
        if frame is None:
            return
        seq += 1
        session = frame.get("session_id") or session
        typed = frame_text(frame)
        if frame.get("uuid") and frame.get("priority"):
            send({"type": "command_lifecycle", "command_uuid": frame["uuid"], "state": "started", "session_id": session,
                  "uuid": str(uuid.uuid4())})
        log(f"/scratch/warm-capture-{session}.jsonl", {"pid": pid, "seq": seq, "sessionId": session, "content": typed, "mode": current_mode})
        if typed.rsplit("\n", 1)[-1].startswith("PREINIT:"):
            # ppm/36 G12(e): a turn held before the CLI says anything, so a socket opens a chat whose entry exists
            # but whose turn has reported nothing yet.
            name = typed.rsplit("\n", 1)[-1].split(":", 1)[1]
            log(f"/scratch/warm-holding-{name}", {"pid": pid})
            while not pathlib.Path(f"/scratch/warm-release-{name}").exists():
                time.sleep(0.02)
        send({"type": "system", "subtype": "init", "session_id": session, "uuid": str(uuid.uuid4()),
              "cwd": chat_cwd, "tools": [], "mcp_servers": [], "model": "claude-fixture",
              "permissionMode": "default", "slash_commands": [], "apiKeySource": "none"})
        last = typed.rsplit("\n", 1)[-1]
        if last.startswith("REPLAY:"):
            # ppm/31 G11: part of a turn streamed before it is held, for a socket that joins or resyncs mid-turn.
            send({"type": "stream_event", "session_id": session, "uuid": str(uuid.uuid4()), "parent_tool_use_id": None,
                  "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "partial "}}})
            send({"type": "assistant", "session_id": session, "uuid": str(uuid.uuid4()), "parent_tool_use_id": None,
                  "message": {"id": str(uuid.uuid4()), "type": "message", "role": "assistant", "model": "claude-fixture",
                              "content": [{"type": "tool_use", "id": "toolu_replay", "name": "Bash", "input": {"command": "echo hi"}}],
                              "stop_reason": "tool_use", "usage": {"input_tokens": 1, "output_tokens": 1}}})
            send({"type": "user", "session_id": session, "uuid": str(uuid.uuid4()), "parent_tool_use_id": None,
                  "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_replay", "content": "hi"}]}})
        if last.startswith("HOLD:") or last.startswith("REPLAY:"):
            name = last.split(":", 1)[1]
            log(f"/scratch/warm-holding-{name}", {"pid": pid})
            release = pathlib.Path(f"/scratch/warm-release-{name}")
            while not release.exists():
                time.sleep(0.02)
        if last == "SUBPHASE":
            # A subagent's thinking and text, streamed while the top-level answer is under way: TS's socket leaves
            # the phase alone for them (ppm/30).
            for parent, kind, value in [(None, "text_delta", "lead "), ("toolu_sub", "thinking_delta", "sub-think"),
                                        ("toolu_sub", "text_delta", "sub-text")]:
                field = "thinking" if kind == "thinking_delta" else "text"
                send({"type": "stream_event", "session_id": session, "uuid": str(uuid.uuid4()), "parent_tool_use_id": parent,
                      "event": {"type": "content_block_delta", "index": 0, "delta": {"type": kind, field: value}}})
        if last == "NESTFLOOD":
            # ppm/31: more of a subagent's children than the turn's replay keeps for them (TS MAX_NESTED_TURN_EVENTS, 2,000).
            for i in range(2003):
                send({"type": "stream_event", "session_id": session, "uuid": str(uuid.uuid4()), "parent_tool_use_id": "toolu_flood",
                      "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": f"n{i} "}}})
                if i % 100 == 99:
                    time.sleep(0.02)
        if last == "BGTASK" or last.startswith("BGFOLLOW:"):
            # ppm/36 G12 review: a background task the turn leaves running, so the chat is idle while its CLI is busy.
            send({"type": "system", "subtype": "task_started", "session_id": session, "uuid": str(uuid.uuid4()),
                  "task_id": f"bg-{pid}", "status": "running"})
        if last.startswith('Call the KillShell tool with task_id "') and last.split('"')[1] in refused:
            # ppm/47 G12(k): the server's instruction, after `stop_task` failed: the model stops the shell itself.
            name, tid, tool_use, out_path, proc = refused.pop(last.split('"')[1])
            send({"type": "assistant", "session_id": session, "uuid": str(uuid.uuid4()), "parent_tool_use_id": None,
                  "message": {"id": str(uuid.uuid4()), "type": "message", "role": "assistant", "model": "claude-fixture",
                              "content": [{"type": "tool_use", "id": f"toolu_kill_{pid}", "name": "KillShell",
                                           "input": {"task_id": tid}}],
                              "stop_reason": "tool_use", "usage": {"input_tokens": 1, "output_tokens": 1}}})
            proc.kill()
            proc.wait()
            send({"type": "system", "subtype": "task_notification", "session_id": session, "uuid": str(uuid.uuid4()),
                  "task_id": tid, "tool_use_id": tool_use, "status": "killed", "output_file": out_path, "summary": "killed"})
            send({"type": "user", "session_id": session, "uuid": str(uuid.uuid4()), "parent_tool_use_id": None,
                  "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": f"toolu_kill_{pid}",
                              "content": f"Successfully killed shell: {tid}"}]}})
        if last.startswith("FGOUT:"):
            # ppm/47 G12(j): a foreground command that writes its output over two seconds, a line split across two
            # writes, while the tool card waits. A server streams it from its `.output` file (found through the process's
            # stdout) until the result; a line written after the result is never sent.
            name = last.split(":", 1)[1]
            tasks_dir = pathlib.Path(f"/scratch/warm-shells/{session}/tasks")
            tasks_dir.mkdir(parents=True, exist_ok=True)
            out_path = tasks_dir / f"fg-{pid}.output"
            command = (f"echo fgout-{name}-{pid}-1; sleep 0.5; echo two; sleep 0.5; printf par; sleep 0.5; echo tial; "
                       f"while kill -0 {pid} 2>/dev/null; do sleep 0.1; done")
            with open(out_path, "w") as out:
                proc = subprocess.Popen(["bash", "-c", command], stdout=out, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
            tool_use = f"toolu_fg_{pid}"
            send({"type": "assistant", "session_id": session, "uuid": str(uuid.uuid4()), "parent_tool_use_id": None,
                  "message": {"id": str(uuid.uuid4()), "type": "message", "role": "assistant", "model": "claude-fixture",
                              "content": [{"type": "tool_use", "id": tool_use, "name": "Bash",
                                           "input": {"command": command, "description": "count"}}],
                              "stop_reason": "tool_use", "usage": {"input_tokens": 1, "output_tokens": 1}}})
            time.sleep(2.2)
            send({"type": "user", "session_id": session, "uuid": str(uuid.uuid4()), "parent_tool_use_id": None,
                  "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": tool_use,
                              "content": f"fgout-{name}-{pid}-1\ntwo\npartial"}]}})
            time.sleep(0.3)
            with open(out_path, "a") as out:
                out.write("late\n")
            time.sleep(0.6)
            proc.kill()
            proc.wait()
        shell = None
        if last.startswith("BGSHELL:"):
            # ppm/36 G12(c2): a real background command (`Bash` with `run_in_background`), writing to its own
            # `tasks/<id>.output` as the CLI's do, so a server finds that file the way TS's spy does (its process's
            # stdout). It ends when the fixture kills it by its pid, or when this process is gone.
            name = last.split(":", 1)[1]
            tid = f"sh-{pid}"
            tasks_dir = pathlib.Path(f"/scratch/warm-shells/{session}/tasks")
            tasks_dir.mkdir(parents=True, exist_ok=True)
            out_path = tasks_dir / f"{tid}.output"
            command = f"echo bgshell-{name}-{pid}; while kill -0 {pid} 2>/dev/null; do sleep 0.1; done"
            with open(out_path, "w") as out:
                proc = subprocess.Popen(["bash", "-c", command], stdout=out, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
            log("/scratch/warm-shells.jsonl", {"pid": pid, "session": session, "name": name, "shellPid": proc.pid})
            shell = (name, tid, f"toolu_sh_{pid}", str(out_path), proc)
            send({"type": "assistant", "session_id": session, "uuid": str(uuid.uuid4()), "parent_tool_use_id": None,
                  "message": {"id": str(uuid.uuid4()), "type": "message", "role": "assistant", "model": "claude-fixture",
                              "content": [{"type": "tool_use", "id": shell[2], "name": "Bash",
                                           "input": {"command": command, "run_in_background": True, "description": "wait"}}],
                              "stop_reason": "tool_use", "usage": {"input_tokens": 1, "output_tokens": 1}}})
            send({"type": "user", "session_id": session, "uuid": str(uuid.uuid4()), "parent_tool_use_id": None,
                  "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": shell[2],
                              "content": f"Command running in background with ID: {tid}. Output is being written to: {out_path}"}]}})
            send({"type": "system", "subtype": "task_started", "session_id": session, "uuid": str(uuid.uuid4()),
                  "task_id": tid, "tool_use_id": shell[2], "description": "wait", "task_type": "local_bash"})
            # Time for a server to find the file (TS's spy tries for 300 ms) before the turn ends.
            time.sleep(1.0)
        if last.startswith("BGLIST:"):
            # ppm/36 G12(c): a background shell and an agent the turn leaves running, as the CLI lists them for the
            # Tasks tab, among entries a host must not show (an ambient watcher, one with no id).
            send({"type": "system", "subtype": "task_started", "session_id": session, "uuid": str(uuid.uuid4()),
                  "task_id": f"bg-{pid}", "status": "running"})
            send({"type": "system", "subtype": "background_tasks_changed", "session_id": session, "uuid": str(uuid.uuid4()),
                  "tasks": [
                      {"task_id": f"bg-{pid}", "task_type": "local_bash", "description": "sleep 600", "status": "running"},
                      {"task_id": f"watch-{pid}", "task_type": "monitor", "description": "watcher", "ambient": True},
                      {"task_type": "local_bash", "description": "no id"},
                      {"task_id": f"ag-{pid}", "task_type": "local_agent", "description": "review",
                       "subagent_type": "code-reviewer", "parent_task_id": f"bg-{pid}"},
                  ]})
        text = f"answer to {last}"
        write_transcript(session, typed, text)
        msg_id = str(uuid.uuid4())
        send({"type": "assistant", "session_id": session, "uuid": str(uuid.uuid4()), "parent_tool_use_id": None,
              "message": {"id": msg_id, "type": "message", "role": "assistant", "model": "claude-fixture",
                          "content": [{"type": "text", "text": text}], "stop_reason": "end_turn",
                          "usage": {"input_tokens": 3, "output_tokens": 2}}})
        send({"type": "result", "subtype": "success", "is_error": False, "session_id": session, "num_turns": 1,
              "result": text, "total_cost_usd": 0.0001, "duration_ms": 5, "duration_api_ms": 4,
              "usage": {"input_tokens": 3, "output_tokens": 2, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0},
              "modelUsage": {"claude-fixture": {"inputTokens": 3, "outputTokens": 2, "cacheReadInputTokens": 0,
                                                "cacheCreationInputTokens": 0, "contextWindow": 200000, "costUSD": 0.0001}},
              "uuid": str(uuid.uuid4())})
        if shell is not None and shell[0].startswith("refuse"):
            # ppm/47 G12(k): the shell runs on after the turn, and `stop_task` cannot stop it.
            refused[shell[1]] = shell
            shell = None
        if shell is not None:
            name, tid, tool_use, out_path, proc = shell
            if name.startswith("kill"):
                # The model stops it itself, with KillShell, in a turn of its own.
                send({"type": "assistant", "session_id": session, "uuid": str(uuid.uuid4()), "parent_tool_use_id": None,
                      "message": {"id": str(uuid.uuid4()), "type": "message", "role": "assistant", "model": "claude-fixture",
                                  "content": [{"type": "tool_use", "id": f"toolu_kill_{pid}", "name": "KillShell",
                                               "input": {"shell_id": tid}}],
                                  "stop_reason": "tool_use", "usage": {"input_tokens": 1, "output_tokens": 1}}})
            else:
                # The shell bar's Stop (`stop_task`), or /scratch/warm-bgdone-<name>.
                while not bg_stopped.is_set() and not pathlib.Path(f"/scratch/warm-bgdone-{name}").exists():
                    time.sleep(0.02)
            proc.kill()
            proc.wait()
            send({"type": "system", "subtype": "task_notification", "session_id": session, "uuid": str(uuid.uuid4()),
                  "task_id": tid, "tool_use_id": tool_use, "status": "stopped",
                  "output_file": out_path, "summary": "stopped"})
            if name.startswith("kill"):
                send({"type": "user", "session_id": session, "uuid": str(uuid.uuid4()), "parent_tool_use_id": None,
                      "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": f"toolu_kill_{pid}",
                                  "content": f"Successfully killed shell: {tid}"}]}})
            follow = "follow-up after the shell"
            send({"type": "assistant", "session_id": session, "uuid": str(uuid.uuid4()), "parent_tool_use_id": None,
                  "message": {"id": str(uuid.uuid4()), "type": "message", "role": "assistant", "model": "claude-fixture",
                              "content": [{"type": "text", "text": follow}], "stop_reason": "end_turn",
                              "usage": {"input_tokens": 3, "output_tokens": 2}}})
            send({"type": "result", "subtype": "success", "is_error": False, "session_id": session, "num_turns": 1,
                  "result": follow, "total_cost_usd": 0.0001, "duration_ms": 5, "duration_api_ms": 4,
                  "usage": {"input_tokens": 3, "output_tokens": 2, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0},
                  "uuid": str(uuid.uuid4())})
        if last.startswith("BGLIST:"):
            # The shell ends when the Tasks tab stops it (or /scratch/warm-bgdone-<name> appears); the CLI's list empties
            # and it carries on by itself with a follow-up turn, as after any background task.
            name = last.split(":", 1)[1]
            while not bg_stopped.is_set() and not pathlib.Path(f"/scratch/warm-bgdone-{name}").exists():
                time.sleep(0.02)
            send({"type": "system", "subtype": "task_notification", "session_id": session, "uuid": str(uuid.uuid4()),
                  "task_id": f"bg-{pid}", "status": "stopped" if bg_stopped.is_set() else "completed", "summary": "done"})
            send({"type": "system", "subtype": "background_tasks_changed", "session_id": session, "uuid": str(uuid.uuid4()),
                  "tasks": []})
            follow = "follow-up after the shell"
            send({"type": "assistant", "session_id": session, "uuid": str(uuid.uuid4()), "parent_tool_use_id": None,
                  "message": {"id": str(uuid.uuid4()), "type": "message", "role": "assistant", "model": "claude-fixture",
                              "content": [{"type": "text", "text": follow}], "stop_reason": "end_turn",
                              "usage": {"input_tokens": 3, "output_tokens": 2}}})
            send({"type": "result", "subtype": "success", "is_error": False, "session_id": session, "num_turns": 1,
                  "result": follow, "total_cost_usd": 0.0001, "duration_ms": 5, "duration_api_ms": 4,
                  "usage": {"input_tokens": 3, "output_tokens": 2, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0},
                  "uuid": str(uuid.uuid4())})
        if last.startswith("BGFOLLOW:"):
            # ppm/36 G12 review: the task ends after the turn, and the CLI carries on by itself with a follow-up turn,
            # held before any text, so a pick can land while that turn runs and the chat still reads idle.
            name = last.split(":", 1)[1]
            while not pathlib.Path(f"/scratch/warm-bgdone-{name}").exists():
                time.sleep(0.02)
            send({"type": "system", "subtype": "task_notification", "session_id": session, "uuid": str(uuid.uuid4()),
                  "task_id": f"bg-{pid}", "status": "completed", "summary": "done"})
            log(f"/scratch/warm-holding-{name}", {"pid": pid})
            while not pathlib.Path(f"/scratch/warm-release-{name}").exists():
                time.sleep(0.02)
            follow = "follow-up after the task"
            send({"type": "assistant", "session_id": session, "uuid": str(uuid.uuid4()), "parent_tool_use_id": None,
                  "message": {"id": str(uuid.uuid4()), "type": "message", "role": "assistant", "model": "claude-fixture",
                              "content": [{"type": "text", "text": follow}], "stop_reason": "end_turn",
                              "usage": {"input_tokens": 3, "output_tokens": 2}}})
            send({"type": "result", "subtype": "success", "is_error": False, "session_id": session, "num_turns": 1,
                  "result": follow, "total_cost_usd": 0.0001, "duration_ms": 5, "duration_api_ms": 4,
                  "usage": {"input_tokens": 3, "output_tokens": 2, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0},
                  "uuid": str(uuid.uuid4())})


worker = threading.Thread(target=run_turns, daemon=True)
worker.start()
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    frame = json.loads(line)
    kind = frame.get("type")
    if kind == "control_request":
        answer_control(frame)
    elif kind == "control_cancel_request":
        log("/scratch/warm-cancels.jsonl", {"pid": pid, "session": session, "request_id": frame.get("request_id")})
    elif kind == "user":
        turns.put(frame)
turns.put(None)
worker.join()
