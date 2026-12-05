// Stands in for the SDK host on Windows: spawns a long-lived child the way the SDK spawns the CLI (piped stdio),
// prints one line, then exits while the child should keep running. The child writes a marker file after ~6 s, so
// the parent can tell whether it outlived the host. The parent times its own EOF on our stdout.
import { spawn } from "node:child_process";
const mode = process.argv[2] ?? "node";
const marker = "C:\\Users\\ppm\\sdkprobe\\marker-" + mode + ".txt";
const cmd = "ping -n 7 127.0.0.1 >NUL & echo done > " + marker;
let pid = 0;
if (mode === "node" || mode === "detached") {
  const child = spawn("cmd.exe", ["/c", cmd], {
    stdio: ["pipe", "pipe", "pipe"],
    detached: mode === "detached",
    windowsVerbatimArguments: true,
  });
  pid = child.pid ?? 0;
} else {
  const child = Bun.spawn(["cmd.exe", "/c", cmd], { stdin: "pipe", stdout: "pipe", stderr: "pipe" });
  pid = child.pid;
}
process.stdout.write(JSON.stringify({ mode, host: process.pid, child: pid, bun: Bun.version }) + "\n");
if (process.argv[3] !== "stay") setTimeout(() => process.exit(0), 300);
else setInterval(() => {}, 1000);
