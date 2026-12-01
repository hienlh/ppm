/**
 * Where the relay viewer connects: `/ws/console-host-relay` on the PPM the page came from, with
 * PPM's token like every other PPM socket. The relay is only chosen on an HTTPS page, so in
 * practice this is `wss:`; there is no dev-port bypass because a dev page on plain HTTP never
 * gets this far (`choosePath` answers `blocked` for an insecure page).
 */
import { withWsAuth } from "@/lib/ws-auth";

export function consoleHostRelayUrl(loc: { protocol: string; host: string }): string {
  return `${loc.protocol === "https:" ? "wss:" : "ws:"}//${loc.host}${withWsAuth("/ws/console-host-relay")}`;
}
