// Paired contract for Slice 3 of Assistant MCP (System & Logs + Tunnels, 9 tools) against pinned TS (b22b8718):
//  - ppm_status (version, server pid/uptime/startedAt/lastRestartLogged, database profile/file, supervisor, platform)
//  - ppm_logs_search (refusals, unsafe regex refusals, literal + regex search, redaction of secrets/home/email/UUID/project names,
//    time window, pagination)
//  - ppm_memory_report (refusals, multi-run summary, downsampling to 40, [mem] warnings, empty supervisor role)
//  - system_resources (refusals, memory/disks/processes shape, never exposes cmdline/env)
//  - jira_config_get (refusals, unconfigured, configured with watcher + tokenSaved, cleared token credentialsProblem,
//    test:true unreachable + 6/10m rate limit, never leaks token)
//  - tunnels_status (allowlisted fields only, email tailnet stripped to MagicDNS suffix, ownedByThisPpm)
//  - port_forward_start (refusals, PPM own port refusal, deny & allow cloudflare, already-forwarded fast path,
//    tailscale unavailable refusal, allow tailscale forward, Full mode hard limit on cloudflare vs auto-allow on tailscale)
//  - port_forward_stop (refusals, unknown/external PID refusal, allow stop, stale when stopped while card waited)
//  - public_link_set (refusals, unchanged fast path, auth-off refusal, deny, allow on & off, stale when auth turned off while card waited)
import assert from "node:assert/strict";
import { chmodSync, copyFileSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { assertNoCard, runPaired, servers } from "./p8-assistant-tools-lib.mjs";

const H = process.env.HOME;
const P = H + "/amcp-sys-proj";
const TS_STATE_BY_LABEL = { rust: "/scratch/fake-ts-rs", ts: "/scratch/fake-ts-ts" };
const HOME_BY_LABEL = Object.fromEntries(servers.map(([label, , home]) => [label, home]));

const SYNTH_JIRA_TOKEN = "SYNTH-JIRA-SECRET-TOKEN-NEVER-LEAK-99";
const SYNTH_SK = "sk-abcdefghijklmnopqrstuvwxyz123456";
const SYNTH_UUID = "53952680-0b07-4a1c-8d3e-111111111111";

// Local loopback dev server so port_forward_start (cloudflare + tailscale) works cleanly offline.
const devServer = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  fetch() {
    return new Response("<html><body>ok</body></html>", {
      headers: { "content-type": "text/html; charset=utf-8" },
    });
  },
});

const parseFirst = (t) => JSON.parse(t.results[0]);

function writeTsState(label, file, content) {
  const dir = TS_STATE_BY_LABEL[label];
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, file), typeof content === "string" ? content : JSON.stringify(content));
}

