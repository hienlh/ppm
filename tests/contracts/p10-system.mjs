// Paired fixture: additional edge checks for the 14 /api/system/* routes (invalid stream SIDs,
// query-token stream auth, auth refusals on all endpoints, and light-tier stream session framing).
import { PORTS, call, check, compare, finish, tokens } from "/contracts/basic-lib.mjs";

// ---- auth refusals across system routes
for (const [method, path] of [
  ["GET", "/api/system/event-loop"],
  ["GET", "/api/system/hardware"],
  ["GET", "/api/system/host"],
  ["GET", "/api/system/resources"],
  ["GET", "/api/system/resources/stream"],
  ["POST", "/api/system/resources/stream/deadbeef/ping"],
  ["DELETE", "/api/system/resources/stream/deadbeef"],
  ["GET", "/api/system/resources/process/1"],
  ["POST", "/api/system/resources/kill"],
  ["POST", "/api/system/resources/signal"],
  ["GET", "/api/system/services"],
  ["GET", "/api/system/services/system/ok.service"],
  ["POST", "/api/system/services/system/ok.service/start"],
  ["GET", "/api/system/app-icon/missing"],
]) {
  await compare(`needs login (${method} ${path})`, path, method, method === "POST" ? {} : undefined, { login: false });
}

// ---- invalid / unknown stream SIDs
for (const sid of ["deadbeef", "bad!sid", "x".repeat(80)]) {
  await compare(`ping unknown/invalid sid ${sid.slice(0, 12)}`, `/api/system/resources/stream/${encodeURIComponent(sid)}/ping`, "POST");
  await compare(`delete unknown/invalid sid ${sid.slice(0, 12)}`, `/api/system/resources/stream/${encodeURIComponent(sid)}`, "DELETE");
}

// ---- query-param token auth on SSE stream (wrong token refused, valid token opens light session)
{
  const badTs = await fetch(`http://127.0.0.1:${PORTS.ts}/api/system/resources/stream?token=wrong`);
  const badRs = await fetch(`http://127.0.0.1:${PORTS.rs}/api/system/resources/stream?token=wrong`);
  check("SSE stream with wrong query token returns 401 on both", badTs.status === 401 && badRs.status === 401, { ts: badTs.status, rs: badRs.status });

  const openLight = async (side) => {
    const ctl = new AbortController();
    const res = await fetch(`http://127.0.0.1:${PORTS[side]}/api/system/resources/stream?token=${encodeURIComponent(tokens[side])}`, { signal: ctl.signal });
    const reader = res.body.getReader();
    let text = "";
    while (!/event: session/.test(text)) text += new TextDecoder().decode((await reader.read()).value);
    const sid = /"sid":"([^"]+)"/.exec(text)?.[1];
    const tier = /"tier":"([^"]+)"/.exec(text)?.[1];
    ctl.abort();
    if (sid) await call(side, `/api/system/resources/stream/${sid}`, "DELETE");
    return { status: res.status, tier, hasSid: typeof sid === "string" && sid.length > 0 };
  };
  const [ltTs, ltRs] = [await openLight("ts"), await openLight("rs")];
  check("SSE light stream accepts query token and emits session frame on both",
    ltTs.status === 200 && ltRs.status === 200 && ltTs.tier === "light" && ltRs.tier === "light" && ltTs.hasSid && ltRs.hasSid,
    { ts: ltTs, rs: ltRs });
}

finish("p10-system");
