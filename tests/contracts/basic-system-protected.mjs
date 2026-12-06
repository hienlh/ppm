// Paired fixture: PPM's other processes named in `status.json` (`resolveProtectedPids` in ppm-protected-pids.ts) are
// protected by the kill guard and flagged `ppm` in the process table, on both servers, through the real stream and the
// real kill route. The fixtures are orphans (reparented away from the servers' parent), so the only thing that can make
// them PPM's is the PPM folder's `status.json`.
import { mkdirSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { call, check, finish, tokens, PORTS, HOMES } from "/contracts/basic-lib.mjs";

const canon = (v) => (Array.isArray(v) ? v.map(canon) : v && typeof v === "object" ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])])) : v);
const same = (label, a, b) => check(label, JSON.stringify(canon(a)) === JSON.stringify(canon(b)), { ts: canon(a), rs: canon(b) });

// ---- the fixtures: `sleep` under the image names the guard looks for
mkdirSync("/scratch/fx-protected", { recursive: true });
for (const name of ["bun", "cloudflared", "notepad"]) symlinkSync("/usr/bin/sleep", `/scratch/fx-protected/${name}`);
const orphans = [];
/** Started through a shell that exits at once, so the process is reparented away from this suite and the servers' parent. */
const orphan = (name, secs) => {
  const out = Bun.spawnSync(["/usr/bin/sh", "-c", `/scratch/fx-protected/${name} ${secs} >/dev/null 2>&1 & echo $!`]);
  const pid = Number(out.stdout.toString().trim());
  orphans.push(pid);
  return pid;
};
const ppidOf = (pid) => Number(readFileSync(`/proc/${pid}/stat`, "utf8").split(") ")[1].split(" ")[1]);
const startedAt = (pid) => {
  const stat = readFileSync("/proc/" + pid + "/stat", "utf8");
  const fields = stat.slice(stat.lastIndexOf(")") + 2).split(" ");
  const btime = Number(readFileSync("/proc/stat", "utf8").match(/^btime (\d+)/m)[1]);
  return Math.round((btime + Number(fields[19]) / 100) * 1000);
};
const alive = (pid) => { try { process.kill(pid, 0); return true; } catch { return false; } };

try {
  const pids = {
    edge: orphan("bun", 501),
    shareHost: orphan("bun", 502),
    tunnel: orphan("cloudflared", 503),
    shareHostTunnel: orphan("cloudflared", 504),
    // recycled entries: alive, but not the image the field calls for
    recycledEdge: orphan("notepad", 505),
    recycledTunnel: orphan("bun", 506),
    // named nowhere
    control: orphan("cloudflared", 507),
  };
  await Bun.sleep(300);
  check("the fixtures are orphans, outside the servers' parent", Object.values(pids).every((pid) => ppidOf(pid) !== process.ppid && ppidOf(pid) !== process.pid), Object.fromEntries(Object.entries(pids).map(([k, pid]) => [k, ppidOf(pid)])));

  const status = { edgePid: pids.edge, shareHostPid: pids.shareHost, tunnelPid: pids.tunnel, shareHostTunnelPid: pids.shareHostTunnel };
  for (const home of [HOMES.ts, HOMES.rs]) writeFileSync(join(home, "status.json"), JSON.stringify(status));
  const recycled = { ...status, edgePid: pids.recycledEdge, tunnelPid: pids.recycledTunnel };

  // ---- the process table (full tier of the resources stream)
  async function snapshot(side) {
    const ctl = new AbortController();
    const res = await fetch(`http://127.0.0.1:${PORTS[side]}/api/system/resources/stream?processes=1`, { headers: { Authorization: "Bearer " + tokens[side] }, signal: ctl.signal });
    const reader = res.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    let seen = 0;
    const end = Date.now() + 15000;
    try {
      while (Date.now() < end) {
        const got = await Promise.race([reader.read(), Bun.sleep(end - Date.now()).then(() => ({ done: true }))]);
        if (got.done) break;
        buffer += decoder.decode(got.value);
        let at;
        while ((at = buffer.indexOf("\n\n")) >= 0) {
          const raw = buffer.slice(0, at);
          buffer = buffer.slice(at + 2);
          if (/^event: snapshot$/m.test(raw) && ++seen === 2) return JSON.parse(/^data: (.*)$/m.exec(raw)[1]);
        }
      }
      throw new Error("no second snapshot from " + side);
    } finally {
      ctl.abort();
    }
  }
  const flags = (snap, pid) => { const r = snap.processes.find((p) => p.pid === pid); return r && { ppm: r.ppm, protected: r.protected }; };
  const table = { ts: await snapshot("ts"), rs: await snapshot("rs") };
  for (const [name, pid] of Object.entries(pids)) {
    same(`${name}: ppm and protected flags`, flags(table.ts, pid), flags(table.rs, pid));
  }
  for (const name of ["edge", "shareHost", "tunnel", "shareHostTunnel"]) {
    check(`${name} from status.json is protected and flagged ppm (rs)`, flags(table.rs, pids[name])?.protected === true && flags(table.rs, pids[name])?.ppm === true, flags(table.rs, pids[name]));
  }
  check("an orphan named nowhere is neither protected nor ppm (rs)", flags(table.rs, pids.control)?.protected === false && flags(table.rs, pids.control)?.ppm === false, flags(table.rs, pids.control));

  // ---- the kill guard, through the real route
  const kill = (side, pid) => call(side, "/api/system/resources/kill", "POST", { pid, startedAt: startedAt(pid) }, { headers: { "X-PPM-Request": "1" } });
  for (const name of ["edge", "tunnel"]) {
    const pid = pids[name];
    const [a, b] = [await kill("ts", pid), await kill("rs", pid)];
    same(`killing ${name} from status.json is refused`, { s: a.status, b: a.body }, { s: b.status, b: b.body });
    check(`killing ${name} from status.json is a 403 and it lives on (rs)`, b.status === 403 && alive(pid), { status: b.status, body: b.body, alive: alive(pid) });
  }

  // ---- a recycled pid (alive, wrong image) buys nothing: the guard lets it go, on both
  for (const home of [HOMES.ts, HOMES.rs]) writeFileSync(join(home, "status.json"), JSON.stringify(recycled));
  const again = { ts: await snapshot("ts"), rs: await snapshot("rs") };
  for (const name of ["recycledEdge", "recycledTunnel"]) {
    same(`${name}: ppm and protected flags`, flags(again.ts, pids[name]), flags(again.rs, pids[name]));
    check(`${name} is not protected (rs)`, flags(again.rs, pids[name])?.protected === false, flags(again.rs, pids[name]));
  }
} finally {
  for (const home of [HOMES.ts, HOMES.rs]) { try { writeFileSync(join(home, "status.json"), "{}"); } catch {} }
  for (const pid of orphans) { try { process.kill(pid, "SIGKILL"); } catch {} }
}

finish("basic-system-protected");
