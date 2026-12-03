// Paired fixture: the full tier of the resources stream (`?processes=1`) on both servers, over disposable child processes
// this script starts. Both servers sit in one pid namespace, so they read the same table; only the rows of the
// fixtures (and the groups they fall in) are compared by value, everything that depends on the instant is compared by
// shape (including `apps`, `system.disks`, `system.nics`, `system.gpus`, `system.cpu` and `system.mem` keys).
import { mkdirSync, symlinkSync } from "node:fs";
import { call, check, finish, tokens, PORTS } from "/contracts/basic-lib.mjs";

const canon = (v) => (Array.isArray(v) ? v.map(canon) : v && typeof v === "object" ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])])) : v);
const same = (label, a, b) => check(label, JSON.stringify(canon(a)) === JSON.stringify(canon(b)), { ts: canon(a), rs: canon(b) });

// ---- the fixtures: processes that only wait
mkdirSync("/scratch/fx", { recursive: true });
for (const name of ["sshd", "systemd"]) symlinkSync(name === "sshd" ? "/usr/bin/sleep" : "/usr/bin/sh", `/scratch/fx/${name}`);
const kids = [];
const spawn = (argv) => { const p = Bun.spawn(argv, { stdin: "ignore", stdout: "ignore", stderr: "ignore" }); kids.push(p); return p.pid; };
const secret = "tok" + "en=hunter2";
const pids = {
  plain: spawn(["/usr/bin/sleep", "401"]),
  // a shell that keeps one child: a parent and a child below it
  shell: spawn(["/usr/bin/sh", "-c", "sleep 402; true"]),
  // secrets in argv, and a command longer than the 160 the table keeps
  secret: spawn(["/usr/bin/sh", "-c", "sleep 403; true", "sh", `--${secret}`, "Bearer", "abcdef", "postgres://user:pw@host/db"]),
  long: spawn(["/usr/bin/sh", "-c", "sleep 404; true", "sh", "x".repeat(300)]),
  // an OS-critical name is protected, and a systemd (a boundary) starts its own group
  sshd: spawn(["/scratch/fx/sshd", "405"]),
  fakeSystemd: spawn(["/scratch/fx/systemd", "-c", "sleep 406; true"]),
  // a zombie: a child that exited while its parent kept running and never waited
  zombieParent: spawn(["/usr/bin/sh", "-c", "(true) & exec sleep 407"]),
};
await Bun.sleep(1200);

// ---- the stream
async function open(side, query = "?processes=1") {
  const ctl = new AbortController();
  const res = await fetch(`http://127.0.0.1:${PORTS[side]}/api/system/resources/stream${query}`, { headers: { Authorization: "Bearer " + tokens[side] }, signal: ctl.signal });
  if (res.status !== 200) { ctl.abort(); return { status: res.status, body: await res.json().catch(() => null) }; }
  const reader = res.body.getReader();
  const decoder = new TextDecoder();
  let buffer = "";
  const frames = [];
  const next = async (timeoutMs = 10000) => {
    const end = Date.now() + timeoutMs;
    while (!frames.length) {
      const left = end - Date.now();
      if (left <= 0) throw new Error("no frame within " + timeoutMs);
      const got = await Promise.race([reader.read(), Bun.sleep(left).then(() => ({ timeout: true }))]);
      if (got.timeout) throw new Error("no frame within " + timeoutMs);
      if (got.done) return null;
      buffer += decoder.decode(got.value);
      let at;
      while ((at = buffer.indexOf("\n\n")) >= 0) {
        const raw = buffer.slice(0, at);
        buffer = buffer.slice(at + 2);
        const event = /^event: (.*)$/m.exec(raw)?.[1];
        const data = /^data: (.*)$/m.exec(raw)?.[1];
        if (event && data) frames.push({ event, data: JSON.parse(data) });
      }
    }
    return frames.shift();
  };
  return { status: 200, ctl, next, closed: reader.closed };
}

