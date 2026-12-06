// A read-only npm registry on loopback for npm-install-runtime.sh: it serves the tarballs in one folder (the packages
// scripts/npm-packages.ts packed, and the pinned SDK packed from the checkout's node_modules), so `npm install -g
// <name>` resolves the main package, its platform package and its dependencies the way it does against the real
// registry, with no network. Anything it does not hold is a 404 (npm skips an optional dependency it cannot get).
//
//   bun tests/packaging/fake-npm-registry.mjs <tarball dir> <port>
import { createHash } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

const [dir, port] = process.argv.slice(2);
const packuments = new Map();
const tarballs = new Map();

for (const file of readdirSync(dir).filter((f) => f.endsWith(".tgz"))) {
  const bytes = readFileSync(join(dir, file));
  const manifest = JSON.parse(Bun.spawnSync(["tar", "-xzOf", join(dir, file), "package/package.json"]).stdout.toString());
  const tarball = `/-/${file}`;
  tarballs.set(tarball, bytes);
  const doc = packuments.get(manifest.name) ?? { name: manifest.name, versions: {}, "dist-tags": {} };
  doc.versions[manifest.version] = {
    ...manifest,
    dist: {
      tarball: `http://127.0.0.1:${port}${tarball}`,
      shasum: createHash("sha1").update(bytes).digest("hex"),
      integrity: `sha512-${createHash("sha512").update(bytes).digest("base64")}`,
    },
  };
  doc["dist-tags"].latest = manifest.version;
  packuments.set(manifest.name, doc);
}

Bun.serve({
  hostname: "127.0.0.1",
  port: Number(port),
  fetch(req) {
    const path = decodeURIComponent(new URL(req.url).pathname);
    if (tarballs.has(path)) return new Response(tarballs.get(path), { headers: { "content-type": "application/octet-stream" } });
    const doc = packuments.get(path.slice(1));
    if (doc) return Response.json(doc);
    return new Response(JSON.stringify({ error: "Not found" }), { status: 404, headers: { "content-type": "application/json" } });
  },
});
console.log(`fake registry on ${port}: ${[...packuments.keys()].join(", ")}`);