try {
  await runPaired(
    "Assistant MCP system, logs & tunnel tools",
    async (kit) => {
      const { call, rec, turn, tool, refusals, mode, port, label } = kit;
      const ppmHome = HOME_BY_LABEL[label];

      // Install fake cloudflared in this server's PPM home.
      const binDir = join(ppmHome, "bin");
      mkdirSync(binDir, { recursive: true });
      copyFileSync("/contracts/fake-cloudflared.sh", join(binDir, "cloudflared"));
      chmodSync(join(binDir, "cloudflared"), 0o755);

      // Register two projects (one configured for Jira, one unconfigured) with deterministic names.
      const alphaDir = `${P}/${label}-alpha-app`;
      const betaDir = `${P}/${label}-beta-app`;
      mkdirSync(alphaDir, { recursive: true });
      mkdirSync(betaDir, { recursive: true });
      assert.equal((await call("POST", "/api/projects", { path: alphaDir, name: "alpha-app" }))[0], 201);
      assert.equal((await call("POST", "/api/projects", { path: betaDir, name: "beta-app" }))[0], 201);

      // Seed deterministic ppm.log + mem-diag.log + mem-diag.log.1 inside ppmHome.
      const baseMs = Date.now() - 2 * 60 * 60 * 1000;
      const isoAt = (offsetMin) => new Date(baseMs + offsetMin * 60_000).toISOString();
      const logLines = [
        `[${isoAt(0)}] [INFO] [supervisor] Server started (PID 1234)`,
        `[${isoAt(5)}] [INFO] [server] Opened /home/alice/alpha-app for user@example.org key=${SYNTH_SK} session=${SYNTH_UUID}`,
        `[${isoAt(10)}] [WARN] [mem] Memory watchdog RSS 612 MB on alpha-app`,
        `[${isoAt(15)}] [ERROR] [ai] Provider timeout after 30s`,
        `[${isoAt(20)}] [DEBUG] [server] Verbose trace alpha-app`,
      ];
      writeFileSync(join(ppmHome, "ppm.log"), logLines.join("\n") + "\n");

      const diagOld = [];
      for (let i = 0; i < 15; i++) {
        diagOld.push(
          JSON.stringify({
            t: isoAt(i),
            pid: 1001,
            upMin: i,
            rssMB: 120 + i,
            privateMB: 80 + i,
            heapMB: 40 + i,
            externalMB: 10,
            handles: 50 + i,
          }),
        );
      }
      writeFileSync(join(ppmHome, "mem-diag.log.1"), diagOld.join("\n") + "\n");

      const diagNew = [];
      for (let i = 0; i < 45; i++) {
        if (i === 5) {
          // Alert line must be excluded from samples & runs.
          diagNew.push(JSON.stringify({ t: isoAt(15 + i), pid: 2002, rssMB: 999, alert: "threshold" }));
        }
        diagNew.push(
          JSON.stringify({
            t: isoAt(15 + i),
            pid: 2002,
            upMin: i,
            rssMB: 200 + i,
            privateMB: 150 + i,
            heapMB: 60 + i,
            externalMB: 12,
            handles: 70 + i,
          }),
        );
      }
      writeFileSync(join(ppmHome, "mem-diag.log"), diagNew.join("\n") + "\n");

      // ---- 1. ppm_status ----
      {
        const t = await turn(tool("ppm_status"));
        assertNoCard(t, "ppm_status");
        const data = parseFirst(t);
        assert.equal(typeof data.version, "string");
        assert.ok(data.install.kind === "source" || data.install.kind === "binary");
        assert.equal(typeof data.install.folder, "string");
        assert.ok(data.server.pid > 0);
        assert.equal(typeof data.server.uptimeSec, "number");
        assert.equal(typeof data.server.startedAt, "string");
        assert.equal(typeof data.server.lastRestartLogged, "string", "restart line in ppm.log detected");
        assert.equal(data.database.profile, "default");
        assert.match(data.database.file, /^ppm(-rs)?\.db$/);
        assert.equal(data.supervisor.present, false);
        assert.equal(data.platform.os, process.platform);
        assert.equal(typeof data.platform.arch, "string");
        assert.equal(typeof data.platform.release, "string");
        rec("ppm_status.shape", {
          version: data.version,
          dbProfile: data.database.profile,
          supervisor: data.supervisor,
          hasRestart: data.server.lastRestartLogged !== null,
          platform: { os: data.platform.os, arch: data.platform.arch, release: data.platform.release },
          keys: Object.keys(data),
        });
      }

      // ---- 2. ppm_logs_search ----
      await refusals("ppm_logs_search.refusals", "ppm_logs_search", [
        ["bad source", { source: "nope" }],
        ["bad level", { level: "trace" }],
        ["bad limit 0", { limit: 0 }],
        ["bad limit 501", { limit: 501 }],
        ["bad from", { from: "yesterday" }],
        ["bad to", { to: 12345 }],
        ["from after to", { from: "2026-12-02T10:00:00Z", to: "2026-12-02T09:00:00Z" }],
        ["non-string pattern", { pattern: 42 }],
        ["too long pattern", { pattern: "a".repeat(201) }],
        ["regex backref", { pattern: "(a)\\1", regex: true }],
        ["regex lookaround", { pattern: "a(?=b)", regex: true }],
        ["regex nested quant", { pattern: "(a+)+", regex: true }],
        ["regex 4 unbounded", { pattern: "a+b+c+d+", regex: true }],
      ]);

      {
        const t = await turn(
          tool("ppm_logs_search", {
            from: new Date(baseMs - 60_000).toISOString(),
            to: new Date(baseMs + 30 * 60_000).toISOString(),
            level: "info",
            limit: 10,
          }),
        );
        assertNoCard(t, "ppm_logs_search.window");
        const data = parseFirst(t);
        const raw = JSON.stringify(data);
        assert.ok(!raw.includes(SYNTH_SK), "secret key must be redacted");
        assert.ok(!raw.includes("alice"), "home path must be redacted");
        assert.ok(!raw.includes("user@example.org"), "email must be redacted");
        assert.ok(!raw.includes(SYNTH_UUID), "full UUID must be redacted");
        assert.ok(!raw.includes("alpha-app"), "project name must be redacted");
        assert.ok(raw.includes("53952680"), "first 8 chars of UUID kept");
        assert.ok(raw.includes("<project>"), "project name replaced with <project>");
        assert.ok(raw.includes("<email>"), "email replaced with <email>");
        rec("ppm_logs_search.redacted", {
          returned: data.returned,
          redacted: data.redacted,
          dataNote: data.dataNote,
          lines: data.lines.map((l) => ({ level: l.level, source: l.source, tag: l.tag, text: l.text })),
        });
      }

      {
        const t = await turn(
          tool("ppm_logs_search", {
            from: new Date(baseMs - 60_000).toISOString(),
            to: new Date(baseMs + 30 * 60_000).toISOString(),
            level: "debug",
            pattern: "^server Verbose",
            regex: true,
          }),
        );
        assertNoCard(t, "ppm_logs_search.regex");
        const data = parseFirst(t);
        rec("ppm_logs_search.regex", {
          returned: data.returned,
          lines: data.lines.map((l) => ({ level: l.level, tag: l.tag, text: l.text })),
        });
      }

      // ---- 3. ppm_memory_report ----
      await refusals("ppm_memory_report.refusals", "ppm_memory_report", [
        ["bad role", { role: "worker" }],
        ["bad from", { from: "not-a-date" }],
        ["from after to", { from: "2026-12-02T10:00:00Z", to: "2026-12-02T09:00:00Z" }],
      ]);

      {
        const t = await turn(
          tool("ppm_memory_report", {
            from: new Date(baseMs - 60_000).toISOString(),
            to: new Date(baseMs + 90 * 60_000).toISOString(),
            role: "server",
          }),
        );
        assertNoCard(t, "ppm_memory_report.server");
        const data = parseFirst(t);
        assert.equal(data.samplesInWindow, 60);
        assert.equal(data.rows.length, 40, "thinned to MAX_MEMORY_ROWS=40");
        assert.equal(data.runs.length, 2, "two distinct PIDs across rotated + current");
        assert.equal(data.memWarnings.length, 1, "watchdog [mem] warning included");
        assert.ok(!JSON.stringify(data.memWarnings).includes("alpha-app"), "warning redacted");
        rec("ppm_memory_report.server", {
          file: data.file,
          units: data.units,
          samplesInWindow: data.samplesInWindow,
          rowCount: data.rows.length,
          firstRow: { pid: data.rows[0].pid, upMin: data.rows[0].upMin, rss: data.rows[0].rss, private: data.rows[0].private },
          lastRow: { pid: data.rows[39].pid, upMin: data.rows[39].upMin, rss: data.rows[39].rss, private: data.rows[39].private },
          runs: data.runs.map((r) => ({
            pid: r.pid,
            samples: r.samples,
            privateFirst: r.privateFirst,
            privateLast: r.privateLast,
            privatePeak: r.privatePeak,
            rssPeak: r.rssPeak,
          })),
          memWarnings: data.memWarnings.map((w) => ({ level: w.level, tag: w.tag, text: w.text })),
        });
      }

      {
        const t = await turn(
          tool("ppm_memory_report", {
            from: new Date(baseMs - 60_000).toISOString(),
            to: new Date(baseMs + 90 * 60_000).toISOString(),
            role: "supervisor",
          }),
        );
        assertNoCard(t, "ppm_memory_report.supervisor_empty");
        const data = parseFirst(t);
        rec("ppm_memory_report.supervisor_empty", {
          file: data.file,
          samplesInWindow: data.samplesInWindow,
          note: data.note,
          runs: data.runs,
          rows: data.rows,
        });
      }

      // ---- 4. system_resources ----
      await refusals("system_resources.refusals", "system_resources", [
        ["top 0", { top: 0 }],
        ["top 26", { top: 26 }],
        ["top float", { top: 2.5 }],
        ["bad sortBy", { sortBy: "cpu" }],
      ]);

      {
        const t = await turn(tool("system_resources", { top: 3, sortBy: "workingSet" }));
        assertNoCard(t, "system_resources.ok");
        const data = parseFirst(t);
        assert.equal(data.platform, process.platform);
        assert.ok(data.uptimeSec > 0);
        assert.ok(data.memory.totalMB > 0);
        assert.equal(typeof data.memory.availableMB, "number");
        assert.equal(typeof data.memory.usedPercent, "number");
        if (process.platform === "linux") {
          assert.equal(typeof data.memory.commitUsedMB, "number");
          assert.equal(typeof data.memory.swapTotalMB, "number");
        } else if (process.platform === "darwin") {
          assert.equal(data.memory.commitUsedMB, undefined);
        }
        assert.ok(Array.isArray(data.disks));
        assert.equal(data.processes.sortedBy, "workingSet");
        assert.ok(data.processes.count >= 1);
        assert.ok(data.processes.top.length >= 1 && data.processes.top.length <= 3);
        const expectedProcKeys =
          process.platform === "win32"
            ? ["name", "pid", "ppid", "privateMB", "startedAt", "workingSetMB"]
            : ["name", "pid", "ppid", "startedAt", "workingSetMB"];
        for (const p of data.processes.top) {
          assert.deepEqual(Object.keys(p).sort(), expectedProcKeys);
        }
        rec("system_resources.shape", {
          platform: data.platform,
          memoryKeys: Object.keys(data.memory),
          sortedBy: data.processes.sortedBy,
          topLen: data.processes.top.length,
          procKeys: Object.keys(data.processes.top[0]),
          note: data.note,
        });
      }

      // ---- 5. jira_config_get ----
      await refusals("jira_config_get.refusals", "jira_config_get", [
        ["non-string project", { project: 123 }],
        ["non-bool test", { test: "yes" }],
        ["unknown project", { project: "no-such-project" }],
      ]);

      // Configure Jira on alpha-app with 1 watcher, leave beta-app unconfigured.
      const [, jiraProjs] = await call("GET", "/api/jira/config/projects");
      const alphaId = jiraProjs.data.find((p) => p.name === "alpha-app").id;
      const [putStatus, putRes] = await call("PUT", `/api/jira/config/${alphaId}`, {
        baseUrl: "https://jira.example.invalid",
        email: "dev@example.invalid",
        token: SYNTH_JIRA_TOKEN,
      });
      assert.equal(putStatus, 200);
      const [watchStatus] = await call("POST", "/api/jira/watchers", {
        configId: putRes.data.id,
        name: "My bugs",
        jql: "project = DEMO",
        mode: "notify",
        intervalMs: 60000,
      });
      assert.equal(watchStatus, 201);

      {
        const t = await turn(tool("jira_config_get"));
        assertNoCard(t, "jira_config_get.all");
        assert.ok(!t.results[0].includes(SYNTH_JIRA_TOKEN), "Jira token must never leak");
        rec("jira_config_get.all", parseFirst(t));
      }

      // Run 7 connection tests in ONE chat: first 6 answer unreachable (no token leak), 7th is rate-limited.
      {
        const seqCalls = Array.from({ length: 7 }, () => ["jira_config_get", { project: "alpha-app", test: true }]);
        const t = await turn("seq " + JSON.stringify(seqCalls));
        assertNoCard(t, "jira_config_get.test_rate_limit");
        assert.equal(t.results.length, 7);
        for (const r of t.results) assert.ok(!r.includes(SYNTH_JIRA_TOKEN), "token never leaks during test");
        rec("jira_config_get.test_1_and_7", {
          first: JSON.parse(t.results[0]),
          sixth: JSON.parse(t.results[5]),
          seventh: JSON.parse(t.results[6]),
        });
      }

      // Host change without new token clears token -> credentialsProblem set, test:true reports not run.
      assert.equal(
        (await call("PUT", `/api/jira/config/${alphaId}`, {
          baseUrl: "https://jira-moved.example.invalid",
          email: "dev@example.invalid",
        }))[0],
        200,
      );
      {
        const t = await turn(tool("jira_config_get", { project: "alpha-app", test: true }));
        assertNoCard(t, "jira_config_get.no_token");
        rec("jira_config_get.no_token", parseFirst(t));
      }

      // ---- 6. tunnels_status + port_forward_start + port_forward_stop ----
      // Configure fake Tailscale with an email-based personal tailnet name (must be stripped to MagicDNS suffix!).
      writeTsState(label, "status.json", {
        BackendState: "Running",
        CurrentTailnet: { Name: "alice@example.org", MagicDNSSuffix: "tail-fixture.ts.net" },
        Self: { DNSName: "box.tail-fixture.ts.net." },
        CertDomains: ["box.tail-fixture.ts.net"],
      });

      {
        const t = await turn(tool("tunnels_status"));
        assertNoCard(t, "tunnels_status.initial");
        const data = parseFirst(t);
        assert.ok(!JSON.stringify(data).includes("alice@example.org"), "email tailnet stripped");
        assert.equal(data.tailscale.tailnet, "tail-fixture.ts.net");
        rec("tunnels_status.initial", data);
      }

      await refusals("port_forward_start.refusals", "port_forward_start", [
        ["port 0", { port: 0 }],
        ["port 70000", { port: 70000 }],
        ["port float", { port: 3000.5 }],
        ["bad via", { port: devServer.port, via: "ngrok" }],
        ["ppm own port", { port }],
      ]);

      // Deny Cloudflare forward (card shows warning, nothing started).
      {
        const t = await turn(tool("port_forward_start", { port: devServer.port }), () => false);
        rec("port_forward_start.cf_deny", { cards: t.cards, resolved: t.resolved, result: parseFirst(t) });
      }

      // Even in Full mode, Cloudflare port_forward_start hits the hard limit and STILL shows a card!
      assert.equal(await mode("full"), 200);
      let cfPid = null;
      {
        const t = await turn(tool("port_forward_start", { port: devServer.port }), () => true);
        assert.equal(t.cards.length, 1, "cloudflare forward MUST still ask in Full mode (hard limit)");
        const res = parseFirst(t);
        assert.equal(res.outcome, "forwarded");
        assert.match(res.url, /^https:\/\/.*\.trycloudflare\.com$/);
        rec("port_forward_start.cf_allow_full_mode_still_asks", {
          cards: t.cards,
          resolved: t.resolved,
          result: { ...res, url: "<CF_URL>" },
        });
      }

      // Already-forwarded fast path asks no card even in Ask mode.
      assert.equal(await mode("ask"), 200);
      {
        const t = await turn(tool("port_forward_start", { port: devServer.port }));
        assertNoCard(t, "port_forward_start.already_forwarded");
        const res = parseFirst(t);
        assert.equal(res.outcome, "already-forwarded");
        cfPid = res.pid;
        assert.ok(Number.isInteger(cfPid) && cfPid > 0);
        rec("port_forward_start.already_forwarded", {
          outcome: res.outcome,
          port: res.port,
          via: res.via,
          hasUrl: typeof res.url === "string",
          hasPid: cfPid > 0,
        });
      }

      // Tailscale forward: in Full mode, Tailscale has NO hard limit and auto-approves without a card!
      assert.equal(await mode("full"), 200);
      let tsPid = null;
      {
        const t = await turn(tool("port_forward_start", { port: devServer.port, via: "tailscale" }));
        assertNoCard(t, "port_forward_start.tailscale_full_mode_auto");
        const res = parseFirst(t);
        assert.equal(res.outcome, "forwarded");
        assert.equal(res.via, "tailscale");
        rec("port_forward_start.tailscale_full_mode_auto", res);
      }

      // Check tunnels_status lists both own forwards with ownedByThisPpm: true.
      {
        const t = await turn(tool("tunnels_status"));
        assertNoCard(t, "tunnels_status.two_forwards");
        const data = parseFirst(t);
        const mine = data.forwards.filter((f) => f.ownedByThisPpm).sort((a, b) => a.via.localeCompare(b.via));
        assert.equal(mine.length, 2);
        tsPid = mine.find((f) => f.via === "tailscale").pid;
        rec(
          "tunnels_status.two_forwards",
          mine.map((f) => ({
            port: f.port,
            via: f.via,
            source: f.source,
            protected: f.protected,
            ownedByThisPpm: f.ownedByThisPpm,
            hasUrl: typeof f.url === "string",
          })),
        );
      }

      // Switch back to Ask mode for stop + public_link_set card checks.
      assert.equal(await mode("ask"), 200);

      // port_forward_stop refusals (including ambiguity when port is forwarded 2 ways!).
      await refusals("port_forward_stop.refusals", "port_forward_stop", [
        ["neither port nor pid", {}],
        ["both port and pid", { port: devServer.port, pid: cfPid }],
        ["bad pid 0", { pid: 0 }],
        ["unknown pid", { pid: 999999 }],
        ["unforwarded port", { port: 65000 }],
        ["ambiguous port", { port: devServer.port }],
      ]);

      // Stop Tailscale forward by pid (allow).
      {
        const t = await turn(tool("port_forward_stop", { pid: tsPid }), () => true);
        const res = parseFirst(t);
        rec("port_forward_stop.ts_allow", {
          cardHeadline: t.cards[0]?.summary?.headline,
          cardVia: t.cards[0]?.summary?.facts?.[1],
          resolved: t.resolved,
          result: { outcome: res.outcome, port: res.port, via: res.via, url: res.url },
        });
      }

      // Stale stop: stop the Cloudflare forward via REST while the card waits, then Allow -> stale!
      {
        const t = await turn(tool("port_forward_stop", { port: devServer.port }), async () => {
          const [st] = await call("DELETE", `/api/tunnels/${cfPid}`);
          assert.equal(st, 200);
          return true;
        });
        const res = parseFirst(t);
        rec("port_forward_stop.stale", {
          cardHeadline: t.cards[0]?.summary?.headline,
          resolved: t.resolved,
          result: { outcome: res.outcome, port: res.port, note: res.note },
        });
      }

      // Tailscale unavailable refusal on port_forward_start.
      writeTsState(label, "status.json", { BackendState: "Stopped" });
      await refusals("port_forward_start.ts_stopped", "port_forward_start", [
        ["tailscale stopped", { port: devServer.port, via: "tailscale" }],
      ]);

      // ---- 7. public_link_set ----
      await refusals("public_link_set.refusals", "public_link_set", [
        ["non-bool enabled", { enabled: "yes" }],
        ["missing enabled", {}],
      ]);

      // Unchanged fast path (public link defaults to enabled: true -> enabled: true answers unchanged with no card).
      {
        const t = await turn(tool("public_link_set", { enabled: true }));
        assertNoCard(t, "public_link_set.unchanged_true");
        rec("public_link_set.unchanged_true", parseFirst(t));
      }

      // Switch off first (Ask mode shows card -> Allow -> switched).
      {
        const t = await turn(tool("public_link_set", { enabled: false }), () => true);
        rec("public_link_set.disable_ask_allow", { cards: t.cards, resolved: t.resolved, result: parseFirst(t) });
      }

      // Unchanged fast path now that it is off (enabled: false answers unchanged with no card).
      {
        const t = await turn(tool("public_link_set", { enabled: false }));
        assertNoCard(t, "public_link_set.unchanged_false");
        rec("public_link_set.unchanged_false", parseFirst(t));
      }

      // Deny enabling public link (auth is on by default in contract sandboxes).
      {
        const t = await turn(tool("public_link_set", { enabled: true }), () => false);
        rec("public_link_set.enable_deny", { cards: t.cards, resolved: t.resolved, result: parseFirst(t) });
      }

      // Stale enable: turn auth off while the card waits, then Allow -> stale (never enables without login!).
      {
        const t = await turn(tool("public_link_set", { enabled: true }), async () => {
          const [st] = await call("PUT", "/api/settings/config-key", { key: "auth.enabled", value: false });
          assert.equal(st, 200);
          return true;
        });
        rec("public_link_set.enable_stale_auth_off", {
          cards: t.cards,
          resolved: t.resolved,
          result: parseFirst(t),
        });
      }

      // With auth off, public_link_set(true) refuses BEFORE showing a card.
      await refusals("public_link_set.auth_off_refusal", "public_link_set", [
        ["auth off", { enabled: true }],
      ]);

      // Re-enable auth; in Full mode, public_link_set(true) MUST still show a card (hard limit)!
      assert.equal((await call("PUT", "/api/settings/config-key", { key: "auth.enabled", value: true }))[0], 200);
      assert.equal(await mode("full"), 200);
      {
        const t = await turn(tool("public_link_set", { enabled: true }), () => true);
        assert.equal(t.cards.length, 1, "public_link_set(true) MUST still ask in Full mode (hard limit)");
        rec("public_link_set.enable_allow_full_mode_still_asks", {
          cards: t.cards,
          resolved: t.resolved,
          result: parseFirst(t),
        });
      }

      // Disabling public link in Full mode has NO hard limit and auto-approves without a card!
      {
        const t = await turn(tool("public_link_set", { enabled: false }));
        assertNoCard(t, "public_link_set.disable_full_mode_auto");
        rec("public_link_set.disable_full_mode_auto", parseFirst(t));
      }

      return kit.log;
    },
    {
      scrub(text, label) {
        const home = HOME_BY_LABEL[label];
        const port = servers.find(([l]) => l === label)[1];
        return text
          .replaceAll(home, "<HOME>")
          .replaceAll(`Port ${port}`, "Port <PPM_PORT>")
          .replace(/pids \d+ via (\w+), \d+ via (\w+)/g, "pids <PID> via $1, <PID> via $2")
          .replaceAll(`${label}-alpha-app`, "SIDE-alpha-app")
          .replaceAll(`${label}-beta-app`, "SIDE-beta-app");
      },
    },
  );
} finally {
  devServer.stop(true);
}
