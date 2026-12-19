// The two npm registry answers scripts/install.sh and scripts/install.ps1 read, on loopback, from a fixture:
//
//   bun tests/packaging/install-fake-registry.mjs <fixture.json> <port file>
//
// The fixture is { "tags": { "latest": "0.28.0", "next": "0.28.1-beta.1" },
//                  "versions": { "0.28.0": ["linux-x64", "darwin-arm64"], "0.27.4": [] } }:
// each version names the platform packages its manifest lists in `optionalDependencies` (a TS build lists none).
//   GET /-/package/@hienlh%2fppm/dist-tags   -> the tags, as the registry answers
//   GET /@hienlh%2fppm/<version>              -> that version's manifest, or 404
// Anything else is a 404. The server binds a free port and writes it to the port file once it listens.
import { readFileSync, writeFileSync } from "node:fs";

const [fixturePath, portFile] = process.argv.slice(2);
if (!fixturePath || !portFile) throw new Error("usage: install-fake-registry.mjs <fixture.json> <port file>");
const fixture = JSON.parse(readFileSync(fixturePath, "utf8"));

const server = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  fetch(req) {
    const path = decodeURIComponent(new URL(req.url).pathname);
    if (path === "/-/package/@hienlh/ppm/dist-tags") return Response.json(fixture.tags);
    const m = path.match(/^\/@hienlh\/ppm\/([^/]+)$/);
    const platforms = m && fixture.versions[m[1]];
    if (platforms) {
      const optionalDependencies = Object.fromEntries(platforms.map((p) => [`@hienlh/ppm-${p}`, m[1]]));
      return Response.json({
        name: "@hienlh/ppm",
        version: m[1],
        dependencies: { "@anthropic-ai/claude-agent-sdk": "0.3.322" },
        ...(platforms.length ? { optionalDependencies } : {}),
      });
    }
    return Response.json({ error: "Not found" }, { status: 404 });
  },
});
writeFileSync(portFile, String(server.port));
