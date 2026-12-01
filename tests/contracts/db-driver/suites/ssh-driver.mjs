// SSH tunnels: the driver is missing (424) until installed, then password and key logins, a bastion, the failures a person meets, and
// that Disconnect, Delete and removing the driver really close the tunnel (counted at the sshd, per server).
// The database sits behind a disposable sshd and has no address of its own: `localhost` below is what the SSH server sees.
import { cpSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";

export default async function (ctx) {
  const { engine, step, sides, record } = ctx;
  const inner = engine === "postgres" ? 5432 : 3306;
  const base = "/api/db/connections";
  const url = (port = inner) => `${engine}://${ctx.user}:%PW%@localhost:${port}/%DB%`;
  const tunnel = (extra = {}) => ({ enabled: true, host: "127.0.0.1", port: "%SSHPORT%", user: "%SSHUSER%", auth: "password", password: "%SSHPW%", ...extra });
  const key = (name, extra = {}) => tunnel({ auth: "keyFile", password: undefined, keyFile: `/scratch/ssh/${name}`, ...extra });
  const cfg = (ssh, port) => ({ connectionString: url(port), ssh });
  const test = (label, ssh, expect, port) => step(label, "POST", "/api/db/test", { type: engine, connectionConfig: cfg(ssh, port) }, { expect });

  // ------------------------------------------------------------------------------------- what the sshd sees, per server
  const openAt = (side) => {
    try { return Number(readFileSync(side.sshCount, "utf8")); } catch { return -1; }
  };
  /** The number of SSH connections each server holds open to the sshd, once it has settled on `want`. */
  async function held(label, want) {
    const seen = await Promise.all(sides.map(async (side) => {
      for (let waited = 0; waited < 8000 && openAt(side) !== want; waited += 100) await new Promise((r) => setTimeout(r, 100));
      return { open: openAt(side) };
    }));
    record(label, { sshConnections: true, expected: want }, { status: 200, body: seen[0] }, { status: 200, body: seen[1] });
    ctx.expectTs(label, seen[0].open === want, `the TS server holds ${seen[0].open} SSH connections, expected ${want}`);
  }

  // --------------------------------------------------------------------------------------------- before the driver is in
  await step("drivers before install", "GET", "/api/db/drivers", undefined, { expect: 200 });
  await test("test needs the ssh driver", tunnel(), 424);
  await ctx.connect("main", { name: "Tunnelled", url: url(), extra: { ssh: tunnel() } });
  await step("list shows the tunnel", "GET", base, undefined, { expect: 200 });
  await step("tables need the ssh driver", "GET", base + "/{main}/tables", undefined, { expect: 424 });
  await step("saved test needs the ssh driver", "POST", base + "/{main}/test", undefined, { expect: 424 });
  await step("query needs the ssh driver", "POST", base + "/{main}/query", { sql: "SELECT 1 AS n" }, { expect: 424 });
  await step("agent lookup", "GET", "/api/db/ssh/agent", undefined, { expect: 200 });
  await held("nothing open before install", 0);

  // ----------------------------------------------------------------------------------------------------------- install
  // Rust: the route itself. TypeScript would download ssh2 from the registry, which this sandbox has no way to reach: the pinned
  // package is bundled once by the runner (as it does for mysql2) and put where an install would have put it.
  const rsInstall = await ctx.http("rs", "POST", "/api/db/drivers/ssh/install");
  const tsDriverDir = `${sides[0].home}/db-drivers/ssh`;
  mkdirSync(tsDriverDir, { recursive: true });
  for (const file of readdirSync("/scratch/ssh-driver")) cpSync(`/scratch/ssh-driver/${file}`, `${tsDriverDir}/${file}`);
  const tsDrivers = await ctx.http("ts", "GET", "/api/db/drivers");
  const tsEntry = tsDrivers.body?.data?.find?.((d) => d.id === "ssh");
  record("install the ssh driver", { method: "POST", path: "/api/db/drivers/ssh/install" }, { status: 200, type: "application/json", body: { data: tsEntry, ok: true } }, rsInstall);
  ctx.expectTs("the ssh driver counts as installed", tsEntry?.state === "installed", JSON.stringify(tsEntry));
  await step("drivers after install", "GET", "/api/db/drivers", undefined, { expect: 200 });

  // ------------------------------------------------------------------------------------------------------ the password
  await step("agent lookup without an agent", "GET", "/api/db/ssh/agent", undefined, { expect: 200 });
  await test("password login", tunnel(), 200);
  await test("password login again: host key now known", tunnel(), 200);
  await held("a test leaves no tunnel", 0);
  await test("wrong password", tunnel({ password: "not-the-password" }), 200);
  await test("wrong login", tunnel({ user: "nobody-here" }), 200);
  await test("empty password", tunnel({ password: "" }), 200);
  await test("forwarding refused for this login", tunnel({ user: "nofwd" }), 200);
  await test("nothing listening on the ssh port", tunnel({ port: 9 }), 200);
  await test("nothing behind the tunnel at the database port", tunnel(), 200, 5999);
  await test("bastion host that does not parse", tunnel({ bastionHost: "ssh://x" }), 400);
  await test("ssh port out of range", tunnel({ port: 70000 }), 400);
  await test("ssh without a host", tunnel({ host: "" }), 400);

  // -------------------------------------------------------------------------------------------------------- key files
  await test("key file", key("id_ed25519"), 200);
  await test("rsa key file", key("id_rsa"), 200);
  await test("key with its passphrase", key("id_ed25519_pass", { passphrase: "%PASSPHRASE%" }), 200);
  await test("key without its passphrase", key("id_ed25519_pass"), 200);
  await test("key with a wrong passphrase", key("id_ed25519_pass", { passphrase: "wrong-passphrase" }), 200);
  await test("a key the sshd does not know", key("id_unauthorized"), 200);
  await test("key file that does not exist", key("missing"), 200);
  await test("key file that is a folder", key("", { keyFile: "/scratch/ssh" }), 200);
  await test("public half given as the key", key("id_ed25519.pub"), 200);
  await test("key file without a path", key("id_ed25519", { keyFile: "" }), 400);
  await test("key file with a relative path", key("id_ed25519", { keyFile: "id_ed25519" }), 400);
  await test("agent method without an agent", tunnel({ auth: "agent", password: undefined }), 200);

  // ------------------------------------------------------------------------------------------------------- a bastion
  // The bastion is the sshd itself; the SSH server is then reached as `localhost:22` from inside it.
  await test("through a bastion", tunnel({ host: "localhost", port: 22, bastionHost: "%SSHUSER%@127.0.0.1:%SSHPORT%" }), 200);
  await test("through a bastion with a wrong password", tunnel({ host: "localhost", port: 22, bastionHost: "%SSHUSER%@127.0.0.1:%SSHPORT%", password: "nope" }), 200);
  await test("bastion cannot reach the ssh server", tunnel({ host: "localhost", port: 2222, bastionHost: "%SSHUSER%@127.0.0.1:%SSHPORT%" }), 200);

  // --------------------------------------------------------------------------------------------------- a changed host key
  // A different key recorded for the host: the login must be refused before any credential is sent.
  const stranger = readFileSync("/scratch/ssh/id_unauthorized.pub", "utf8").split(" ")[1];
  for (const side of sides) {
    const dir = `${side.home}/ssh`;
    mkdirSync(dir, { recursive: true, mode: 0o700 });
    writeFileSync(`${dir}/known_hosts`, `[127.0.0.1]:${side.sshPort} ssh-ed25519 ${stranger}\n`, { mode: 0o600 });
  }
  await test("host key changed", tunnel(), 200);
  await test("host key still changed", key("id_ed25519"), 200);
  for (const side of sides) rmSync(`${side.home}/ssh/known_hosts`);
  await test("host key forgotten, recorded again", tunnel(), 200);

  // ------------------------------------------------------------------- a saved connection through the tunnel, and teardown
  await step("tables through the tunnel", "GET", base + "/{main}/tables", undefined, { expect: 200 });
  await step("query through the tunnel", "POST", base + "/{main}/query", { sql: "SELECT 1 AS n" }, { expect: 200 });
  await step("databases through the tunnel", "GET", base + "/{main}/databases", undefined, { expect: 200 });
  await step("saved test through the tunnel", "POST", base + "/{main}/test", undefined, { expect: 200 });
  await held("one tunnel stays up for the saved connection", 1);
  await step("disconnect", "POST", base + "/{main}/disconnect", {}, { expect: 200 });
  await held("disconnect closes the tunnel", 0);
  await step("tables reopen the tunnel", "GET", base + "/{main}/tables", undefined, { expect: 200 });
  await held("reopened", 1);
  await step("delete the connection", "DELETE", base + "/{main}", undefined, { expect: 200 });
  await held("delete closes the tunnel", 0);

  await ctx.connect("keyed", { name: "Keyed", url: url(), extra: { ssh: key("id_ed25519") } });
  await step("tables through a key tunnel", "GET", base + "/{keyed}/tables", undefined, { expect: 200 });
  await held("key tunnel up", 1);
  await step("remove the ssh driver", "DELETE", "/api/db/drivers/ssh", undefined, { expect: 200 });
  await held("removing the driver closes the tunnel", 0);
  await step("drivers after removal", "GET", "/api/db/drivers", undefined, { expect: 200 });
  await step("tables need the driver again", "GET", base + "/{keyed}/tables", undefined, { expect: 424 });
}
