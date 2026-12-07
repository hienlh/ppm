/**
 * A stand-in for PPM's old Remote Desktop host, for `remote-desktop-secure-screen-e2e.mjs`. It
 * speaks the real wire protocol (`POST /api/remote-desktop/session`, then `/ws/remote-desktop`
 * with `auth`, `config`, framed H.264 access units) and plays a fixed H.264 file instead of
 * capturing a screen, so the test never looks at or touches the machine it runs on.
 *
 * `POST /mock/secure?active=1` plays what the host now does when the PC shows a UAC prompt or the
 * lock screen: `secureScreen` on and no frames; `active=0` plays the screen closing: `secureScreen`
 * off, a fresh `config`, and frames again from a keyframe, with no reconnect.
 * `GET /mock/state` returns what the viewer sent (its `auth`, every later message type, and each
 * pointer press with where it landed).
 */
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { AccessUnitAssembler, type AccessUnit } from "../../../../src/services/remote-desktop/access-unit-assembler.ts";
import { NalSplitter, nalType, NAL_TYPE_SPS } from "../../../../src/services/remote-desktop/nal-splitter.ts";
import { avc1CodecString } from "../../../../src/services/remote-desktop/avc1-codec-string.ts";

const PORT = Number(process.env.PORT ?? 5490);
const PAGE_DIR = resolve(process.env.PAGE_DIR ?? "");
// The e2e passes a baseline stream it made with ffmpeg (`H264_FILE`), as the Console Host viewer e2e does.
const H264 = readFileSync(resolve(process.env.H264_FILE ?? resolve(import.meta.dir, "../../../fixtures/remote-desktop/x264enc-sliced-640x360.h264")));

const units: AccessUnit[] = new AccessUnitAssembler().push(new Uint8Array(H264));
let sps: Uint8Array | null = null;
for (const nal of new NalSplitter().push(new Uint8Array(H264))) if (nalType(nal) === NAL_TYPE_SPS) { sps = nal; break; }
const codec = sps ? avc1CodecString(sps) : null;
if (!codec || units.length === 0 || !units[0]!.isKey) throw new Error("fixture H.264 has no usable SPS or keyframe");

const ok = (data: unknown) => Response.json({ ok: true, data });
const CAPS = {
  displays: [{ id: "d1", label: "Display 1", primary: true, width: 640, height: 360 }],
  encoders: ["libx264"], ffmpegAvailable: true, videoAvailable: true, inputAvailable: true,
  authRequired: true, platform: "win32", platformSupported: true, requirements: [],
  videoReady: true, inputReady: true,
};

type Sock = Bun.ServerWebSocket<{ timer: ReturnType<typeof setInterval> | null; next: number }>;
const sockets = new Set<Sock>();
const state: { auth: Record<string, unknown> | null; messages: string[]; connections: number; pointers: Record<string, unknown>[] } = { auth: null, messages: [], connections: 0, pointers: [] };
let secure = false;

function sendConfig(ws: Sock) {
  ws.send(JSON.stringify({ type: "config", codec, preset: "balanced", encoder: "libx264" }));
}
function startFrames(ws: Sock) {
  stopFrames(ws);
  ws.data.next = 0;
  ws.data.timer = setInterval(() => {
    const au = units[ws.data.next % units.length]!;
    // Loop from the first unit, which is a keyframe; mark it so the decoder can restart there.
    const key = ws.data.next % units.length === 0;
    ws.data.next++;
    const frame = new Uint8Array(au.bytes.length + 1);
    frame[0] = key ? 1 : 0;
    frame.set(au.bytes, 1);
    ws.send(frame);
  }, 1000 / 30);
}
function stopFrames(ws: Sock) {
  if (ws.data.timer) clearInterval(ws.data.timer);
  ws.data.timer = null;
}

Bun.serve<{ timer: ReturnType<typeof setInterval> | null; next: number }, never>({
  port: PORT,
  hostname: "127.0.0.1",
  fetch(req, server) {
    const url = new URL(req.url);
    if (url.pathname === "/ws/remote-desktop") {
      return server.upgrade(req, { data: { timer: null, next: 0 } }) ? undefined : new Response("upgrade failed", { status: 400 });
    }
    if (url.pathname === "/api/remote-desktop/capabilities") return ok(CAPS);
    if (url.pathname === "/api/remote-desktop/session" && req.method === "POST") return ok({ nonce: "e2e-nonce", wsPath: "/ws/remote-desktop" });
    if (url.pathname.startsWith("/api/")) return ok({});
    if (url.pathname === "/mock/secure" && req.method === "POST") {
      secure = url.searchParams.get("active") === "1";
      for (const ws of sockets) {
        if (secure) { stopFrames(ws); ws.send(JSON.stringify({ type: "secureScreen", active: true })); }
        else { ws.send(JSON.stringify({ type: "secureScreen", active: false })); sendConfig(ws); startFrames(ws); }
      }
      return ok({ secure });
    }
    if (url.pathname === "/mock/state") return Response.json(state);
    const path = url.pathname === "/" ? "/index.html" : url.pathname;
    const file = Bun.file(join(PAGE_DIR, path));
    return file.size > 0 ? new Response(file) : new Response(Bun.file(join(PAGE_DIR, "index.html")));
  },
  websocket: {
    open(ws) { sockets.add(ws); state.connections++; },
    message(ws, raw) {
      let msg: Record<string, unknown>;
      try { msg = JSON.parse(String(raw)); } catch { return; }
      if (msg.type === "auth") {
        state.auth = msg;
        if (secure) { ws.send(JSON.stringify({ type: "secureScreen", active: true })); return; }
        sendConfig(ws);
        startFrames(ws);
        return;
      }
      if (msg.type !== "ping") state.messages.push(String(msg.type));
      // Where a press landed (fractions of the picture), for the Start-button check.
      if (msg.type === "pointer" && msg.down === true) state.pointers.push(msg);
    },
    close(ws) { stopFrames(ws); sockets.delete(ws); },
  },
});
console.log(`legacy remote desktop mock on ${PORT}`);
