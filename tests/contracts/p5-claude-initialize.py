"""Check each checkout's installed SDK and its bundled CLI protocol with an empty home and no network.

The TS reference and Rust may pin different SDKs (docs/deviations.md, "Claude Agent SDK pin"): each side is checked
against its own package.json pin, exactly, and Rust initializes the CLI it ships."""
import json
import os
from pathlib import Path
import subprocess
import tempfile

root = Path(__file__).resolve().parents[2]
reference = Path(os.environ.get("PPM_REFERENCE", root.parent / "ppm"))
SDK = "@anthropic-ai/claude-agent-sdk"


def pinned(checkout):
    """The SDK a checkout pins, the one installed (it must be the pin) and its bundled Linux CLI."""
    pin = json.loads((checkout / "package.json").read_text())["dependencies"][SDK]
    assert pin[0].isdigit(), f"{checkout}: the SDK pin must be exact, not {pin}"
    installed = json.loads((checkout / "node_modules" / SDK / "package.json").read_text())
    assert installed["version"] == pin, f"{checkout}: installed SDK {installed['version']} is not the pin {pin}"
    return pin, installed.get("claudeCodeVersion"), checkout / "node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude"


def sandbox(home, cli):
    return [
        "bwrap", "--unshare-all", "--die-with-parent", "--clearenv",
        "--ro-bind", "/usr", "/usr", "--symlink", "usr/bin", "/bin",
        "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib", "/lib64",
        "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp",
        "--bind", home, "/scratch", "--setenv", "HOME", "/scratch",
        "--setenv", "PATH", "/usr/bin", "--chdir", "/scratch",
        "--ro-bind", str(cli), "/cli", "/cli",
    ]


rust_cli = None
for side, checkout in [("ts", reference), ("rs", root)]:
    sdk, cli_version, cli = pinned(checkout)
    with tempfile.TemporaryDirectory() as home:
        command = sandbox(home, cli)
        version = subprocess.check_output(command + ["--version"], text=True, timeout=10).strip()
        # SDK 0.3.N bundles Claude Code 2.1.N; the package says which when it names it.
        expected = cli_version or "2.1." + sdk.rsplit(".", 1)[1]
        assert version == f"{expected} (Claude Code)", f"{side}: {version}"
        request = {"type": "control_request", "request_id": "fixture", "request": {"subtype": "initialize"}}
        result = subprocess.run(
            command + ["-p", "--verbose", "--input-format", "stream-json",
                       "--output-format", "stream-json", "--permission-prompt-tool", "stdio"],
            input=json.dumps(request) + "\n", text=True, capture_output=True, timeout=25, check=True,
        )
        frames = [json.loads(line) for line in result.stdout.splitlines()]
        replies = [frame["response"] for frame in frames if frame["type"] == "control_response"]
        assert len(replies) == 1 and replies[0]["request_id"] == "fixture", side
        assert replies[0]["subtype"] == "success", side
        print(f"PASS {side}: SDK {sdk} / Claude CLI {expected} initializes over offline stdio")
    if side == "rs":
        rust_cli = cli

assert rust_cli is not None
with tempfile.TemporaryDirectory() as home:
    command = sandbox(home, rust_cli)
    server = Path(os.environ.get("PPM_RS_BINARY", root / "target/debug/ppm-server")).resolve()
    check = command[:-1] + ["--ro-bind", str(server), "/server", "--setenv", "PPM_RS_DEV_DOORS", "1", "--setenv",
                            "CLAUDE_CONFIG_DIR", "/scratch/selected-account",
                            "/server", "check-claude", "/cli"]
    subprocess.run(check, timeout=20, check=True)
    print("PASS Rust initializes the CLI it ships with a selected scratch config directory")