const streams = { ts: await open("ts"), rs: await open("rs") };
const session = { ts: await streams.ts.next(), rs: await streams.rs.next() };
same("session frame (tier and interval)", { e: session.ts.event, tier: session.ts.data.tier, i: session.ts.data.intervalMs, sid: typeof session.ts.data.sid }, { e: session.rs.event, tier: session.rs.data.tier, i: session.rs.data.intervalMs, sid: typeof session.rs.data.sid });
const first = { ts: await streams.ts.next(), rs: await streams.rs.next() };
check("the first frame is a snapshot", first.ts.event === "snapshot" && first.rs.event === "snapshot", { ts: first.ts.event, rs: first.rs.event });
await Bun.sleep(2300);
const second = { ts: await streams.ts.next(), rs: await streams.rs.next() };
const snap = (s) => s.data;

// ---- the shape of a snapshot
const keys = (o) => Object.keys(o).sort();
for (const [label, frames] of [["first", first], ["second", second]]) {
  same(`${label} snapshot: top-level keys`, keys(snap(frames.ts)), keys(snap(frames.rs)));
  same(`${label} snapshot: platform, tier, interval`, { p: snap(frames.ts).platform, t: snap(frames.ts).tier, i: snap(frames.ts).intervalMs }, { p: snap(frames.rs).platform, t: snap(frames.rs).tier, i: snap(frames.rs).intervalMs });
  same(`${label} snapshot: signals`, snap(frames.ts).signals, snap(frames.rs).signals);
  same(`${label} snapshot: process columns`, snap(frames.ts).processColumns, snap(frames.rs).processColumns);
  same(`${label} snapshot: the numbers in the total`, Object.keys(snap(frames.ts).total).sort(), Object.keys(snap(frames.rs).total).sort());
  same(`${label} snapshot: system keys`, Object.keys(snap(frames.ts).system).sort(), Object.keys(snap(frames.rs).system).sort());
  same(`${label} snapshot: cpu keys`, Object.keys(snap(frames.ts).system.cpu).sort(), Object.keys(snap(frames.rs).system.cpu).sort());
  same(`${label} snapshot: mem keys`, Object.keys(snap(frames.ts).system.mem).sort(), Object.keys(snap(frames.rs).system.mem).sort());
  check(`${label} snapshot: apps is an array on both`, Array.isArray(snap(frames.ts).apps) && Array.isArray(snap(frames.rs).apps), { ts: snap(frames.ts).apps, rs: snap(frames.rs).apps });
  same(`${label} snapshot: disk and net rate shapes`, { d: Object.keys(snap(frames.ts).system.disk).sort(), n: Object.keys(snap(frames.ts).system.net).sort() }, { d: Object.keys(snap(frames.rs).system.disk).sort(), n: Object.keys(snap(frames.rs).system.net).sort() });
  same(`${label} snapshot: warnings`, snap(frames.ts).warnings, snap(frames.rs).warnings);
  for (const side of ["ts", "rs"]) check(`${label} snapshot (${side}): processCount is the table`, snap(frames[side]).system.processCount === snap(frames[side]).processes.length && snap(frames[side]).total.processCount === snap(frames[side]).processes.length, snap(frames[side]).system.processCount);
  check(
    `${label} snapshot: host uptime figure matches`,
    typeof snap(frames.ts).system.cpu.uptimeSec === "number" &&
      typeof snap(frames.rs).system.cpu.uptimeSec === "number" &&
      Math.abs(snap(frames.ts).system.cpu.uptimeSec - snap(frames.rs).system.cpu.uptimeSec) <= 5,
    { ts: snap(frames.ts).system.cpu.uptimeSec, rs: snap(frames.rs).system.cpu.uptimeSec },
  );
  if (snap(frames.ts).platform !== "darwin") {
    check(
      `${label} snapshot: commit-charge figures match host`,
      typeof snap(frames.ts).system.mem.committedMB === "number" &&
        typeof snap(frames.rs).system.mem.committedMB === "number" &&
        snap(frames.rs).system.mem.committedMB > 0 &&
        typeof snap(frames.ts).system.mem.commitLimitMB === "number" &&
        typeof snap(frames.rs).system.mem.commitLimitMB === "number" &&
        Math.abs(snap(frames.ts).system.mem.commitLimitMB - snap(frames.rs).system.mem.commitLimitMB) <= 1,
      {
        ts: {
          committedMB: snap(frames.ts).system.mem.committedMB,
          commitLimitMB: snap(frames.ts).system.mem.commitLimitMB,
        },
        rs: {
          committedMB: snap(frames.rs).system.mem.committedMB,
          commitLimitMB: snap(frames.rs).system.mem.commitLimitMB,
        },
      },
    );
  }
}
// Only ppm-rs is held to "the first tick has no baseline": the reference enqueues its first frame behind the retry and
// session frames, which leaves the stream's queue full, and its own backpressure rule drops it when the HTTP layer has not
// pulled yet. What a subscriber then reads first is the second tick (measured here: 2 s later, with a baseline).
check("first snapshot (rs): no baseline, so the machine's disk and net are unavailable", snap(first.rs).system.disk.available === false && snap(first.rs).system.net.available === false, snap(first.rs).system.disk);
same("second snapshot: a baseline, so they are measured", { d: snap(second.ts).system.disk.available, n: snap(second.ts).system.net.available }, { d: snap(second.rs).system.disk.available, n: snap(second.rs).system.net.available });

