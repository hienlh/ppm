// Paired fixture: GET /api/debug/crash with PPM_DEBUG_CRASH_ROUTE disabled and enabled.
// When disabled (default): 401 unauth, 404 authed, servers stay alive.
// When enabled (DEBUG_ENABLED=1): 401 unauth, 404 wrong method, 202 "exiting" authed GET and both exit(1).
import { PORTS, call, check, compare, finish, tokens } from "/contracts/basic-lib.mjs";

const enabled = process.env.DEBUG_ENABLED === "1";

// Always requires auth first
await compare("unauthenticated GET /api/debug/crash", "/api/debug/crash", "GET", undefined, { login: false });
await compare("POST /api/debug/crash refused", "/api/debug/crash", "POST", {});

if (!enabled) {
  await compare("disabled GET /api/debug/crash falls through to app shell", "/api/debug/crash", "GET");
  for (const side of ["ts", "rs"]) {
    const h = await call(side, "/api/health", "GET", undefined, { login: false });
    check(`server stays alive on ${side} when disabled`, h.status === 200 && h.body.data?.status === "running", h);
  }
  finish("p10-debug (disabled)");
  process.exit(0);
}

// Enabled mode: servers stayed alive after unauth + POST probes above
for (const side of ["ts", "rs"]) {
  const h = await call(side, "/api/health", "GET", undefined, { login: false });
  check(`server alive before crash on ${side}`, h.status === 200, h);
}

const crashRes = {};
for (const side of ["ts", "rs"]) {
  const r = await fetch(`http://127.0.0.1:${PORTS[side]}/api/debug/crash`, {
    headers: { Authorization: "Bearer " + tokens[side] },
  });
  crashRes[side] = { status: r.status, text: await r.text() };
}
check(
  "enabled GET /api/debug/crash answers 202 exiting on both",
  crashRes.ts.status === 202 && crashRes.rs.status === 202 && crashRes.ts.text === "exiting" && crashRes.rs.text === "exiting",
  crashRes,
);

// Both servers should exit promptly after answering 202
for (const side of ["ts", "rs"]) {
  let down = false;
  for (let i = 0; i < 40; i++) {
    try {
      await fetch(`http://127.0.0.1:${PORTS[side]}/api/health`);
      await Bun.sleep(50);
    } catch {
      down = true;
      break;
    }
  }
  check(`server exited after /api/debug/crash on ${side}`, down, null);
}

finish("p10-debug (enabled)");
