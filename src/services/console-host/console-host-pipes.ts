/**
 * Where the Console Host listens. In production these are the service's Windows named pipes.
 * `PPM_CONSOLE_HOST_TEST_PIPES` points both at a stand-in service instead (a path prefix:
 * Unix sockets on Linux/macOS, pipe names on Windows), which is how the e2e and the
 * integration tests run the whole PPM side without installing anything. It is read from the
 * environment PPM was started with, i.e. by the same user who could start any program.
 */
import { CONSOLE_HOST_CONTROL_PIPE, CONSOLE_HOST_RELAY_PIPE } from "../../shared/console-host.ts";

export interface ConsoleHostPipes {
  /** False where no service exists yet: everything falls back to the old Remote Desktop. */
  supported: boolean;
  relay: string;
  control: string;
}

export function consoleHostPipes(env: Record<string, string | undefined> = process.env, platform = process.platform): ConsoleHostPipes {
  const prefix = env.PPM_CONSOLE_HOST_TEST_PIPES?.trim();
  if (prefix) return { supported: true, relay: `${prefix}-relay`, control: `${prefix}-control` };
  return { supported: platform === "win32", relay: CONSOLE_HOST_RELAY_PIPE, control: CONSOLE_HOST_CONTROL_PIPE };
}
