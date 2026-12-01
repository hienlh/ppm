// TLS through an SSH tunnel. The database serves TLS behind the sshd, with a certificate that names db.fixture.test and nothing
// else (the sshd resolves that name to itself); a recorder on the last leg (the SSH server's own connection to the database)
// reads off the wire whether it was encrypted and whether the password crossed it as is.
//   - the certificate is checked against the DATABASE's host name as written in the connection, never the tunnel's 127.0.0.1;
//   - a configured TLS mode really encrypts the last leg, and no mode ever puts the password on it in clear text
//     (MySQL's caching_sha2 full authentication sends it RSA-encrypted unless the driver trusts the connection as private).
import { cpSync, mkdirSync, readdirSync } from "node:fs";

export default async function (ctx) {
  const { engine, step, sides, record } = ctx;
  const inner = engine === "postgres" ? 5432 : 3306;
  const param = engine === "postgres" ? "sslmode" : "ssl-mode";
  const modes = engine === "postgres"
    ? { disable: "disable", require: "require", ca: "verify-ca", full: "verify-full" }
    : { disable: "DISABLED", require: "REQUIRED", ca: "VERIFY_CA", full: "VERIFY_IDENTITY" };
  const CA = "/scratch/ssh-tls/ca.pem";
  const OTHER_CA = "/scratch/ssh-tls/ca2.pem";
  const tunnel = { enabled: true, host: "127.0.0.1", port: "%SSHPORT%", user: "%SSHUSER%", auth: "password", password: "%SSHPW%" };
  const config = (host, mode, ca) => ({
    connectionString: `${engine}://${ctx.user}:%PW%@${host}:${inner}/%DB%${mode ? `?${param}=${mode}` : ""}`,
    ...(ca ? { ssl: { ca } } : {}),
    ssh: tunnel,
  });
  const test = async (label, host, mode, ca, ok) => {
    const { ts } = await step(label, "POST", "/api/db/test", { type: engine, connectionConfig: config(host, mode, ca) }, { expect: 200 });
    ctx.expectTs(label, ts.body?.data?.ok === ok, `TS answered ok=${ts.body?.data?.ok}: ${JSON.stringify(ts.body).slice(0, 300)}`);
    return ts;
  };

  // ------------------------------------------------------------------------------------------------- the ssh driver goes in
  const rsInstall = await ctx.http("rs", "POST", "/api/db/drivers/ssh/install");
  const tsDriverDir = `${sides[0].home}/db-drivers/ssh`;
  mkdirSync(tsDriverDir, { recursive: true });
  for (const file of readdirSync("/scratch/ssh-driver")) cpSync(`/scratch/ssh-driver/${file}`, `${tsDriverDir}/${file}`);
  const tsEntry = (await ctx.http("ts", "GET", "/api/db/drivers")).body?.data?.find?.((d) => d.id === "ssh");
  record("install the ssh driver", { method: "POST", path: "/api/db/drivers/ssh/install" }, { status: 200, type: "application/json", body: { data: tsEntry, ok: true } }, rsInstall);
  ctx.expectTs("the ssh driver counts as installed", tsEntry?.state === "installed", JSON.stringify(tsEntry));

  // ---------------------------------------------------------------------------------------------- what is verified, and against what
  await test("verify-full, the name in the certificate", "db.fixture.test", modes.full, CA, true);
  await test("verify-full, a name the certificate lacks", "localhost", modes.full, CA, false);
  await test("verify-full, an address the certificate lacks", "127.0.0.1", modes.full, CA, false);
  await test("verify-full, another CA", "db.fixture.test", modes.full, OTHER_CA, false);
  await test("verify-ca ignores the name", "localhost", modes.ca, CA, true);
  await test("verify-ca, another CA", "db.fixture.test", modes.ca, OTHER_CA, false);
  await test("require checks nothing", "localhost", modes.require, undefined, true);
  await test("disable", "localhost", modes.disable, undefined, true);
  await test("no mode given", "localhost", undefined, undefined, true);

  // -------------------------------------------------------------------------------------------------------- the last leg's wire
  // One saved connection per side and case, a marked query, a disconnect: the recorder says what that side's connections carried.
  let n = 0;
  async function wire(label, host, mode, ca, expected) {
    const out = {};
    const tag = ++n;
    const settle = (ms) => new Promise((r) => setTimeout(r, ms));
    for (const side of sides) {
      // A fresh password cache, so MySQL's authentication is the full one (the one that can send the password).
      if (engine === "mysql") await ctx.admin("FLUSH PRIVILEGES");
      await settle(700);
      const mark = ctx.finalLegMark();
      const call = (method, path, body) => ctx.http(side.name, method, path, body);
      const saved = await call("POST", "/api/db/connections", { type: engine, name: `wire-${tag}`, connectionConfig: config(host, mode, ca), readonly: 1 });
      const id = saved.body?.data?.id;
      const answered = id === undefined ? undefined : await call("POST", `/api/db/connections/${id}/query`, { sql: `SELECT 'tlsmark-${side.name}-${tag}' AS m` });
      if (id !== undefined) {
        await call("POST", `/api/db/connections/${id}/disconnect`, {});
        await call("DELETE", `/api/db/connections/${id}`);
      }
      out[side.name] = { saved: saved.status, query: answered?.status, wire: await ctx.finalLeg(mark) };
    }
    record(label, { wire: true, host, mode: mode ?? null }, out.ts, out.rs);
    const w = out.ts.wire;
    ctx.expectTs(label, out.ts.query === 200 && w.connections && !w.passwordInClear && JSON.stringify(w.channels) === JSON.stringify([expected]),
      `TS: ${JSON.stringify(out.ts)}`);
    ctx.expectTs(`${label}: ${expected === "tls" ? "no marker in clear" : "marker visible"}`, expected === "tls" ? w.plainMarkers.length === 0 : w.plainMarkers.length > 0, JSON.stringify(w));
  }
  await wire("wire, verify-full", "db.fixture.test", modes.full, CA, "tls");
  await wire("wire, verify-ca", "localhost", modes.ca, CA, "tls");
  await wire("wire, require", "localhost", modes.require, undefined, "tls");
  await wire("wire, disable", "localhost", modes.disable, undefined, "plain");
  await wire("wire, no mode given", "localhost", undefined, undefined, "plain");
}
