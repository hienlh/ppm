#!/usr/bin/env bun
// Disposable fake MediaMTX relay for p10-remote-desktop contract tests.
// Reads the generated per-session YAML config, listens strictly on 127.0.0.1:<whepPort>
// and 127.0.0.1:<rtspPort>, and answers WHEP SDP offers deterministically.
import { readFileSync } from "node:fs";

const args = process.argv.slice(2);
if (args.includes("--version")) {
  console.log("v1.21.1-fake");
  process.exit(0);
}

const cfgPath = args[0];
if (!cfgPath) {
  console.error("missing config path");
  process.exit(1);
}

const yaml = readFileSync(cfgPath, "utf8");
const whepMatch = yaml.match(/webrtcAddress:\s*127\.0\.0\.1:(\d+)/);
const rtspMatch = yaml.match(/rtspAddress:\s*127\.0\.0\.1:(\d+)/);
const pathMatch = yaml.match(/^paths:\s*\n\s+([A-Za-z0-9_]+):/m);

if (!whepMatch || !rtspMatch || !pathMatch) {
  console.error("invalid generated mediamtx config");
  process.exit(1);
}

const whepPort = Number(whepMatch[1]);
const rtspPort = Number(rtspMatch[1]);
const streamPath = pathMatch[1];

// Dummy TCP listener on rtspPort so ffmpeg RTSP push does not error immediately.
const rtspServer = Bun.listen({
  hostname: "127.0.0.1",
  port: rtspPort,
  socket: {
    data() {},
  },
});

const whepServer = Bun.serve({
  hostname: "127.0.0.1",
  port: whepPort,
  async fetch(req) {
    const url = new URL(req.url);
    if (req.method === "POST" && url.pathname === `/${streamPath}/whep`) {
      const offer = await req.text();
      if (offer.includes("REJECT_ME")) {
        return new Response("bad sdp", { status: 500 });
      }
      const answer = [
        "v=0",
        "o=- 42 1 IN IP4 127.0.0.1",
        "s=fake-whep-answer",
        "t=0 0",
        "",
      ].join("\r\n");
      return new Response(answer, {
        status: 201,
        headers: {
          "Content-Type": "application/sdp",
          // Deliberately include a loopback Location header so tests prove PPM strips it!
          Location: `http://127.0.0.1:${whepPort}/${streamPath}/whep/secret-session-1`,
        },
      });
    }
    return new Response("Not Found", { status: 404 });
  },
});

const shutdown = () => {
  try { whepServer.stop(true); } catch {}
  try { rtspServer.stop(true); } catch {}
  process.exit(0);
};
process.on("SIGTERM", shutdown);
process.on("SIGINT", shutdown);
