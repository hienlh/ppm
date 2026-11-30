"""Exercise the real worker over a fragmented stdio connection in the scratch namespace."""
import json
from pathlib import Path
import struct
import subprocess

with subprocess.Popen(["/tools/bun", "/app/scripts/extension-host/main.ts"],
                      stdin=subprocess.PIPE, stdout=subprocess.PIPE) as host:
    try:
        def request(number, method, params):
            data = json.dumps({"message": {"id": number, "type": "request", "method": method,
                                           "params": params}, "binary": []}).encode()
            for chunk in [struct.pack(">I", len(data))[:2], struct.pack(">I", len(data))[2:], data]:
                host.stdin.write(chunk)
                host.stdin.flush()
            while True:
                header = host.stdout.read(4)
                if len(header) != 4:
                    raise RuntimeError("Extension host closed before replying")
                size, = struct.unpack(">I", header)
                assert 0 < size <= 64 * 1024 * 1024
                frame = json.loads(host.stdout.read(size))["message"]
                if frame["type"] == "response" and frame["id"] == number:
                    assert not frame.get("error"), frame
                    return frame["result"]

        assert request(1, "ext:ping", []) == "pong"
        assert request(2, "ext:list-active", []) == []
        extension = "@ppm/ext-git-graph"
        folder = "/app/packages/ext-git-graph"
        assert request(3, "ext:activate", [extension, folder + "/src/extension.ts", folder]) == {"ok": True}
        assert request(4, "ext:list-active", []) == [extension]
        fixture = Path("/tmp/tree-extension")
        fixture.mkdir()
        entry = fixture / "extension.ts"
        entry.write_text("""
export function activate(context, vscode) {
  const parent = {id: "root", label: "Projects", collapsibleState: 1};
  const child = {id: "child", label: "Demo project"};
  context.subscriptions.push(vscode.window.createTreeView("fixture.projects", {
    treeDataProvider: {
      getChildren: node => node === undefined ? [parent] : node === parent ? [child] : [],
      getTreeItem: node => node,
    },
  }));
}
""")
        assert request(5, "ext:activate", ["tree-fixture", str(entry), str(fixture)]) == {"ok": True}
        roots = request(6, "ext:tree:expand", ["fixture.projects", None])["items"]
        assert [item["id"] for item in roots] == ["root"]
        children = request(7, "ext:tree:expand", ["fixture.projects", roots[0]["id"]])["items"]
        assert [(item["id"], item["label"]) for item in children] == [("child", "Demo project")]
        print("PASS extension tree expands a cached parent into its child")
        print("PASS bundled Git Graph activates in the extension worker")
        print("PASS real extension worker handles fragmented RPC and lists active extensions")
    finally:
        host.stdin.close()
        host.wait(timeout=5)
