import type { Command } from "commander";
import { getConsoleHostStatus, turnConsoleHostOff } from "../../services/console-host/console-host-status.ts";
import { readPathStats } from "../../services/console-host/console-host-path-stats.ts";
import type { ConsoleHostOverview } from "../../shared/console-host.ts";

/**
 * `ppm console-host`: the Remote Desktop service that also reaches the sign-in, lock and UAC
 * screens. These commands talk to the service's control pipe directly (it needs no PPM server)
 * and can only read its state or switch it off. Installing it, switching it back on and
 * removing it need an administrator, so they stay in the installer scripts.
 */

function serviceLine(s: ConsoleHostOverview): string {
  if (!s.supported) return "not available on this platform (the old Remote Desktop is used)";
  switch (s.service) {
    case "absent": return "not installed (the old Remote Desktop is used)";
    case "off": return "installed, switched off";
    case "on": return "running";
    default: return `not answering${s.error ? ` (${s.error})` : ""}`;
  }
}

export function formatConsoleHostStatus(s: ConsoleHostOverview): string {
  const lines = [`Service:        ${serviceLine(s)}`];
  if (s.coreVersion || s.uiVersion) lines.push(`Versions:       core ${s.coreVersion ?? "?"}, viewer ${s.uiVersion ?? "?"}`);
  if (s.relayEnabled !== undefined) lines.push(`Through PPM:    ${s.relayEnabled ? "allowed" : "switched off at install"}`);
  if (s.directOrigin) lines.push(`Tailscale page: ${s.directOrigin}`);
  if (s.lastSession) lines.push(`Last session:   ${s.lastSession.at} (${s.lastSession.path === "direct" ? "Tailscale" : "through PPM"})`);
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
      const s: ConsoleHostOverview = { ...(await getConsoleHostStatus()), paths: readPathStats() };
      console.log(opts.json ? JSON.stringify(s, null, 2) : formatConsoleHostStatus(s));
    });

  cmd
    .command("off")
    .description("Switch the service off now. Switching it back on needs an administrator")
    .action(async () => {
      const r = await turnConsoleHostOff();
      if (!r.ok) {
        console.error(`Could not switch the service off: ${r.error}`);
        process.exitCode = 1;
        return;
      }
      console.log("The service is off. Remote Desktop uses the old path until an administrator switches it back on.");
    });
}