// ---- the rows of the fixtures
const rowOf = (s, pid) => snap(s).processes.find((p) => p.pid === pid);
const stable = (r) => r && { ...r, cpu: undefined, ramMB: undefined, diskReadBps: typeof r.diskReadBps, diskWriteBps: typeof r.diskWriteBps, swapMB: typeof r.swapMB };
for (const [label, frames] of [["first", first], ["second", second]]) {
  for (const [name, pid] of Object.entries(pids)) {
    const t = rowOf(frames.ts, pid), r = rowOf(frames.rs, pid);
    same(`${label}: the row of ${name}`, stable(t), stable(r));
    if (t && r) check(`${label}: ${name}'s memory is the same to 0.2 MB`, Math.abs(t.ramMB - r.ramMB) <= 0.2, { ts: t.ramMB, rs: r.ramMB });
  }
}
const row = (pid) => rowOf(second.rs, pid);
check("a secret in argv is redacted", /\[REDACTED\]/.test(row(pids.secret)?.command ?? "") && !/hunter2|abcdef|pw@/.test(row(pids.secret)?.command ?? ""), row(pids.secret)?.command);
check("a long command is cut at 160", row(pids.long)?.command.length === 160, row(pids.long)?.command.length);
check("an OS-critical name is protected", row(pids.sshd)?.protected === true, row(pids.sshd));
check("a plain process is not", row(pids.plain)?.protected === false, row(pids.plain));
const zombies = snap(second.rs).processes.filter((p) => p.ppid === pids.zombieParent);
check("the zombie is listed with its name for a command", zombies.length === 1 && zombies[0].command === zombies[0].name, zombies);
same("the zombie's row", zombies.map((z) => stable({ ...z, pid: 0 })), snap(second.ts).processes.filter((p) => p.ppid === pids.zombieParent).map((z) => stable({ ...z, pid: 0 })));
check("the first snapshot's per-process rates are zero", rowOf(first.rs, pids.plain)?.diskReadBps === 0 && rowOf(first.rs, pids.plain)?.cpu === 0, rowOf(first.rs, pids.plain));

