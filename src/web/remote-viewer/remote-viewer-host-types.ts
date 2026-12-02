/**
 * What the viewer needs to know about the host it is showing, independent of how that is learnt.
 *
 * PPM's own viewer reads these from `GET /api/remote-desktop/capabilities`; the console host's
 * page gets them from the service's `session` message. Both feed the same toolbar and settings,
 * so the shapes live here, in the shared package, and the PPM side re-exports them.
 */

export interface RemoteDisplay {
  id: string;
  label: string;
  primary: boolean;
  width: number;
  height: number;
}

/** One of the host's own display modes. `id` is an XRandR XID as a string — a 64-bit value that
 *  has to survive JSON, so it is never a number. */
export interface HostMode {
  id: string;
  width: number;
  height: number;
  refresh: number;
  current: boolean;
  preferred: boolean;
}

/** A command the user can run to fix something on the host. Only PPM's own viewer offers these:
 *  it has a terminal to run them in. */
export interface HostFixCommand {
  label: string;
  /** Absent when there is nothing to run, only something to read. */
  command?: string;
}
