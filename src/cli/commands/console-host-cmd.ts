import type { Command } from "commander";
import { getConsoleHostStatus, turnConsoleHostOff } from "../../services/console-host/console-host-status.ts";
import { readPathStats } from "../../services/console-host/console-host-path-stats.ts";
import type { ConsoleHostOverview } from "../../shared/console-host.ts";
import { serverRequest, ServerDownError } from "../utils/ppm-server-client.ts";

/**
 * `ppm console-host`: the Remote Desktop service that also reaches the sign-in, lock and UAC
 * screens. Like every command, these go through the running PPM (`/api/console-host`), so what
 * they show and do is what Settings shows and does. With no PPM running they ask the service's
 * control pipe themselves, after saying so: neither touches PPM's database, and switching the
 * service off must work even when PPM is down. They can only read its state or switch it off;
 * installing, switching back on and removing need an administrator and stay in the installer.
 */

function serviceLine(s: ConsoleHostOverview): string {
  if (!s.supported) return "not available on this platform (the old Remote Desktop is used)";
  switch (s.service) {
    case "absent": return "not installed or switched off (the old Remote Desktop is used)";
    case "off": return "installed, switched off";
    case "on": return "running";
    default: return `not answering${s.error ? ` (${s.error})` : ""}`;
  }
}

export function formatConsoleHostStatus(s: ConsoleHostOverview): string {
  const lines = [`Service:        ${serviceLine(s)}`];
  if (s.coreVersion || s.uiVersion) lines.push(`Versions:       core ${s.coreVersion ?? "?"}, viewer ${s.uiVersion ?? "?"}`);
  if (s.relayEnabled !== undefined) lines.push(`Through PPM:    ${s.relayEnabled ? "allowed" : "switched off at install"}`);
  if (s.mode) lines.push(`Mode:           ${s.mode === "test" ? `test${s.expiresAt ? `, stops working ${new Date(s.expiresAt).toISOString()}` : ""}` : "permanent"}`);
  if (s.directOrigin) lines.push(`Tailscale page: ${s.directOrigin}${s.directListening === false ? " (not listening)" : ""}`);
  if (s.session) lines.push(`Session now:    ${s.session.path === "direct" ? "Tailscale" : "through PPM"}, since ${new Date(s.session.since).toISOString()}`);
  if (s.tunnel) lines.push(`Own address:    https://${s.tunnel.hostname} (${s.tunnel.rights === "full" ? "full rights" : "your account's rights"})`);
  if (s.lockout?.direct || s.lockout?.relay || s.lockout?.tunnel) {
    const locked = [s.lockout.direct && "Tailscale", s.lockout.relay && "through PPM", s.lockout.tunnel && "own address"].filter(Boolean).join(" and ");
    lines.push(`Locked out:     ${locked} (too many failed attempts)`);
  }
  const c = s.paths.counts;
  lines.push(`Openings:       Tailscale ${c.direct + c["direct-window"]}, through PPM ${c.relay}, old path ${c.legacy}, blocked ${c.blocked}`);
  lines.push(`Old path used:  ${s.paths.fallbacks} time(s) on this machine`);
  return lines.join("\n");
}

export function registerConsoleHostCommands(program: Command): void {
  const cmd = program
    .command("console-host")
    .description("Remote Desktop service (sign-in, lock and UAC screens): status and emergency off");

  cmd
    .command("status")
    .description("Show whether the service is installed and running, and which path Remote Desktop has been using")
    .option("--json", "print the status as JSON")
    .action(async (opts: { json?: boolean }) => {
      let s: ConsoleHostOverview;
      try {
        s = await serverRequest<ConsoleHostOverview>("GET", "/console-host/status");
      } catch (e) {
        if (!(e instanceof ServerDownError)) throw e;
        console.error("→ No PPM is running; asked the service directly");
        s = { ...(await getConsoleHostStatus()), paths: readPathStats() };
      }
      console.log(opts.json ? JSON.stringify(s, null, 2) : formatConsoleHostStatus(s));
    });

  cmd
    .command("off")
    .description("Switch the service off now. Switching it back on needs an administrator")
    .action(async () => {
      try {
        await serverRequest("POST", "/console-host/off", {});
      } catch (e) {
        if (!(e instanceof ServerDownError)) {
          console.error(`Could not switch the service off: ${(e as Error).message}`);
          process.exitCode = 1;
          return;
        }
        console.error("→ No PPM is running; asked the service directly");
        const r = await turnConsoleHostOff();
        if (!r.ok) {
          console.error(`Could not switch the service off: ${r.error}`);
          process.exitCode = 1;
          return;
        }
      }
      console.log("The service is off. Remote Desktop uses the old path until an administrator switches it back on.");
    });
}