// ---- every row the servers share
const sharedPids = (a, b) => { const inB = new Set(snap(b).processes.map((p) => p.pid)); return snap(a).processes.filter((p) => inB.has(p.pid)).map((p) => p.pid); };
// The two servers are the one pair of rows that differ by construction: each protects itself, not the other.
import { readdirSync, readFileSync } from "node:fs";
const argvOf = (n) => { try { return readFileSync(`/proc/${n}/cmdline`, "utf8").split("\0"); } catch { return []; } };
const pidsOf = readdirSync("/proc").filter((n) => /^\d+$/.test(n)).map(Number);
const tsServer = pidsOf.find((n) => argvOf(n)[0]?.endsWith("bun") && argvOf(n)[1] === "src/server/index.ts" && argvOf(n)[2] === "__serve__");
const rsServer = pidsOf.find((n) => argvOf(n)[0]?.endsWith("ppm-server"));
const serverPids = [tsServer, rsServer].filter((p) => p !== undefined);
check("both servers were found in the table", serverPids.length === 2, serverPids);
check("each server protects itself", rowOf(second.ts, tsServer)?.protected === true && rowOf(second.rs, rsServer)?.protected === true, { ts: rowOf(second.ts, tsServer)?.protected, rs: rowOf(second.rs, rsServer)?.protected });
const common = sharedPids(second.ts, second.rs).filter((pid) => !serverPids.includes(pid));
check("both servers list the same processes apart from themselves", common.length >= snap(second.ts).processes.length - 6, { common: common.length, ts: snap(second.ts).processes.length, rs: snap(second.rs).processes.length });
const names = (s) => Object.fromEntries(snap(s).processes.filter((p) => common.includes(p.pid)).map((p) => [p.pid, [p.ppid, p.name, p.startedAt, p.unitKey ?? null, p.ppm, p.protected]]));
const left = names(second.ts), right = names(second.rs);
const diff = Object.keys(left).filter((pid) => JSON.stringify(left[pid]) !== JSON.stringify(right[pid]));
check("a shared process has the same parent, name, start, unit, ppm and protected flags on both", diff.length === 0, diff.map((pid) => ({ pid, ts: left[pid], rs: right[pid] })));

// ---- groups: which of them hold the fixtures, by the pids they list
const groupOf = (s, pid) => snap(s).groups.find((g) => g.pids.includes(pid));
const view = (g) => g && { key: g.key, label: g.label, rootPid: g.rootPid, ppm: g.ppm, count: g.count, pids: [...g.pids].sort((a, b) => a - b) };
for (const [name, pid] of Object.entries(pids)) same(`the group of ${name}`, view(groupOf(second.ts, pid)), view(groupOf(second.rs, pid)));
const fakeSystemdChild = snap(second.rs).processes.find((p) => p.ppid === pids.fakeSystemd)?.pid;
// Climbing stops AT a boundary parent: the child of a systemd is the root of its own group, and the systemd itself is not exempt from its own parents.
check("a systemd is a boundary: its child is the root of a group of its own", fakeSystemdChild !== undefined && groupOf(second.rs, fakeSystemdChild)?.rootPid === fakeSystemdChild && groupOf(second.rs, pids.fakeSystemd)?.rootPid !== pids.fakeSystemd, { child: fakeSystemdChild, group: view(groupOf(second.rs, fakeSystemdChild)) });
for (const side of ["ts", "rs"]) {
  const s = snap(second[side]);
  check(`(${side}) every process is in exactly one group`, s.groups.flatMap((g) => g.pids).length === s.processes.length && new Set(s.groups.flatMap((g) => g.pids)).size === s.processes.length, { groups: s.groups.length });
  const sorted = [...s.groups].every((g, i, all) => i === 0 || all[i - 1].cpu > g.cpu || (all[i - 1].cpu === g.cpu && all[i - 1].ramMB >= g.ramMB));
  check(`(${side}) groups are sorted by cpu then memory`, sorted, s.groups.slice(0, 5).map((g) => [g.label, g.cpu, g.ramMB]));
  check(`(${side}) this server's own group is labelled`, s.groups.some((g) => g.label === "PPM (this server)"), s.groups.map((g) => g.label));
  const summed = s.groups.every((g) => g.count === g.pids.length);
  check(`(${side}) a group's count is its pids`, summed, null);
}

