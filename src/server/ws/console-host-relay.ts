/**
 * `/ws/console-host-relay`: a blind pipe between a browser and the Console Host service, for
 * devices that cannot reach the service's own HTTPS port over Tailscale.
 *
 * Everything that crosses here is a sealed channel the browser and the service set up between
 * themselves (passkey + ECDH, then AES-GCM). PPM holds no key and must not try to: it does not
 * decode, inspect or log what it carries — only sizes and counts. It is the transport, nothing
 * more, which is also why a compromised PPM gains nothing here that its token did not already
 * give it: it holds no passkey, and the service acts on a relay session with the signed-in user's
 * rights only (sign-in, lock and UAC screens and administrator windows need the direct path).
 *
 * Framing: each WebSocket message becomes one record on the pipe (4-byte big-endian length +
 * frame), and each record from the pipe becomes one binary WebSocket message. The protocol has
 * only binary, non-empty frames, so a text message or an empty one ends the relay: carrying
 * them would only hand the service something it is bound to refuse.
 *
 * One viewer at a time: a new connection takes the relay over from the previous one. Refusing
 * the newcomer instead would lock out a phone whose old socket a tunnel kept half-open after
 * the network dropped (a tunnel does not pass disconnects on), until the idle timeout.
 */
import net from "node:net";
import { configService } from "../../services/config.service.ts";
import { consoleHostPipes } from "../../services/console-host/console-host-pipes.ts";
import { connectLocalPipe } from "../../services/console-host/local-pipe-connect.ts";
import {
  encodeLengthPrefixedFrame,
  FrameTooLargeError,
  LengthPrefixedFrameDecoder,
} from "../../services/console-host/length-prefixed-frames.ts";
import { createLogger } from "../../services/logger.ts";
import { tokensEqual } from "../../services/token-equal.ts";
import { CONSOLE_HOST_RELAY_MAX_FRAME_BYTES, RELAY_CLOSE } from "../../shared/console-host.ts";

const log = createLogger("console-host-relay");

export interface ConsoleHostRelayOptions {
  /** Resolved at connect time so a test can point a long-lived relay at its own pipe. */
  pipePath: () => string;
  /**
   * How long to wait for the service to accept. Needed because, when every instance of a
   * Windows pipe is busy, Bun's connect waits 30 s before it fails.
   */
  connectTimeoutMs: number;
  maxFrameBytes: number;
  /** Bytes allowed to queue towards either side before the relay pushes back or gives up. */
  maxBufferedBytes: number;
}

export const DEFAULT_RELAY_OPTIONS: ConsoleHostRelayOptions = {
  pipePath: () => consoleHostPipes().relay,
  connectTimeoutMs: 3_000,
  maxFrameBytes: CONSOLE_HOST_RELAY_MAX_FRAME_BYTES,
  maxBufferedBytes: 8 * 1024 * 1024,
};

export interface RelayWs {
  data: { type: "console-host-relay"; relay?: RelayLink };
  send: (d: Uint8Array) => number;
  close: (code?: number, reason?: string) => void;
  getBufferedAmount: () => number;
}

interface RelayLink {
  ws: RelayWs;
  sock: net.Socket | null;
  connected: boolean;
  /** Frames the browser sent before the pipe was open (its first handshake message). */
  early: Uint8Array[];
  earlyBytes: number;
  decoder: LengthPrefixedFrameDecoder;
  paused: boolean;
  done: boolean;
  toService: number;
  toViewer: number;
  timer: ReturnType<typeof setTimeout> | null;
}

