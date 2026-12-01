import { VERSION } from "../../version.ts";
import { getPpmDir } from "../../services/ppm-dir.ts";
import { recordRestartCaller } from "../../services/restart-news/restart-caller.ts";
import {
  checkForUpdate,
  applyUpgrade,
  signalSupervisorUpgrade,
} from "../../services/upgrade.service.ts";

export async function upgradeCmd(options: { check?: boolean }) {
  const update = await checkForUpdate();
  // Older mocks and callers may not carry the channel; stable is the default.
  const channel = update.channel ?? "stable";
  const upToDate = `  Already on the newest ${channel} version (v${VERSION})`;

  if (options.check) {
    if (update.available) {
      console.log(`  Update available on the ${channel} channel: v${update.current} → v${update.latest}`);
    } else {
      console.log(upToDate);
    }
    process.exit(0);
  }

  if (!update.available) {
    console.log(upToDate);
    process.exit(0);
  }

  console.log(`  Upgrading from v${update.current} to v${update.latest}...`);
  const result = await applyUpgrade();

  if (!result.success) {
    console.error(`  ✗  Upgrade failed: ${result.error}`);
    process.exit(1);
  }

  console.log(`  ✓  Upgraded to v${result.newVersion}`);

  // Only an upgrade that restarts PPM is recorded; `--check` and "already latest" stop above.
  const signal = signalSupervisorUpgrade(await recordRestartCaller(getPpmDir(), "upgrade"));
  if (signal.sent) {
    console.log("  Restarting PPM...");
  } else {
    console.log("  Restart PPM manually with `ppm restart`");
  }
}
