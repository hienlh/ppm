/**
 * Where the Console Host listens: the service's Windows named pipes, under
 * `ProtectedPrefix\Administrators` so only SYSTEM or an administrator can create them.
 *
 * `PPM_CONSOLE_HOST_TEST_PIPES` points both at a stand-in service instead (a path prefix: Unix
 * sockets on Linux/macOS, pipe names on Windows), which is how the unit, integration and e2e tests
 * run PPM's side without installing anything. It is honoured only in a test run — `NODE_ENV=test`
 * from source, never in a release binary — because the names it gives are not protected: on a real
 * machine another user could create them first and answer PPM's status and off in the service's
 * place. Whenever it is set, PPM says so in its log, used or ignored.
 */
import { CONSOLE_HOST_CONTROL_PIPE, CONSOLE_HOST_RELAY_PIPE } from "../../shared/console-host.ts";
import { isCompiledBinary } from "../autostart-generator.ts";
import { createLogger } from "../logger.ts";

const log = createLogger("console-host");

export interface ConsoleHostPipes {
  /** False where no service exists yet: everything falls back to the old Remote Desktop. */
  supported: boolean;
  relay: string;
  control: string;
}

/** A test run: started under `bun test` or a test fixture (`NODE_ENV=test`), from source. */
export function isConsoleHostTestRun(env: Record<string, string | undefined> = process.env, compiled = isCompiledBinary()): boolean {
  return env.NODE_ENV === "test" && !compiled;
}

let warned: "used" | "ignored" | null = null;

export function consoleHostPipes(
  env: Record<string, string | undefined> = process.env,
  platform = process.platform,
  testRun = isConsoleHostTestRun(env),
): ConsoleHostPipes {
  const prefix = env.PPM_CONSOLE_HOST_TEST_PIPES?.trim();
  if (prefix && testRun) {
    if (warned !== "used") { warned = "used"; log.warn("PPM_CONSOLE_HOST_TEST_PIPES is set: talking to a stand-in service, not the installed one (test run)"); }
    return { supported: true, relay: `${prefix}-relay`, control: `${prefix}-control` };
  }
  if (prefix && warned !== "ignored") {
    warned = "ignored";
    log.warn("PPM_CONSOLE_HOST_TEST_PIPES is set but ignored: it is only honoured in a test run");
  }
  return { supported: platform === "win32", relay: CONSOLE_HOST_RELAY_PIPE, control: CONSOLE_HOST_CONTROL_PIPE };
}
