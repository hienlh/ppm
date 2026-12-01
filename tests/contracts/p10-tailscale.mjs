import { compare, call, check, finish, globalEvents, PORTS } from "./basic-lib.mjs";
import { writeFileSync, readFileSync, existsSync, unlinkSync, mkdirSync } from "node:fs";
import { join } from "node:path";
import { userInfo } from "node:os";

const TS_STATES = {
  ts: "/scratch/fake-ts-ts",
  rs: "/scratch/fake-ts-rs",
};
for (const d of Object.values(TS_STATES)) {
  mkdirSync(join(d, "services"), { recursive: true });
}

const osUser = (() => {
  try { return userInfo().username; } catch { return process.env.USER ?? ""; }
})();

const setBoth = (file, content) => {
  for (const d of Object.values(TS_STATES)) {
    const p = join(d, file);
    if (content == null) { try { unlinkSync(p); } catch {} }
    else writeFileSync(p, typeof content === "string" ? content : JSON.stringify(content));
  }
};

const normPort = (r) => {
  const text = JSON.stringify(r)
    .replaceAll(`127.0.0.1:${PORTS.ts}`, "127.0.0.1:<PORT>")
    .replaceAll(`127.0.0.1:${PORTS.rs}`, "127.0.0.1:<PORT>")
    .replaceAll(`"ppmPort":${PORTS.ts}`, `"ppmPort":0`)
    .replaceAll(`"ppmPort":${PORTS.rs}`, `"ppmPort":0`);
  return JSON.parse(text);
};

const readyStatus = ({ tags = ["tag:ppm"], magicDns = true, certDomains = ["box.tail-fixture.ts.net"], capMap = {} } = {}) => ({
  BackendState: "Running",
  MagicDNSSuffix: "tail-fixture.ts.net",
  CertDomains: certDomains,
  CurrentTailnet: {
    Name: "fixture-tailnet",
    MagicDNSSuffix: "tail-fixture.ts.net",
    MagicDNSEnabled: magicDns,
  },
  Self: {
    HostName: "box",
    DNSName: "box.tail-fixture.ts.net.",
    TailscaleIPs: ["100.64.0.10"],
    Tags: tags,
    CapMap: capMap,
  },
});

const events = await globalEvents();

