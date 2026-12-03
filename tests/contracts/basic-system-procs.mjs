// Paired fixture: one process's details, and the guarded kill and signal, against disposable `sleep` children of this suite.
import { readFileSync } from "node:fs";
import { call, check, finish } from "/contracts/basic-lib.mjs";

const canon = (v) => (Array.isArray(v) ? v.map(canon) : v && typeof v === "object" ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])])) : v);
const same = (label, a, b) => check(label, JSON.stringify(canon(a)) === JSON.stringify(canon(b)), { ts: canon(a), rs: canon(b) });

/** startedAt of a pid as the table reports it. */
const startedAt = (pid) => {
  const stat = readFileSync("/proc/" + pid + "/stat", "utf8");
  const fields = stat.slice(stat.lastIndexOf(")") + 2).split(" ");
  const btime = Number(readFileSync("/proc/stat", "utf8").match(/^btime (\d+)/m)[1]);
  return Math.round((btime + Number(fields[19]) / 100) * 1000);
};
/** A body with one pid (number or inside text) named PID. */
const mask = (v, pid) => (typeof v === "number" ? (v === pid ? "PID" : v) : typeof v === "string" ? v.split(String(pid)).join("PID") : Array.isArray(v) ? v.map((x) => mask(x, pid)) : v && typeof v === "object" ? Object.fromEntries(Object.entries(v).map(([k, x]) => [k, mask(x, pid)])) : v);
const children = [];
const spawn = (argv) => {
  const p = Bun.spawn(argv, { stdin: "ignore", stdout: "ignore", stderr: "ignore" });
  children.push(p);
  return p;
};
const pair = (argv) => ({ ts: spawn(argv), rs: spawn(argv) });
const exited = async (p) => { for (let i = 0; i < 40; i++) { try { process.kill(p.pid, 0); } catch { return true; } if (p.exitCode !== null) return true; await Bun.sleep(100); } return false; };
const post = (side, path, body, headers = {}) => call(side, path, "POST", body, { headers: { "X-PPM-Request": "1", ...headers } });

