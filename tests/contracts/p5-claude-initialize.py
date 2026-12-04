"""Check the installed SDK's bundled CLI protocol with an empty home and no network."""
import json
import os
from pathlib import Path
import subprocess
import tempfile

root = Path(__file__).resolve().parents[2]
reference = Path(os.environ.get("PPM_REFERENCE", root.parent / "ppm"))
package = reference / "node_modules/@anthropic-ai"
assert json.loads((package / "claude-agent-sdk/package.json").read_text())["version"] == "0.3.322"
cli = package / "claude-agent-sdk-linux-x64/claude"
with tempfile.TemporaryDirectory() as home:
    command = [
        "bwrap", "--unshare-all", "--die-with-parent", "--clearenv",
        "--ro-bind", "/usr", "/usr", "--symlink", "usr/bin", "/bin",
        "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib", "/lib64",
        "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp",
        "--bind", home, "/scratch", "--setenv", "HOME", "/scratch",
        "--setenv", "PATH", "/usr/bin", "--chdir", "/scratch",
        "--ro-bind", str(cli), "/cli", "/cli",
    ]
    version = subprocess.check_output(command + ["--version"], text=True, timeout=10).strip()
    assert version == "2.1.322 (Claude Code)", version
    request = {"type": "control_request", "request_id": "fixture", "request": {"subtype": "initialize"}}
    result = subprocess.run(
        command + ["-p", "--verbose", "--input-format", "stream-json",
                   "--output-format", "stream-json", "--permission-prompt-tool", "stdio"],
        input=json.dumps(request) + "\n", text=True, capture_output=True, timeout=25, check=True,
    )
    frames = [json.loads(line) for line in result.stdout.splitlines()]
    replies = [frame["response"] for frame in frames if frame["type"] == "control_response"]
    assert len(replies) == 1 and replies[0]["request_id"] == "fixture"
    assert replies[0]["subtype"] == "success"
    print("PASS SDK 0.3.322 / Claude CLI 2.1.322 initializes over offline stdio")
    server = Path(os.environ.get("PPM_RS_BINARY", root / "target/debug/ppm-server")).resolve()
    check = command[:-1] + ["--ro-bind", str(server), "/server", "--setenv", "PPM_RS_DEV_DOORS", "1", "--setenv",
                            "CLAUDE_CONFIG_DIR", "/scratch/selected-account",
                            "/server", "check-claude", "/cli"]
    subprocess.run(check, timeout=20, check=True)
    print("PASS Rust initializes the pinned CLI with a selected scratch config directory")
