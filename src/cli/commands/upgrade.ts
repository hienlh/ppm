import { VERSION } from "../../version.ts";
import { getPpmDir } from "../../services/ppm-dir.ts";
import { recordRestartCaller } from "../../services/restart-news/restart-caller.ts";
import {
  checkForUpdate,
  applyUpgrade,
  getInstallMethod,
  signalSupervisorUpgrade,
} from "../../services/upgrade.service.ts";
import type { DevChannelEnv } from "../../services/dev-build/dev-build-install.ts";

export interface UpgradeOptions {
  check?: boolean;
  /** `--from-local <path>`: build that checkout and install it (the dev channel). */
  fromLocal?: string;
  /** `--rollback [version]`: back to the recorded release (true), or to the version named. */
  rollback?: string | boolean;
}

/** Ask the supervisor to restart into whatever is installed now, the way every upgrade does. */
async function restartIntoInstalled(reason?: string): Promise<void> {
  const signal = signalSupervisorUpgrade(await recordRestartCaller(getPpmDir(), "upgrade", reason));
  if (signal.sent) {
    console.log("  Restarting PPM...");
  } else {
    console.log("  Restart PPM manually with `ppm restart`");
  }
}

async function devChannelEnv(): Promise<DevChannelEnv> {
  const { bunGlobalPackageRoot } = await import("../../services/dev-build/dev-build-marker.ts");
  const { spawnRunner } = await import("../../services/dev-build/dev-build-install.ts");
  return {
    ppmDir: getPpmDir(),
    installRoot: bunGlobalPackageRoot(),
    bunPath: process.execPath,
    bunVersion: Bun.version,
    platform: process.platform,
    installMethod: getInstallMethod(),
    run: spawnRunner,
    say: (line) => console.log(line),
  };
}

async function devChannelCmd(options: UpgradeOptions): Promise<void> {
  const { installFromLocal, rollbackToRelease } = await import("../../services/dev-build/dev-build-install.ts");
  const { shortCommit } = await import("../../shared/dev-build.ts");
  const env = await devChannelEnv();

  if (options.fromLocal) {
    const r = await installFromLocal(options.fromLocal, env);
    if (!r.ok) {
      console.error(`  ✗  Dev build not installed: ${r.error}`);
      process.exit(1);
    }
    const { build, notes } = r.value;
    console.log(`  ✓  Installed dev build ${shortCommit(build)} (${build.branch}, on top of v${build.baseVersion})`);
    for (const note of notes) console.log(`     ${note}`);
    console.log("     Back to the release: ppm upgrade --rollback");
    await restartIntoInstalled(`dev build ${shortCommit(build)} from ${build.branch}`);
    return;
  }

  const r = await rollbackToRelease(typeof options.rollback === "string" ? options.rollback : undefined, env);
  if (!r.ok) {
    console.error(`  ✗  Rollback failed: ${r.error}`);
    process.exit(1);
  }
  console.log(`  ✓  Back on v${r.value.version}`);
  if (r.value.schemaNote) console.log(`     ${r.value.schemaNote}`);
  await restartIntoInstalled(`rollback from a dev build to v${r.value.version}`);
}

export async function upgradeCmd(options: UpgradeOptions) {
  if (options.fromLocal && options.rollback) {
    console.error("  ✗  --from-local and --rollback go one way each — pass one of them.");
    process.exit(1);
  }
  if (options.fromLocal || options.rollback) return devChannelCmd(options);

  const update = await checkForUpdate();
  // Older mocks and callers may not carry the channel; stable is the default.
  const channel = update.channel ?? "stable";
  // A newer version that this machine cannot install is not "up to date": say why it is not offered.
  const upToDate = update.notOffered
    ? `  v${update.notOffered.version} is out but not offered: ${update.notOffered.reason}. Staying on v${VERSION}.`
    : `  Already on the newest ${channel} version (v${VERSION})`;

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
  await restartIntoInstalled();
}
