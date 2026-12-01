/**
 * Opens a client socket on a local pipe (a Windows named pipe, a Unix socket elsewhere) with
 * the error listener attached before the connect starts.
 *
 * `net.connect(...)` followed by `.on("error")` is not safe here: Bun 1.3 on Linux reports a
 * missing Unix socket (`ENOENT`) synchronously, inside the connect call, before any listener
 * exists, so the error escapes as an exception instead of reaching the handler. Bun 1.4 on
 * Windows reports the same case asynchronously, which is why it only showed off Windows.
 */
import net from "node:net";

export function connectLocalPipe(path: string, onError: (e: NodeJS.ErrnoException) => void): net.Socket {
  const sock = new net.Socket();
  // Always delivered on a later turn of the event loop, so the caller has the socket in hand
  // when it runs. Not a microtask: Bun 1.3 drains microtasks inside that same failing connect.
  sock.on("error", (e: NodeJS.ErrnoException) => setImmediate(() => onError(e)));
  try {
    sock.connect({ path });
  } catch (e) {
    setImmediate(() => onError(e as NodeJS.ErrnoException));
  }
  return sock;
}
