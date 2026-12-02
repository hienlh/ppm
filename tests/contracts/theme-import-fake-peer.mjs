// Synthetic HTTPS CONNECT proxy + TLS upstream for basic-settings-appearance URL/VSIX theme import tests.
import assert from "node:assert/strict";
import net from "node:net";
import http from "node:http";
import https from "node:https";
import { appendFileSync, readFileSync } from "node:fs";
import { deflateRawSync } from "node:zlib";

assert.equal(process.env.HOME, "/scratch/home");

const ALLOWED = new Set([
  "themes.example.test:443",
  "themes-cdn.example.test:443",
  "wrong-cert.example.test:443",
  "198.51.100.10:443",
  "198.51.100.20:443",
]);

const CRC_TABLE = new Uint32Array(256);
for (let i = 0; i < 256; i++) {
  let c = i;
  for (let k = 0; k < 8; k++) c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
  CRC_TABLE[i] = c >>> 0;
}
function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) c = CRC_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function buildZip(entries) {
  const locals = [];
  const centrals = [];
  let offset = 0;
  for (const { name, data, mode = 0o100644, deflate = true } of entries) {
    const nameBuf = Buffer.from(name, "utf8");
    const rawBuf = Buffer.isBuffer(data) ? data : Buffer.from(data, "utf8");
    const method = deflate ? 8 : 0;
    const compBuf = deflate ? deflateRawSync(rawBuf) : rawBuf;
    const crc = crc32(rawBuf);

    const local = Buffer.alloc(30 + nameBuf.length);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(20, 4);
    local.writeUInt16LE(0x0800, 6);
    local.writeUInt16LE(method, 8);
    local.writeUInt16LE(0, 10);
    local.writeUInt16LE(0, 12);
    local.writeUInt32LE(crc, 14);
    local.writeUInt32LE(compBuf.length, 18);
    local.writeUInt32LE(rawBuf.length, 22);
    local.writeUInt16LE(nameBuf.length, 26);
    local.writeUInt16LE(0, 28);
    nameBuf.copy(local, 30);
    locals.push(local, compBuf);

    const central = Buffer.alloc(46 + nameBuf.length);
    central.writeUInt32LE(0x02014b50, 0);
    central.writeUInt16LE(0x0314, 4);
    central.writeUInt16LE(20, 6);
    central.writeUInt16LE(0x0800, 8);
    central.writeUInt16LE(method, 10);
    central.writeUInt16LE(0, 12);
    central.writeUInt16LE(0, 14);
    central.writeUInt32LE(crc, 16);
    central.writeUInt32LE(compBuf.length, 20);
    central.writeUInt32LE(rawBuf.length, 24);
    central.writeUInt16LE(nameBuf.length, 28);
    central.writeUInt16LE(0, 30);
    central.writeUInt16LE(0, 32);
    central.writeUInt16LE(0, 34);
    central.writeUInt16LE(0, 36);
    central.writeUInt32LE(((mode << 16) >>> 0), 38);
    central.writeUInt32LE(offset, 42);
    nameBuf.copy(central, 46);
    centrals.push(central);

    offset += local.length + compBuf.length;
  }
  const cdSize = centrals.reduce((sum, b) => sum + b.length, 0);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(0, 4);
  eocd.writeUInt16LE(0, 6);
  eocd.writeUInt16LE(entries.length, 8);
  eocd.writeUInt16LE(entries.length, 10);
  eocd.writeUInt32LE(cdSize, 12);
  eocd.writeUInt32LE(offset, 16);
  eocd.writeUInt16LE(0, 20);
  return Buffer.concat([...locals, ...centrals, eocd]);
}

// Pre-build crafted VSIX and JSON payloads once at startup.
const MIDNIGHT_JSON = Buffer.from(
  JSON.stringify({
    name: "Midnight Remote",
    type: "dark",
    colors: { "editor.background": "#121318", focusBorder: "#4488ff" },
    tokenColors: [{ scope: "keyword", settings: { foreground: "#ff5577", fontStyle: "bold" } }],
  }),
  "utf8",
);

const BOM_JSON = Buffer.concat([
  Buffer.from([0xef, 0xbb, 0xbf]),
  Buffer.from(
    JSON.stringify({
      name: "Sunrise BOM",
      type: "light",
      colors: { "editor.background": "#f8f9fa", foreground: "#202124" },
    }),
    "utf8",
  ),
]);

const FINAL_JSON = Buffer.from(
  JSON.stringify({
    name: "CDN Final",
    type: "dark",
    colors: { "editor.background": "#20222a" },
  }),
  "utf8",
);

const BIG_JSON = Buffer.from(
  JSON.stringify({ name: "Too Big", type: "dark", pad: "x".repeat(5 * 1024 * 1024 + 64) }),
  "utf8",
);

