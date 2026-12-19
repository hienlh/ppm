// Synthetic HTTPS proxy + upstream peer for p10-upgrade and p15-cli-lifecycle (registry.npmjs.org; github.com for cloudflared).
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
  // Whether the platform packages of the versions the dist-tags name resolve on the registry (metadata only). ppm-rs
  // offers a version only when this machine's does (ops/upgrade_offer.rs), so it is true unless a case opens the window
  // where the main package is published and the platform packages not yet.
  platformPublished: true,
  // ppm-rs's release: its platform package at `releaseVersion` (npm, `<NPM_PACKAGE>-<platform>`).
  releasePresent: false,
  releaseBadIntegrity: false,
  releaseBadWalkDir: false,
  releaseEmptyWebDir: false,
  releaseVersion: "0.26.100",
  npmHits: 0,
  npmPackagesAsked: [],
  releaseMetaHits: 0,
  mainMetaHits: 0,
  releaseDownloadHits: 0,
  cloudflaredStatus: 404,
  cloudflaredHits: 0,
  cloudflaredPayload: "#!/bin/sh\necho fake-cloudflared-ok\n",
};

// A platform package's tarball, laid out as npm publishes it: everything under `package/`.
function buildFakeTarball(version, badWalkDir, emptyWebDir) {
  const root = "/scratch/fake-release-build";
  const dir = `${root}/package`;
  rmSync(root, { recursive: true, force: true });
  mkdirSync(`${dir}/web`, { recursive: true });
  writeFileSync(`${dir}/package.json`, JSON.stringify({ name: "fake-platform-package", version }));
  writeFileSync(`${dir}/ppm`, `#!/bin/sh\necho fake-upgraded-ppm-${version}\n`, { mode: 0o755 });
  if (badWalkDir) {
    mkdirSync(`${dir}/ppm-walk`, { recursive: true });
  } else {
    writeFileSync(`${dir}/ppm-walk`, `#!/bin/sh\necho fake-upgraded-walk-${version}\n`, { mode: 0o755 });
  }
  if (!emptyWebDir) {
    writeFileSync(`${dir}/web/index.html`, `<html>upgraded-${version}</html>`);
  }
  const tarPath = "/scratch/fake-release.tgz";
  execFileSync("tar", ["-czf", tarPath, "-C", root, "package"]);
  const bytes = readFileSync(tarPath);
  const integrity = `sha512-${createHash("sha512").update(bytes).digest("base64")}`;
  return { bytes, integrity };
}

let cachedArtifact = null;
function currentArtifact() {
  if (
    !cachedArtifact
    || cachedArtifact.version !== state.releaseVersion
    || cachedArtifact.badWalkDir !== state.releaseBadWalkDir
    || cachedArtifact.emptyWebDir !== state.releaseEmptyWebDir
  ) {
    cachedArtifact = {
      version: state.releaseVersion,
      badWalkDir: state.releaseBadWalkDir,
      emptyWebDir: state.releaseEmptyWebDir,
      ...buildFakeTarball(state.releaseVersion, state.releaseBadWalkDir, state.releaseEmptyWebDir),
    };
  }
  return cachedArtifact;
}

const PLATFORM_PACKAGE = /^\/(.+)-((?:linux|darwin|win32)-(?:x64|arm64))\/([^/]+)$/;
// The main package's metadata for one version (`<name>/<version>`): ppm-rs offers a version only when it names this
// machine's platform package at that version (ops/upgrade_offer.rs), so every version the dist-tags name lists all five.
const MAIN_PACKAGE = /^\/((?:@[^/]+\/)?[^/@-][^/]*)\/([0-9][^/]*)$/;
const PLATFORMS = ["linux-x64", "linux-arm64", "darwin-arm64", "darwin-x64", "win32-x64"];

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
      state.npmPackagesAsked.push("@hienlh/ppm");
      if (state.npmStatus !== 200 || !state.npmVersion) {
        return Response.json({ error: "unavailable" }, { status: state.npmStatus });
      }
      return Response.json({ version: state.npmVersion });
    }
    // The reference at 76b70b9d1 reads `@hienlh/ppm`'s dist-tags in one request; b22b8718 asks for /latest above.
    // ppm-rs reads its own package (`NPM_PACKAGE`), whatever it is called: every name answers with the same
    // dist-tags, and the names asked for are recorded so a suite can tell which package each side read.
    const distTags = url.pathname.match(/^\/-\/package\/(.+)\/dist-tags$/);
    if (distTags) {
      state.npmHits++;
      state.npmPackagesAsked.push(decodeURIComponent(distTags[1]));
      if (state.npmStatus !== 200 || !state.npmVersion) {
        return Response.json({ error: "unavailable" }, { status: state.npmStatus });
      }
      return Response.json({ latest: state.npmVersion, ...(state.npmNext ? { next: state.npmNext } : {}) });
    }
    // A platform package's metadata for one version (`<name>-<platform>/<version>`), naming its tarball.
    const meta = decodeURIComponent(url.pathname).match(PLATFORM_PACKAGE);
    if (meta && !meta[3].endsWith(".tgz")) {
      state.releaseMetaHits++;
      const [, base, platform, version] = meta;
      const released = state.releasePresent && version === state.releaseVersion;
      const advertised = state.platformPublished && state.npmStatus === 200
        && (version === state.npmVersion || version === state.npmNext);
      if (!released && !advertised) {
        return Response.json({ error: "Not found" }, { status: 404 });
      }
      const name = `${base}-${platform}`;
      const file = `${name.split("/").pop()}-${version}.tgz`;
      const [os, cpu] = platform.split("-");
      // An advertised version that is not the release carries no artifact: its tarball is a 404, as before.
      const integrity = !released
        ? `sha512-${Buffer.alloc(64).toString("base64")}`
        : state.releaseBadIntegrity ? `sha512-${Buffer.alloc(64).toString("base64")}` : currentArtifact().integrity;
      return Response.json({
        name,
        version,
        os: [os],
        cpu: [cpu],
        dist: { tarball: `https://registry.npmjs.org/${name}/-/${file}`, integrity },
      });
    }
    const main = decodeURIComponent(url.pathname).match(MAIN_PACKAGE);
    if (main) {
      state.mainMetaHits++;
      const [, name, version] = main;
      if (state.npmStatus !== 200 || (version !== state.npmVersion && version !== state.npmNext)) {
        return Response.json({ error: "Not found" }, { status: 404 });
      }
      return Response.json({
        name,
        version,
        optionalDependencies: Object.fromEntries(PLATFORMS.map((p) => [`${name}-${p}`, version])),
      });
    }
    if (url.pathname.includes("/-/") && url.pathname.endsWith(".tgz")) {
      state.releaseDownloadHits++;
      if (!state.releasePresent) return new Response("not found", { status: 404 });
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
