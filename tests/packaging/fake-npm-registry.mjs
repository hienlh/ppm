// A read-only npm registry on loopback for npm-install-runtime.sh: it serves the tarballs in one folder (the packages
// scripts/npm-packages.ts packed, and the pinned SDK packed from the checkout's node_modules), so `npm install -g
// <name>` resolves the main package, its platform package and its dependencies the way it does against the real
// registry, with no network. Anything it does not hold is a 404 (npm skips an optional dependency it cannot get).
//
//   bun tests/packaging/fake-npm-registry.mjs <tarball dir> <port> [--writable]
//
// `--writable` (npm-publish.sh's test) also takes `npm publish`: a PUT with a bearer token adds the version and moves
// the dist-tag it names, a version it already has is refused as the real registry refuses it (403), and every publish
// is logged as `published <name>@<version> <tag>` on stdout, in order.
import { createHash } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

const [dir, port, mode] = process.argv.slice(2);
const writable = mode === "--writable";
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
// FAKE_REGISTRY_DIST_TAGS names a JSON file `{ "<package>": { "<tag>": "<version>" } }` that replaces the tags of the
// packages it lists, as a release published with `--tag next` leaves `latest` on the previous stable.
if (process.env.FAKE_REGISTRY_DIST_TAGS) {
  for (const [name, tags] of Object.entries(JSON.parse(readFileSync(process.env.FAKE_REGISTRY_DIST_TAGS, "utf8")))) {
    if (packuments.has(name)) packuments.get(name)["dist-tags"] = tags;
  }
}

Bun.serve({
  hostname: "127.0.0.1",
  port: Number(port),
  async fetch(req) {
    const path = decodeURIComponent(new URL(req.url).pathname);
    if (req.method === "PUT" && writable) return publish(path.slice(1), req);
    if (tarballs.has(path)) return new Response(tarballs.get(path), { headers: { "content-type": "application/octet-stream" } });
    const doc = packuments.get(path.slice(1));
    if (doc) return Response.json(doc);
    return new Response(JSON.stringify({ error: "Not found" }), { status: 404, headers: { "content-type": "application/json" } });
  },
});
console.log(`fake registry on ${port}: ${[...packuments.keys()].join(", ")}`);

async function publish(name, req) {
  const refuse = (status, error) => Response.json({ error }, { status });
  if (!/^Bearer \S+$/.test(req.headers.get("authorization") ?? "")) return refuse(401, "no token");
  const body = await req.json();
  const [tag, version] = Object.entries(body["dist-tags"] ?? {})[0] ?? [];
  const manifest = body.versions?.[version];
  const [file, attachment] = Object.entries(body._attachments ?? {})[0] ?? [];
  if (body.name !== name || !manifest || !attachment) return refuse(400, "not a publish");
  const doc = packuments.get(name) ?? { name, versions: {}, "dist-tags": {} };
  if (doc.versions[version]) return refuse(403, `You cannot publish over the previously published versions: ${version}.`);
  const bytes = Buffer.from(attachment.data, "base64");
  const tarball = `/-/${file.replace(/^.*\//, "")}`;
  tarballs.set(tarball, bytes);
  doc.versions[version] = {
    ...manifest,
    dist: {
      ...manifest.dist,
      tarball: `http://127.0.0.1:${port}${tarball}`,
      integrity: `sha512-${createHash("sha512").update(bytes).digest("base64")}`,
    },
  };
  doc["dist-tags"][tag] = version;
  // The registry gives a package its `latest` on its first publish, whatever tag that publish named.
  doc["dist-tags"].latest ??= version;
  packuments.set(name, doc);
  console.log(`published ${name}@${version} ${tag}`);
  return Response.json({ ok: true }, { status: 201 });
}