// ---- the latest snapshot answers the route
{
  const r = { ts: await call("ts", "/api/system/resources?processes=1"), rs: await call("rs", "/api/system/resources?processes=1") };
  same("GET resources?processes=1 after a full tick: shape", { s: r.ts.status, tier: r.ts.body.data?.tier, k: keys(r.ts.body.data ?? {}) }, { s: r.rs.status, tier: r.rs.body.data?.tier, k: keys(r.rs.body.data ?? {}) });
  const t = await call("ts", "/api/system/resources?processes=true"), x = await call("rs", "/api/system/resources?processes=true");
  same("GET resources?processes=true is the full tier too", t.body.data?.tier, x.body.data?.tier);
  const l = { ts: await call("ts", "/api/system/resources?processes=0"), rs: await call("rs", "/api/system/resources?processes=0") };
  same("GET resources?processes=0 is the light tier", { tier: l.ts.body.data?.tier, n: l.ts.body.data?.processes?.length }, { tier: l.rs.body.data?.tier, n: l.rs.body.data?.processes?.length });
}

// ---- leases: ping, the cap, and an explicit stop
{
  for (const side of ["ts", "rs"]) check(`(${side}) a ping keeps the lease`, (await call(side, `/api/system/resources/stream/${session[side].data.sid}/ping`, "POST")).body?.data?.alive === true, null);
  const extra = { ts: [], rs: [] };
  for (const side of ["ts", "rs"]) for (let i = 0; i < 7; i++) extra[side].push(await open(side, i % 2 ? "?processes=1" : ""));
  const ninth = { ts: await open("ts"), rs: await open("rs") };
  same("the ninth subscriber is refused", { s: ninth.ts.status, b: ninth.ts.body }, { s: ninth.rs.status, b: ninth.rs.body });
  for (const side of ["ts", "rs"]) for (const e of extra[side]) e.ctl.abort();
  const stop = { ts: await call("ts", `/api/system/resources/stream/${session.ts.data.sid}`, "DELETE"), rs: await call("rs", `/api/system/resources/stream/${session.rs.data.sid}`, "DELETE") };
  same("DELETE the stream", { s: stop.ts.status, b: stop.ts.body }, { s: stop.rs.status, b: stop.rs.body });
  const again = { ts: await call("ts", `/api/system/resources/stream/${session.ts.data.sid}`, "DELETE"), rs: await call("rs", `/api/system/resources/stream/${session.rs.data.sid}`, "DELETE") };
  same("DELETE it again", { s: again.ts.status, b: again.ts.body }, { s: again.rs.status, b: again.rs.body });
  const pinged = { ts: await call("ts", `/api/system/resources/stream/${session.ts.data.sid}/ping`, "POST"), rs: await call("rs", `/api/system/resources/stream/${session.rs.data.sid}/ping`, "POST") };
  same("a ping after the stop", { s: pinged.ts.status, b: pinged.ts.body }, { s: pinged.rs.status, b: pinged.rs.body });
  for (const side of ["ts", "rs"]) {
    // Drain what was queued: a stream is closed only once its last frame has been read.
    const ended = await (async () => { try { while ((await streams[side].next(6000)) !== null); return true; } catch { return false; } })();
    check(`(${side}) the stream ends after the stop`, ended, null);
  }
}
for (const side of ["ts", "rs"]) streams[side].ctl.abort();
const unauth = { ts: await fetch(`http://127.0.0.1:${PORTS.ts}/api/system/resources/stream?processes=1`), rs: await fetch(`http://127.0.0.1:${PORTS.rs}/api/system/resources/stream?processes=1`) };
same("the full stream without the login", unauth.ts.status, unauth.rs.status);

for (const p of kids) p.kill();
finish("basic-system-processes");