export function createConsoleHostRelay(opts: ConsoleHostRelayOptions = DEFAULT_RELAY_OPTIONS) {
  let active: RelayLink | null = null;

  /** Ends both sides once; the first reason given is the one the browser sees. */
  function finish(link: RelayLink, code: number, reason: string): void {
    if (link.done) return;
    link.done = true;
    if (link.timer) clearTimeout(link.timer);
    link.sock?.destroy();
    link.early = [];
    if (active === link) active = null;
    log.info(`closed (${reason}) after ${link.toService} B to the service, ${link.toViewer} B to the viewer`);
    try { link.ws.close(code, reason); } catch { /* already closing */ }
  }

  function sendToViewer(link: RelayLink, frame: Uint8Array): void {
    if (link.ws.send(frame) === 0) {
      finish(link, RELAY_CLOSE.serviceClosed, "viewer socket dropped a frame");
      return;
    }
    link.toViewer += frame.byteLength;
    // Stop reading the pipe while the browser is behind; `drain` picks it up again.
    if (!link.paused && link.ws.getBufferedAmount() > opts.maxBufferedBytes) {
      link.paused = true;
      link.sock?.pause();
    }
  }

  function connect(link: RelayLink): void {
    const sock = connectLocalPipe(opts.pipePath(), (e) => {
      if (link.connected) { finish(link, RELAY_CLOSE.serviceClosed, "the service pipe failed"); return; }
      if (e.code === "ENOENT") finish(link, RELAY_CLOSE.serviceUnavailable, "the service is not listening");
      else finish(link, RELAY_CLOSE.serviceBusy, "the service refused the connection");
    });
    link.sock = sock;
    link.timer = setTimeout(() => finish(link, RELAY_CLOSE.serviceBusy, "the service did not accept in time"), opts.connectTimeoutMs);
    sock.on("connect", () => {
      if (link.done) return;
      if (link.timer) { clearTimeout(link.timer); link.timer = null; }
      link.connected = true;
      for (const f of link.early) sock.write(f);
      link.early = [];
      link.earlyBytes = 0;
    });
    sock.on("data", (chunk: Buffer) => {
      if (link.done) return;
      let frames: Uint8Array[];
      try {
        frames = link.decoder.push(chunk);
      } catch (e) {
        if (e instanceof FrameTooLargeError) { finish(link, RELAY_CLOSE.tooLarge, "frame from the service is over the limit"); return; }
        throw e;
      }
      for (const f of frames) {
        if (f.byteLength === 0) { finish(link, RELAY_CLOSE.notAFrame, "empty record from the service"); return; }
        sendToViewer(link, f);
        if (link.done) return;
      }
      if (link.decoder.bufferedBytes > opts.maxFrameBytes + 4) finish(link, RELAY_CLOSE.tooLarge, "partial frame from the service is over the limit");
    });
    // After the error handler, which `connectLocalPipe` also defers: a failed connect emits
    // `error` then `close`, and the error is the one that says why.
    sock.on("close", () => setImmediate(() => finish(link, RELAY_CLOSE.serviceClosed, "the service closed the pipe")));
  }

  return {
    open(ws: RelayWs): void {
      const link: RelayLink = {
        ws, sock: null, connected: false, early: [], earlyBytes: 0,
        decoder: new LengthPrefixedFrameDecoder(opts.maxFrameBytes),
        paused: false, done: false, toService: 0, toViewer: 0, timer: null,
      };
      ws.data.relay = link;
      if (active) finish(active, RELAY_CLOSE.replaced, "another viewer opened the relay");
      active = link;
      log.info("opened");
      connect(link);
    },

    message(ws: RelayWs, msg: string | Uint8Array): void {
      const link = ws.data.relay;
      if (!link || link.done) return;
      if (typeof msg === "string") { finish(link, RELAY_CLOSE.notAFrame, "text message from the viewer"); return; }
      const bytes = msg;
      if (bytes.byteLength === 0) { finish(link, RELAY_CLOSE.notAFrame, "empty message from the viewer"); return; }
      if (bytes.byteLength > opts.maxFrameBytes) { finish(link, RELAY_CLOSE.tooLarge, "frame from the viewer is over the limit"); return; }
      const frame = encodeLengthPrefixedFrame(bytes);
      link.toService += bytes.byteLength;
      if (!link.connected) {
        link.earlyBytes += frame.byteLength;
        if (link.earlyBytes > opts.maxBufferedBytes) { finish(link, RELAY_CLOSE.tooLarge, "too much sent before the service answered"); return; }
        link.early.push(frame);
        return;
      }
      link.sock!.write(frame);
      // Input from a viewer is small; a backlog this big means the service stopped reading.
      if (link.sock!.writableLength > opts.maxBufferedBytes) finish(link, RELAY_CLOSE.tooLarge, "the service is not reading");
    },

    drain(ws: RelayWs): void {
      const link = ws.data.relay;
      if (!link || link.done || !link.paused) return;
      if (ws.getBufferedAmount() <= opts.maxBufferedBytes / 2) {
        link.paused = false;
        link.sock?.resume();
      }
    },

    close(ws: RelayWs): void {
      const link = ws.data.relay;
      if (link) finish(link, 1000, "viewer closed");
    },

    /** For tests: whether a relay is currently held. */
    hasActive: (): boolean => active !== null,
  };
}

export const consoleHostRelayWebSocket = createConsoleHostRelay();

/**
 * Upgrade check, independent of the general `/ws/` token check: that one lets everything
 * through when PPM authentication is off, and a channel that reaches the desktop service must
 * never inherit that. Returns the refusal, or null to upgrade.
 */
export function relayUpgradeRefusal(
  url: URL,
  auth: { enabled: boolean; token: string },
  supported: boolean,
): Response | null {
  if (!supported) return new Response("Not Found", { status: 404 });
  if (!auth.enabled) {
    return new Response("Forbidden: the Console Host relay requires PPM authentication to be enabled", { status: 403 });
  }
  if (!tokensEqual(url.searchParams.get("token"), auth.token)) return new Response("Unauthorized", { status: 401 });
  return null;
}

export function consoleHostRelayUpgradeRefusal(url: URL): Response | null {
  return relayUpgradeRefusal(url, configService.get("auth"), consoleHostPipes().supported);
}