const PACK_VSIX = buildZip([
  {
    name: "extension/package.json",
    data: JSON.stringify({
      contributes: {
        themes: [
          { label: "Ocean Dark", path: "./themes/ocean-dark.json" },
          { label: "Ocean Light", path: "themes\\ocean-light.json" },
          { label: "Broken Theme", path: "./themes/broken.json" },
          { label: "Escaped Theme", path: "../../escape.json" },
        ],
      },
    }),
  },
  {
    name: "extension/themes/ocean-dark.json",
    data: Buffer.concat([
      Buffer.from([0xef, 0xbb, 0xbf]),
      Buffer.from(JSON.stringify({ type: "dark", colors: { "editor.background": "#0b192c" } })),
    ]),
  },
  {
    name: "extension/themes/ocean-light.json",
    data: JSON.stringify({ type: "light", colors: { "editor.background": "#eef6ff" } }),
  },
  { name: "extension/themes/broken.json", data: "{not json" },
]);

const SINGLE_VSIX = buildZip([
  {
    name: "extension/package.json",
    data: JSON.stringify({
      contributes: { themes: [{ label: "Zip Auto", path: "./themes/auto.json" }] },
    }),
  },
  {
    name: "extension/themes/auto.json",
    data: JSON.stringify({ type: "dark", colors: { "editor.background": "#181825" } }),
  },
]);

const NO_PKG_VSIX = buildZip([{ name: "extension/readme.md", data: "hi" }]);

const NO_THEMES_VSIX = buildZip([
  { name: "extension/package.json", data: JSON.stringify({ contributes: { themes: [] } }) },
]);

const TRAVERSAL_VSIX = buildZip([
  { name: "extension/package.json", data: JSON.stringify({ contributes: { themes: [] } }) },
  { name: "../evil.json", data: "{}" },
]);

const FLOOD_VSIX = buildZip(
  Array.from({ length: 501 }, (_, i) => ({ name: `extension/f${i}.txt`, data: "x", deflate: false })),
);

const SIX_MB_SPACES = Buffer.alloc(6 * 1024 * 1024, 0x20);
const BOMB_DECLARED_VSIX = buildZip([
  {
    name: "extension/package.json",
    data: JSON.stringify({ contributes: { themes: [{ label: "A", path: "./a.json" }] } }),
  },
  ...Array.from({ length: 9 }, (_, i) => ({ name: `extension/pad${i}.txt`, data: SIX_MB_SPACES })),
]);

const OVERSIZED_PKG_VSIX = buildZip([
  {
    name: "extension/package.json",
    data: JSON.stringify({
      pad: "a".repeat(5 * 1024 * 1024 + 128),
      contributes: { themes: [{ label: "A", path: "./a.json" }] },
    }),
  },
  { name: "extension/a.json", data: JSON.stringify({ type: "dark" }) },
]);

const UNREADABLE_VSIX = buildZip([
  {
    name: "extension/package.json",
    data: JSON.stringify({ contributes: { themes: [{ label: "Bad", path: "./bad.json" }] } }),
  },
  { name: "extension/bad.json", data: "{broken" },
]);

const SYMLINK_VSIX = buildZip([
  {
    name: "extension/package.json",
    data: JSON.stringify({ contributes: { themes: [{ label: "Link", path: "./themes/link.json" }] } }),
  },
  { name: "extension/themes/link.json", data: "/etc/passwd", mode: 0o120777 },
]);

const ONE_MB_CHUNK = Buffer.alloc(1024 * 1024, 0x41);

