import { readFileSync } from "node:fs";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { resolve } from "node:path";

/** Builds the old-path viewer test page into `PPM_LEGACY_PAGE_OUT`, served by `../server.ts`. */
const repo = resolve(__dirname, "../../../../..");
const version = (JSON.parse(readFileSync(resolve(repo, "package.json"), "utf8")) as { version: string }).version;

export default defineConfig({
  plugins: [react(), tailwindcss()],
  root: __dirname,
  base: "/",
  publicDir: false,
  define: { __PPM_WEB_VERSION__: JSON.stringify(version) },
  resolve: { alias: { "@": resolve(repo, "src/web") } },
  build: {
    outDir: resolve(process.env.PPM_LEGACY_PAGE_OUT ?? "/tmp/remote-desktop-legacy-page"),
    emptyOutDir: true,
    sourcemap: false,
    modulePreload: { polyfill: false },
  },
});
