// For npm-upgrade-in-app.sh: an HTTPS proxy that answers the requests the server's update check makes, under a
// certificate the server is told to trust (CURL_CA_BUNDLE):
// - `GET https://registry.npmjs.org/-/package/@hienlh%2fppm/dist-tags`, with the JSON in the file DIST_TAGS_FILE (read
//   on every request, so a test can move a tag);
// - PPM 0.26's `GET /@hienlh%2fppm/latest` (0.26 has no channels), answered from the same file;
// - `GET https://registry.npmjs.org/@hienlh%2fppm/<version>` and `…/@hienlh%2fppm-<platform>/<version>`, a package's
//   metadata for one version, read from the fake registry at REGISTRY (a 404 for a version it does not hold), which
//   ops/upgrade_offer.rs checks before the version is offered: the main package names this machine's platform package,
//   and that package resolves.
// A CONNECT to any other host is refused and recorded. Every request line is appended to the file in ASKED_LOG.
//
//   bun npm-dist-tags-peer.mjs <proxy port> <tls port> <cert> <key>
import { appendFileSync, readFileSync } from "node:fs";
import net from "node:net";

const [proxyPort, tlsPort, cert, key] = process.argv.slice(2);
const log = (line) => appendFileSync(process.env.ASKED_LOG, `${line}\n`);

Bun.serve({
  hostname: "127.0.0.1",
  port: Number(tlsPort),
  tls: { cert: readFileSync(cert, "utf8"), key: readFileSync(key, "utf8") },
  async fetch(req) {
    const url = new URL(req.url);
    log(`GET ${url.pathname}`);
    // A percent-escape is case-insensitive, and curl sends `%2F`.
    const path = decodeURIComponent(url.pathname);
    if (path === "/-/package/@hienlh/ppm/dist-tags") return new Response(readFileSync(process.env.DIST_TAGS_FILE), { headers: { "content-type": "application/json" } });
    // PPM 0.26's update check, which has no channels: the `latest` manifest, of which it reads `version`.
    if (path === "/@hienlh/ppm/latest") {
      const { latest } = JSON.parse(readFileSync(process.env.DIST_TAGS_FILE, "utf8"));
      return Response.json({ name: "@hienlh/ppm", version: latest });
    }
    const [, name, version] = path.match(/^\/(@hienlh\/ppm(?:-[a-z0-9]+-[a-z0-9]+)?)\/([^/]+)$/) ?? [];
    // Without REGISTRY (ts-upgrade-container.sh: only TS asks, for tags) a version is not found.
    if (version && process.env.REGISTRY) {
      const doc = await fetch(`${process.env.REGISTRY}/${name.replace("/", "%2f")}`).then((r) => (r.ok ? r.json() : null));
      const meta = doc?.versions?.[version];
      if (meta) return Response.json(meta);
    }
    return new Response(JSON.stringify({ error: "Not found" }), { status: 404 });
  },
});

net.createServer((client) => {
  client.once("data", (head) => {
    const line = head.toString().split("\r\n")[0];
    log(line);
    if (!line.startsWith("CONNECT registry.npmjs.org:443 ")) return client.destroy();
    const upstream = net.connect(Number(tlsPort), "127.0.0.1", () => {
      client.write("HTTP/1.1 200 Connection Established\r\n\r\n");
      upstream.pipe(client);
      client.pipe(upstream);
    });
    upstream.on("error", () => client.destroy());
    client.on("error", () => upstream.destroy());
  });
}).listen(Number(proxyPort), "127.0.0.1");
console.log(`dist-tags peer: proxy ${proxyPort}, tls ${tlsPort}`);
