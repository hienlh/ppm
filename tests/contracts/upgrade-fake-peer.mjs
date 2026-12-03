// Synthetic HTTPS proxy + upstream peer for p10-upgrade (registry.npmjs.org + github.com).
// Zero real network access; mutable state controlled over localhost:18455.
import assert from "node:assert/strict";
import net from "node:net";
import http from "node:http";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";

assert.equal(process.env.HOME, "/scratch/home");

const ALLOWED = new Set(["registry.npmjs.org:443", "github.com:443"]);

const state = {
  npmStatus: 503,
  npmVersion: null,
  npmNext: null,
  ghAssetPresent: false,
  ghBadChecksum: false,
  ghBadWalkDir: false,
  ghEmptyWebDir: false,
  ghPayloadVersion: "0.26.100",
  npmHits: 0,
  ghHeadHits: 0,
  ghDownloadHits: 0,
  cloudflaredStatus: 404,
  cloudflaredHits: 0,
  cloudflaredPayload: "#!/bin/sh\necho fake-cloudflared-ok\n",
};

function buildFakeTarball(version, badWalkDir, emptyWebDir) {
  const dir = "/scratch/fake-release-build";
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(`${dir}/web`, { recursive: true });
  writeFileSync(`${dir}/ppm`, `#!/bin/sh\necho fake-upgraded-ppm-${version}\n`, { mode: 0o755 });
  if (badWalkDir) {
    mkdirSync(`${dir}/ppm-walk`, { recursive: true });
  } else {
    writeFileSync(`${dir}/ppm-walk`, `#!/bin/sh\necho fake-upgraded-walk-${version}\n`, { mode: 0o755 });
  }
  if (!emptyWebDir) {
    writeFileSync(`${dir}/web/index.html`, `<html>upgraded-${version}</html>`);
  }
  const tarPath = "/scratch/fake-release.tar.gz";
  execFileSync("tar", ["-czf", tarPath, "-C", dir, "ppm", "ppm-walk", "web"]);
  const bytes = readFileSync(tarPath);
  const sha256 = createHash("sha256").update(bytes).digest("hex");
  return { bytes, sha256 };
}

let cachedArtifact = null;
function currentArtifact() {
  if (
    !cachedArtifact
    || cachedArtifact.version !== state.ghPayloadVersion
    || cachedArtifact.badWalkDir !== state.ghBadWalkDir
    || cachedArtifact.emptyWebDir !== state.ghEmptyWebDir
  ) {
    cachedArtifact = {
      version: state.ghPayloadVersion,
      badWalkDir: state.ghBadWalkDir,
      emptyWebDir: state.ghEmptyWebDir,
      ...buildFakeTarball(state.ghPayloadVersion, state.ghBadWalkDir, state.ghEmptyWebDir),
    };
  }
  return cachedArtifact;
}

const proxy = http.createServer();
proxy.on("connect", (req, socket, head) => {
  if (!ALLOWED.has(req.url)) {
    socket.destroy();
    return;
  }
  const upstream = net.connect(18453, "127.0.0.1", () => {
    socket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
    if (head.length) upstream.write(head);
    upstream.pipe(socket).pipe(upstream);
  });
  upstream.on("error", () => socket.destroy());
  socket.on("error", () => upstream.destroy());
});
proxy.listen(18454, "127.0.0.1");

Bun.serve({
  hostname: "127.0.0.1",
  port: 18453,
  tls: { key: Bun.file("/scratch/upgrade-peer.key"), cert: Bun.file("/scratch/upgrade-peer.pem") },
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/health") return new Response("ok");
    if (url.pathname === "/@hienlh/ppm/latest") {
      state.npmHits++;
      if (state.npmStatus !== 200 || !state.npmVersion) {
        return Response.json({ error: "unavailable" }, { status: state.npmStatus });
      }
      return Response.json({ version: state.npmVersion });
    }
    // The reference at 76b70b9d1 and ppm-rs read every dist-tag in one request; b22b8718 asks for /latest above.
    if (url.pathname === "/-/package/@hienlh/ppm/dist-tags") {
      state.npmHits++;
      if (state.npmStatus !== 200 || !state.npmVersion) {
        return Response.json({ error: "unavailable" }, { status: state.npmStatus });
      }
      return Response.json({ latest: state.npmVersion, ...(state.npmNext ? { next: state.npmNext } : {}) });
    }
    if (url.pathname.startsWith("/hienlh/ppm/releases/download/")) {
      if (url.pathname.endsWith("/SHA256SUMS")) {
        const art = currentArtifact();
        const hash = state.ghBadChecksum ? "0".repeat(64) : art.sha256;
        const arch = process.arch === "arm64" ? "arm64" : "x64";
        return new Response(`${hash}  ppm-linux-${arch}.tar.gz\n`, { status: 200 });
      }
      if (request.method === "HEAD") {
        state.ghHeadHits++;
        return new Response(null, { status: state.ghAssetPresent ? 200 : 404 });
      }
      state.ghDownloadHits++;
      if (!state.ghAssetPresent) return new Response("not found", { status: 404 });
      return new Response(currentArtifact().bytes, { status: 200 });
    }
    if (url.pathname.startsWith("/cloudflare/cloudflared/releases/latest/download/")) {
      state.cloudflaredHits++;
      if (state.cloudflaredStatus !== 200) {
        return new Response("cloudflared unavailable", { status: state.cloudflaredStatus });
      }
      return new Response(state.cloudflaredPayload, {
        status: 200,
        headers: { "Content-Length": String(Buffer.byteLength(state.cloudflaredPayload)) },
      });
    }
    return new Response("not found", { status: 404 });
  },
});

Bun.serve({
  hostname: "127.0.0.1",
  port: 18455,
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/state" && request.method === "GET") {
      return Response.json(state);
    }
    if (url.pathname === "/state" && request.method === "POST") {
      const patch = await request.json();
      Object.assign(state, patch);
      return Response.json(state);
    }
    if (url.pathname.startsWith("/cloudflare/cloudflared/releases/latest/download/")) {
      state.cloudflaredHits++;
      if (state.cloudflaredStatus !== 200) {
        return new Response("cloudflared unavailable", { status: state.cloudflaredStatus });
      }
      return new Response(state.cloudflaredPayload, {
        status: 200,
        headers: { "Content-Length": String(Buffer.byteLength(state.cloudflaredPayload)) },
      });
    }
    return new Response("not found", { status: 404 });
  },
});