try {
  // 1. Auth guard
  await compare("unauthenticated /api/tailscale/state", "/api/tailscale/state", "GET", undefined, { login: false, expectStatus: 401 });

  // 2. Cross-origin guard on mutating routes
  for (const path of ["/api/tailscale/login", "/api/tailscale/login/cancel", "/api/tailscale/service"]) {
    const [ct, cr] = [
      await call("ts", path, "POST", {}, { headers: { origin: "https://evil.example" } }),
      await call("rs", path, "POST", {}, { headers: { origin: "https://evil.example" } }),
    ];
    check(`cross-origin rejected ${path} -> 403`,
      ct.status === 403 && cr.status === 403 && JSON.stringify(ct.body) === JSON.stringify(cr.body),
      { ts: { status: ct.status, body: ct.body }, rs: { status: cr.status, body: cr.body } });
  }

  // 3. State variations: unreachable daemon, NeedsLogin without operator, Running ready
  setBoth("status-fail", "1");
  setBoth("prefs-fail", "1");
  await compare("state when tailscaled unreachable", "/api/tailscale/state", "GET", undefined, { normalize: normPort, expectStatus: 200 });
  setBoth("status-fail", null);
  setBoth("prefs-fail", null);

  setBoth("status.json", { BackendState: "NeedsLogin" });
  setBoth("prefs.json", { OperatorUser: "someone-else", AdvertiseServices: [] });
  await compare("state when NeedsLogin without operator", "/api/tailscale/state", "GET", undefined, { normalize: normPort, expectStatus: 200 });

  setBoth("prefs.json", { OperatorUser: osUser, AdvertiseServices: ["svc:ppm"] });
  setBoth("status.json", readyStatus({
    capMap: {
      "services/ppm": [{}],
      "service-host": [{ "svc:ppm": ["100.64.0.99"] }],
    },
  }));
  await compare("state when Running and approved", "/api/tailscale/state", "GET", undefined, { normalize: normPort, expectStatus: 200 });

  // 4. Login shortcuts: Running, NeedsMachineAuth, Stopped (ok + needs-operator)
  await compare("login while Running -> Already signed in", "/api/tailscale/login", "POST", undefined, { expectStatus: 200 });

  setBoth("status.json", { BackendState: "NeedsMachineAuth" });
  await compare("login while NeedsMachineAuth -> needs-approval", "/api/tailscale/login", "POST", undefined, { expectStatus: 200 });

  setBoth("status.json", { BackendState: "Stopped" });
  setBoth("up-mode", "ok");
  await compare("login while Stopped -> Tailscale is on", "/api/tailscale/login", "POST", undefined, { expectStatus: 200 });

  setBoth("up-mode", "needs-operator");
  await compare("login while Stopped access denied -> needs-operator", "/api/tailscale/login", "POST", undefined, { expectStatus: 200 });

  // 5. Interactive login -> waiting URL -> idempotent second call -> cancel
  setBoth("status.json", { BackendState: "NeedsLogin" });
  setBoth("up-mode", "interactive");
  setBoth("up-finish", null);
  events.clear();
  await compare("start interactive login", "/api/tailscale/login", "POST", undefined, { expectStatus: 200 });
  // Poll until both reach waiting with AuthURL
  let waitingMatch = false;
  for (let i = 0; i < 40; i++) {
    const [st, sr] = [await call("ts", "/api/tailscale/state"), await call("rs", "/api/tailscale/state")];
    if (st.body?.data?.login?.state === "waiting" && sr.body?.data?.login?.state === "waiting"
      && st.body.data.login.url === "https://login.tailscale.com/a/fake-login-url"
      && sr.body.data.login.url === "https://login.tailscale.com/a/fake-login-url") {
      waitingMatch = true;
      break;
    }
    await Bun.sleep(50);
  }
  check("interactive login reaches waiting with AuthURL on both", waitingMatch);
  await compare("second login while waiting returns same snapshot", "/api/tailscale/login", "POST", undefined, { expectStatus: 200 });
  await compare("cancel interactive login", "/api/tailscale/login/cancel", "POST", undefined, { expectStatus: 200 });

  // 5b. Invalid UTF-8 byte (0xff) before valid AuthURL JSON while CLI stays alive
  setBoth("status.json", { BackendState: "NeedsLogin" });
  setBoth("up-mode", "invalid-utf8");
  await compare("start login with leading 0xff byte", "/api/tailscale/login", "POST", undefined, { expectStatus: 200 });
  let afterFfOk = false;
  for (let i = 0; i < 40; i++) {
    const [st, sr] = [await call("ts", "/api/tailscale/state"), await call("rs", "/api/tailscale/state")];
    if (st.body?.data?.login?.state === "waiting" && sr.body?.data?.login?.state === "waiting"
      && st.body.data.login.url === "https://login.tailscale.com/a/after-0xff"
      && sr.body.data.login.url === "https://login.tailscale.com/a/after-0xff") {
      afterFfOk = true;
      break;
    }
    await Bun.sleep(50);
  }
  check("login after leading 0xff reaches waiting with AuthURL on both", afterFfOk);
  await compare("cancel invalid-utf8 login", "/api/tailscale/login/cancel", "POST", undefined, { expectStatus: 200 });

  // 5c. Concurrent POST /api/tailscale/login calls must atomically deduplicate to ONE fake CLI invocation
  setBoth("status.json", { BackendState: "NeedsLogin" });
  setBoth("status-delay", "1");
  setBoth("up-mode", "interactive");
  setBoth("up-calls.log", null);
  const [cTs1, cTs2, cRs1, cRs2] = await Promise.all([
    call("ts", "/api/tailscale/login", "POST"),
    call("ts", "/api/tailscale/login", "POST"),
    call("rs", "/api/tailscale/login", "POST"),
    call("rs", "/api/tailscale/login", "POST"),
  ]);
  let concWaiting = false;
  for (let i = 0; i < 40; i++) {
    const [st, sr] = [await call("ts", "/api/tailscale/state"), await call("rs", "/api/tailscale/state")];
    if (st.body?.data?.login?.state === "waiting" && sr.body?.data?.login?.state === "waiting") {
      concWaiting = true;
      break;
    }
    await Bun.sleep(50);
  }
  await Bun.sleep(150);
  const countLines = (side) => {
    const p = join(TS_STATES[side], "up-calls.log");
    return existsSync(p) ? readFileSync(p, "utf8").trim().split("\n").filter(Boolean).length : 0;
  };
  const [tsCalls, rsCalls] = [countLines("ts"), countLines("rs")];
  check("concurrent start_login spawns exactly one tailscale up on both servers",
    concWaiting
    && cTs1.status === 200 && cTs2.status === 200
    && cRs1.status === 200 && cRs2.status === 200
    && tsCalls === 1 && rsCalls === 1,
    { concWaiting, tsCalls, rsCalls });
  setBoth("status-delay", null);
  await compare("cancel concurrent login", "/api/tailscale/login/cancel", "POST", undefined, { expectStatus: 200 });

  // 6. Revert refusal retry once -> succeeds
  setBoth("up-mode", "revert-once");
  await compare("start login with revert refusal retry", "/api/tailscale/login", "POST", undefined, { expectStatus: 200 });
  let retriedOk = false;
  for (let i = 0; i < 40; i++) {
    const [st, sr] = [await call("ts", "/api/tailscale/state"), await call("rs", "/api/tailscale/state")];
    if (st.body?.data?.login?.state === "success" && sr.body?.data?.login?.state === "success") {
      retriedOk = true;
      break;
    }
    await Bun.sleep(50);
  }
  check("revert refusal retry succeeds on both", retriedOk);
  setBoth("up-mode", null);

  // 7. POST /api/tailscale/service validation & lifecycle
  setBoth("status.json", readyStatus({ tags: [] }));
  await compare("service empty body -> 400", "/api/tailscale/service", "POST", {}, { expectStatus: 400 });
  await compare("service invalid name -> 400", "/api/tailscale/service", "POST", { name: "Bad_Name" }, { expectStatus: 400 });
  await compare("service enable when untagged -> 409", "/api/tailscale/service", "POST", { enabled: true }, { expectStatus: 409 });

  // Ready & tagged
  setBoth("status.json", readyStatus({
    tags: ["tag:ppm"],
    capMap: { "services/my-ppm": [{}] },
  }));
  await compare("rename service while off", "/api/tailscale/service", "POST", { name: "my-ppm" }, { normalize: normPort, expectStatus: 200 });

  // Conflict when svc:my-ppm already serves another port
  setBoth("services/svc:my-ppm", "http://127.0.0.1:9999");
  await compare("enable conflict without replace -> 409 code=conflict", "/api/tailscale/service", "POST", { enabled: true }, { expectStatus: 409 });

  // Replace foreign target -> 200 + broadcasts tailscale:changed
  events.clear();
  await compare("enable with replace=true -> 200", "/api/tailscale/service", "POST", { enabled: true, replace: true }, { normalize: normPort, expectStatus: 200 });
  check("enable broadcast tailscale:changed", await events.seen("tailscale:changed"));

  // Rename while on -> 409
  await compare("rename while on -> 409", "/api/tailscale/service", "POST", { name: "other-ppm" }, { expectStatus: 409 });

  // Move to new name while on -> enables new name AND clears old svc:my-ppm
  await compare("move enabled service to new name -> 200", "/api/tailscale/service", "POST", { enabled: true, name: "ppm-v2" }, { normalize: normPort, expectStatus: 200 });
  check("old svc:my-ppm cleared on both after move",
    !existsSync(join(TS_STATES.ts, "services/svc:my-ppm"))
    && !existsSync(join(TS_STATES.rs, "services/svc:my-ppm")));

  // Disable -> clears svc:ppm-v2
  await compare("disable service -> 200", "/api/tailscale/service", "POST", { enabled: false }, { normalize: normPort, expectStatus: 200 });
  check("svc:ppm-v2 cleared on both after disable",
    !existsSync(join(TS_STATES.ts, "services/svc:ppm-v2"))
    && !existsSync(join(TS_STATES.rs, "services/svc:ppm-v2")));
} finally {
  events.close();
}

finish("p10-tailscale");
