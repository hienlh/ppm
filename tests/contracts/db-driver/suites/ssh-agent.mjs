// SSH agent method: the runner starts an ssh-agent of its own holding the unprotected key and points both servers at it
// (SSH_AUTH_SOCK), so `/api/db/ssh/agent` finds it and the login signs through it. The no-agent answers are in ssh-driver.
import { cpSync, mkdirSync, readdirSync } from "node:fs";

export default async function (ctx) {
  const { engine, step, sides, record } = ctx;
  const inner = engine === "postgres" ? 5432 : 3306;
  const url = `${engine}://${ctx.user}:%PW%@localhost:${inner}/%DB%`;
  const agent = { enabled: true, host: "127.0.0.1", port: "%SSHPORT%", user: "%SSHUSER%", auth: "agent" };
  const test = (label, ssh, expect) => step(label, "POST", "/api/db/test", { type: engine, connectionConfig: { connectionString: url, ssh } }, { expect });

  await step("agent lookup", "GET", "/api/db/ssh/agent", undefined, { expect: 200 });
  // The driver goes in the way ssh-driver's install step does it.
  const rsInstall = await ctx.http("rs", "POST", "/api/db/drivers/ssh/install");
  const tsDriverDir = `${sides[0].home}/db-drivers/ssh`;
  mkdirSync(tsDriverDir, { recursive: true });
  for (const file of readdirSync("/scratch/ssh-driver")) cpSync(`/scratch/ssh-driver/${file}`, `${tsDriverDir}/${file}`);
  const tsEntry = (await ctx.http("ts", "GET", "/api/db/drivers")).body?.data?.find?.((d) => d.id === "ssh");
  record("install the ssh driver", { method: "POST", path: "/api/db/drivers/ssh/install" }, { status: 200, type: "application/json", body: { data: tsEntry, ok: true } }, rsInstall);
  ctx.expectTs("the ssh driver counts as installed", tsEntry?.state === "installed", JSON.stringify(tsEntry));

  await test("agent login", agent, 200);
  await test("agent login for a login the agent's key is not for", { ...agent, user: "nofwd" }, 200);
  await test("agent login again: host key known", agent, 200);
  await ctx.connect("agent", { name: "Agent", url, extra: { ssh: agent } });
  await step("tables through the agent tunnel", "GET", "/api/db/connections/{agent}/tables", undefined, { expect: 200 });
  await step("disconnect", "POST", "/api/db/connections/{agent}/disconnect", {}, { expect: 200 });
}