try {
  // details: what is asked for
  for (const pid of ["abc", "0", "-1", "1.5", "99999999", "1e3", "%20", "007x"]) {
    const [a, b] = [await call("ts", "/api/system/resources/process/" + pid), await call("rs", "/api/system/resources/process/" + pid)];
    same("details of " + pid + " -> " + a.status, { s: a.status, b: a.body }, { s: b.status, b: b.body });
  }
  {
    const [a, b] = [await call("ts", "/api/system/resources/process/1", "GET", undefined, { login: false }), await call("rs", "/api/system/resources/process/1", "GET", undefined, { login: false })];
    same("details without the login -> " + a.status, { s: a.status }, { s: b.status });
  }

  // details of a real process: everything but the ids and times
  const probe = pair(["sleep", "4000"]);
  await Bun.sleep(300);
  const [da, db] = [await call("ts", "/api/system/resources/process/" + probe.ts.pid), await call("rs", "/api/system/resources/process/" + probe.rs.pid)];
  const shape = (r, p) => ({ s: r.status, b: { ...r.body, data: { ...r.body.data, pid: r.body.data?.pid === p.pid, startedAt: typeof r.body.data?.startedAt, cgroup: typeof r.body.data?.cgroup } } });
  same("details of a sleeping child", shape(da, probe.ts), shape(db, probe.rs));
  same("a child's startedAt is the table's", { a: Math.abs(da.body.data.startedAt - startedAt(probe.ts.pid)) <= 2000 }, { a: Math.abs(db.body.data.startedAt - startedAt(probe.rs.pid)) <= 2000 });
  // a secret in a command line is hidden
  const secret = pair(["sh", "-c", "sleep 4001 # --token abc123secret password=hunter2"]);
  await Bun.sleep(300);
  const [sa, sb] = [await call("ts", "/api/system/resources/process/" + secret.ts.pid), await call("rs", "/api/system/resources/process/" + secret.rs.pid)];
  same("a secret in the command line", { s: sa.status, c: sa.body.data?.command }, { s: sb.status, c: sb.body.data?.command });

  // kill and signal: what the caller must send
  for (const path of ["/api/system/resources/kill", "/api/system/resources/signal"]) {
    const label = path.split("/").pop();
    const sendAs = async (what, body, { headers, type = "application/json", login = true, rawBody } = {}) => {
      const r = {};
      for (const side of ["ts", "rs"]) r[side] = await call(side, path, "POST", rawBody !== undefined ? { raw: rawBody, type } : body, { login, headers: { ...(headers ?? { "X-PPM-Request": "1" }) } });
      same(label + " " + what + " -> " + r.ts.status, { s: r.ts.status, b: r.ts.body }, { s: r.rs.status, b: r.rs.body });
    };
    await sendAs("without the request header", { pid: 99999999, startedAt: 0 }, { headers: {} });
    await sendAs("with the wrong header value", { pid: 99999999, startedAt: 0 }, { headers: { "X-PPM-Request": "2" } });
    await sendAs("with a text content type", undefined, { rawBody: JSON.stringify({ pid: 99999999, startedAt: 0 }), type: "text/plain" });
    await sendAs("with no body", undefined, { rawBody: "" });
    await sendAs("with a body that is not JSON", undefined, { rawBody: "{nope" });
    await sendAs("without the login", { pid: 99999999, startedAt: 0, signal: "TERM" }, { login: false });
    for (const [what, body] of [
      ["with null", null], ["with a list", []], ["with a string", "x"], ["with an empty object", {}],
      ["with a string pid", { pid: "5", startedAt: 0, signal: "TERM" }], ["with pid 0", { pid: 0, startedAt: 0, signal: "TERM" }],
      ["with a fractional pid", { pid: 1.5, startedAt: 0, signal: "TERM" }], ["with a negative startedAt", { pid: 5, startedAt: -1, signal: "TERM" }],
      ["with no startedAt", { pid: 5, signal: "TERM" }], ["with tree as a string", { pid: 5, startedAt: 0, tree: "yes", signal: "TERM" }],
      ["with a blank expectName", { pid: 5, startedAt: 0, expectName: "  ", signal: "TERM" }], ["with a long expectName", { pid: 5, startedAt: 0, expectName: "x".repeat(257), signal: "TERM" }],
      ["with an expectName that is a number", { pid: 5, startedAt: 0, expectName: 5, signal: "TERM" }],
      ["with no signal", { pid: 5, startedAt: 0 }], ["with an unknown signal", { pid: 5, startedAt: 0, signal: "SEGV" }], ["with a lower-case signal", { pid: 5, startedAt: 0, signal: "term" }],
      ["for a process that is gone", { pid: 99999999, startedAt: 0, signal: "TERM" }],
      ["for init", { pid: 1, startedAt: 0, signal: "TERM" }], ["for init as a tree", { pid: 1, startedAt: 0, tree: true, signal: "TERM" }],
    ]) await sendAs(what, body);
  }

  // identity: a claimed start time that is not the process's, and a name that is not its name
  const idv = pair(["sleep", "4002"]);
  await Bun.sleep(300);
  for (const path of ["/api/system/resources/kill", "/api/system/resources/signal"]) {
    const label = path.split("/").pop();
    const r = {};
    for (const side of ["ts", "rs"]) r[side] = await post(side, path, { pid: idv[side].pid, startedAt: startedAt(idv[side].pid) + 60000, signal: "TERM" });
    same(label + " with a start time that is off -> " + r.ts.status, { s: r.ts.status, b: mask(r.ts.body, idv.ts.pid) }, { s: r.rs.status, b: mask(r.rs.body, idv.rs.pid) });
    for (const side of ["ts", "rs"]) r[side] = await post(side, path, { pid: idv[side].pid, startedAt: startedAt(idv[side].pid), expectName: "bash", signal: "TERM" });
    same(label + " with another name -> " + r.ts.status, { s: r.ts.status, b: mask(r.ts.body, idv.ts.pid) }, { s: r.rs.status, b: mask(r.rs.body, idv.rs.pid) });
  }
  check("the identity refusals sent nothing", children.every((c) => c.exitCode === null), null);

  // signals that are sent: stop, continue, and the state read back
  const stateOf = async (side, p) => (await call(side, "/api/system/resources/process/" + p[side].pid)).body.data?.state;
  const sg = {};
  for (const side of ["ts", "rs"]) sg[side] = await post(side, "/api/system/resources/signal", { pid: idv[side].pid, startedAt: startedAt(idv[side].pid), signal: "STOP", expectName: "SLEEP" });
  const unpid = (side, r) => mask(r.body, idv[side].pid);
  same("signal STOP -> " + sg.ts.status, { s: sg.ts.status, b: unpid("ts", sg.ts) }, { s: sg.rs.status, b: unpid("rs", sg.rs) });
  await Bun.sleep(300);
  same("a stopped child", { s: await stateOf("ts", idv) }, { s: await stateOf("rs", idv) });
  for (const side of ["ts", "rs"]) sg[side] = await post(side, "/api/system/resources/signal", { pid: idv[side].pid, startedAt: 0, signal: "CONT", expectName: "sleep.CMD" });
  same("signal CONT with .CMD expectName -> " + sg.ts.status, { s: sg.ts.status, b: unpid("ts", sg.ts) }, { s: sg.rs.status, b: unpid("rs", sg.rs) });
  await Bun.sleep(300);
  same("a continued child", { s: await stateOf("ts", idv) }, { s: await stateOf("rs", idv) });
  for (const side of ["ts", "rs"]) sg[side] = await post(side, "/api/system/resources/signal", { pid: idv[side].pid, startedAt: 0, signal: "TERM", tree: false, expectName: "SLEEP.bat" });
  same("signal TERM with .bat expectName -> " + sg.ts.status, { s: sg.ts.status, b: unpid("ts", sg.ts) }, { s: sg.rs.status, b: unpid("rs", sg.rs) });
  check("TERM ended the children", (await exited(idv.ts)) && (await exited(idv.rs)), null);

  // a tree: a shell with a sleeping child
  const tree = pair(["sh", "-c", "sleep 4003 & sleep 4004 & wait"]);
  await Bun.sleep(500);
  const shapeTree = (side, r) => ({ s: r.status, tree: r.body.data?.tree, method: r.body.data?.method, n: (r.body.data?.signalled ?? r.body.data?.killed)?.length, root: (r.body.data?.signalled ?? r.body.data?.killed)?.includes(tree[side].pid), err: r.body.error });
  const ts = {};
  for (const side of ["ts", "rs"]) ts[side] = await post(side, "/api/system/resources/signal", { pid: tree[side].pid, startedAt: startedAt(tree[side].pid), signal: "HUP", tree: true });
  same("signal HUP on a tree", shapeTree("ts", ts.ts), shapeTree("rs", ts.rs));
  check("HUP ended the trees", (await exited(tree.ts)) && (await exited(tree.rs)), null);

  // kill: one process, then a tree
  const one = pair(["sleep", "4005"]);
  await Bun.sleep(300);
  const ks = {};
  for (const side of ["ts", "rs"]) ks[side] = await post(side, "/api/system/resources/kill", { pid: one[side].pid, startedAt: startedAt(one[side].pid), expectName: "sleep" });
  const dePid = (side, r, p) => mask(r.body, p[side].pid);
  same("kill one -> " + ks.ts.status, { s: ks.ts.status, b: dePid("ts", ks.ts, one) }, { s: ks.rs.status, b: dePid("rs", ks.rs, one) });
  check("kill ended the children", (await exited(one.ts)) && (await exited(one.rs)), null);
  const again = {};
  for (const side of ["ts", "rs"]) again[side] = await post(side, "/api/system/resources/kill", { pid: one[side].pid, startedAt: 0 });
  same("kill of one that is gone -> " + again.ts.status, { s: again.ts.status, b: dePid("ts", again.ts, one) }, { s: again.rs.status, b: dePid("rs", again.rs, one) });

  const kt = pair(["sh", "-c", "sleep 4006 & sleep 4007 & wait"]);
  await Bun.sleep(500);
  const kr = {};
  for (const side of ["ts", "rs"]) kr[side] = await post(side, "/api/system/resources/kill", { pid: kt[side].pid, startedAt: startedAt(kt[side].pid), tree: true });
  same("kill a tree", shapeTree("ts", kr.ts), shapeTree("rs", kr.rs));
  check("kill ended the trees", (await exited(kt.ts)) && (await exited(kt.rs)), null);

  // an AI chat may not end a chat's provider, but may end an ordinary process
  const ai = pair(["sleep", "4008"]);
  await Bun.sleep(300);
  const ar = {};
  for (const side of ["ts", "rs"]) ar[side] = await post(side, "/api/system/resources/signal", { pid: ai[side].pid, startedAt: 0, signal: "TERM" }, { "X-PPM-AI-Chat": "1" });
  same("signal from an AI chat -> " + ar.ts.status, { s: ar.ts.status, b: dePid("ts", ar.ts, ai) }, { s: ar.rs.status, b: dePid("rs", ar.rs, ai) });
  check("the AI-chat signal ended the children", (await exited(ai.ts)) && (await exited(ai.rs)), null);
} finally {
  for (const c of children) if (c.exitCode === null) c.kill();
}
finish("basic-system-procs");
