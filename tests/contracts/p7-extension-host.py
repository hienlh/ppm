"""Exercise the real worker over a fragmented stdio connection in the scratch namespace."""
import json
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
        print("PASS bundled Git Graph activates in the extension worker")
        print("PASS real extension worker handles fragmented RPC and lists active extensions")
    finally:
        host.stdin.close()
        host.wait(timeout=5)
