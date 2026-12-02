import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

/**
 * The console host's own page (the viewer the service serves on `:8444`), built into
 * `native/ppm-console-host/ui/` for the service to install into a folder only an administrator
 * can write and to sign as one package.
 *
 * - **Flat files.** The signed package is a flat list, so nothing goes into a sub-folder.
 * - **Nothing inline, nothing remote.** The page's policy is `default-src 'self'`: no module
 *   preload polyfill (the one thing Vite inlines into HTML), no asset turned into a `data:` URL,
 *   no CDN.
 * - **`manifest.json`** lists every file with its size and SHA-256, plus the package version and
 *   the protocol version it speaks, so the service can refuse a package that does not match.
 */

/** `PPM_CONSOLE_HOST_UI_OUT` lets a test build elsewhere when the checkout is mounted read-only. */
const OUT_DIR = process.env.PPM_CONSOLE_HOST_UI_OUT
  ? resolve(process.env.PPM_CONSOLE_HOST_UI_OUT)
  : resolve(__dirname, "native/ppm-console-host/ui");
const PROTOCOL_VERSION = 1;

function consoleHostManifest(): Plugin {
  return {
    name: "console-host-manifest",
    apply: "build",
    closeBundle() {
      const files = readdirSync(OUT_DIR)
        .filter((name) => name !== "manifest.json")
        .sort()
        .map((name) => {
          const path = join(OUT_DIR, name);
          if (!statSync(path).isFile()) throw new Error(`the console host package must be flat, found folder ${name}`);
          const bytes = readFileSync(path);
          return { path: name, size: bytes.length, sha256: createHash("sha256").update(bytes).digest("hex") };
        });
      // The package's own version, not PPM's: it moves only when the content does, at release
      // (`scripts/console-host-ui-release.ts`), so the owner signs it only then. Same shape as the
      // signing script writes, so an unchanged build gives the manifest that was signed.
      const recordFile = resolve(__dirname, "native/ppm-console-host/ui-release.json");
      const recorded = existsSync(recordFile) ? (JSON.parse(readFileSync(recordFile, "utf-8")) as { version?: string }).version : undefined;
      files.sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0));
      const manifest = { name: "ppm-console-ui", version: recorded ?? "0.0.0", minProtocol: PROTOCOL_VERSION, files };
      writeFileSync(join(OUT_DIR, "manifest.json"), `${JSON.stringify(manifest, null, 2)}\n`);
    },
  };
}

export default defineConfig({
  plugins: [react(), tailwindcss(), consoleHostManifest()],
  root: "src/web/console-host-page",
  base: "./",
  publicDir: false,
  resolve: {
    alias: {
      "@": resolve(__dirname, "src/web"),
    },
  },
  build: {
    outDir: OUT_DIR,
    emptyOutDir: true,
    sourcemap: false,
    assetsDir: "",
    assetsInlineLimit: 0,
    modulePreload: { polyfill: false },
    rollupOptions: {
      input: resolve(__dirname, "src/web/console-host-page/index.html"),
      output: {
        entryFileNames: "viewer-[hash].js",
        chunkFileNames: "viewer-[hash].js",
        assetFileNames: "viewer-[hash][extname]",
      },
    },
  },
});