const proxy = http.createServer();
proxy.on("connect", (req, socket, head) => {
  if (!ALLOWED.has(req.url)) {
    appendFileSync("/scratch/theme-peer-forbidden", `${req.url}\n`);
    socket.end("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    return;
  }
  appendFileSync("/scratch/theme-peer-connects.log", `${req.url}\n`);
  const upstream = net.connect(18483, "127.0.0.1", () => {
    socket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
    if (head.length) upstream.write(head);
    upstream.pipe(socket).pipe(upstream);
  });
  upstream.on("error", () => socket.destroy());
  socket.on("error", () => upstream.destroy());
});
proxy.listen(18484, "127.0.0.1");

function sendBuf(res, status, contentType, buf) {
  res.writeHead(status, {
    "Content-Type": contentType,
    "Content-Length": String(buf.length),
  });
  res.end(buf);
}

const tlsServer = https.createServer(
  {
    key: readFileSync("/scratch/theme-peer.key"),
    cert: readFileSync("/scratch/theme-peer.pem"),
  },
  (req, res) => {
    req.on("error", () => {});
    res.on("error", () => {});
    const pathname = (req.url || "/").split("?")[0];

    switch (pathname) {
      case "/health":
        return sendBuf(res, 200, "text/plain", Buffer.from("ok"));
      case "/midnight.json":
        return sendBuf(res, 200, "application/json", MIDNIGHT_JSON);
      case "/bom.json":
        return sendBuf(res, 200, "application/json; charset=utf-8", BOM_JSON);
      case "/final.json":
        return sendBuf(res, 200, "application/json", FINAL_JSON);
      case "/bad.json":
        return sendBuf(res, 200, "application/json", Buffer.from("{not json"));
      case "/big-json.json":
        return sendBuf(res, 200, "application/json", BIG_JSON);
      case "/redirect-1":
        res.writeHead(302, { Location: "/redirect-2", "Content-Length": "0" });
        return res.end();
      case "/redirect-2":
        res.writeHead(302, { Location: "/redirect-3", "Content-Length": "0" });
        return res.end();
      case "/redirect-3":
        res.writeHead(302, { Location: "https://themes-cdn.example.test/final.json", "Content-Length": "0" });
        return res.end();
      case "/redirect-too-many":
        res.writeHead(302, { Location: "/redirect-1", "Content-Length": "0" });
        return res.end();
      case "/redirect-no-loc":
        res.writeHead(302, { "Content-Length": "0" });
        return res.end();
      case "/redirect-http":
        res.writeHead(302, { Location: "http://themes.example.test/midnight.json", "Content-Length": "0" });
        return res.end();
      case "/redirect-loopback":
        res.writeHead(302, { Location: "https://127.0.0.1/midnight.json", "Content-Length": "0" });
        return res.end();
      case "/redirect-blocked-host":
        res.writeHead(302, { Location: "https://blocked-host.example.test/midnight.json", "Content-Length": "0" });
        return res.end();
      case "/redirect-to-vsix":
        res.writeHead(302, { Location: "https://themes-cdn.example.test/pack.vsix", "Content-Length": "0" });
        return res.end();
      case "/too-large.vsix": {
        res.writeHead(200, { "Content-Type": "application/octet-stream" });
        let sent = 0;
        let closed = false;
        res.on("close", () => { closed = true; });
        const pump = () => {
          while (!closed && sent < 21) {
            sent++;
            if (!res.write(ONE_MB_CHUNK)) {
              res.once("drain", pump);
              return;
            }
          }
          if (!closed) res.end();
        };
        pump();
        return;
      }
      case "/too-large-cl.vsix": {
        const total = 21 * 1024 * 1024;
        res.writeHead(200, {
          "Content-Type": "application/octet-stream",
          "Content-Length": String(total),
        });
        let sent = 0;
        let closed = false;
        res.on("close", () => { closed = true; });
        const pump = () => {
          while (!closed && sent < 21) {
            sent++;
            if (!res.write(ONE_MB_CHUNK)) {
              res.once("drain", pump);
              return;
            }
          }
          if (!closed) res.end();
        };
        pump();
        return;
      }
      case "/pack.vsix":
        return sendBuf(res, 200, "application/octet-stream", PACK_VSIX);
      case "/zip-by-ct":
        return sendBuf(res, 200, "application/zip", SINGLE_VSIX);
      case "/vspackage":
        return sendBuf(res, 200, "text/plain", SINGLE_VSIX);
      case "/no-pkg.vsix":
        return sendBuf(res, 200, "application/octet-stream", NO_PKG_VSIX);
      case "/no-themes.vsix":
        return sendBuf(res, 200, "application/octet-stream", NO_THEMES_VSIX);
      case "/traversal.vsix":
        return sendBuf(res, 200, "application/octet-stream", TRAVERSAL_VSIX);
      case "/flood.vsix":
        return sendBuf(res, 200, "application/octet-stream", FLOOD_VSIX);
      case "/bomb-declared.vsix":
        return sendBuf(res, 200, "application/octet-stream", BOMB_DECLARED_VSIX);
      case "/oversized-pkg.vsix":
        return sendBuf(res, 200, "application/octet-stream", OVERSIZED_PKG_VSIX);
      case "/unreadable.vsix":
        return sendBuf(res, 200, "application/octet-stream", UNREADABLE_VSIX);
      case "/not-a-zip.vsix":
        return sendBuf(res, 200, "application/octet-stream", Buffer.from("not a zip archive"));
      case "/symlink.vsix":
        return sendBuf(res, 200, "application/octet-stream", SYMLINK_VSIX);
      default:
        return sendBuf(res, 404, "text/plain", Buffer.from("not found"));
    }
  },
);
tlsServer.listen(18483, "127.0.0.1");
