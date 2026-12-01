import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { resolve } from "node:path";

/** Builds the relay-through-PPM test page into `PPM_RELAY_PAGE_OUT`, served by the fixture at `/relay/`. */
const repo = resolve(__dirname, "../../../..");

export default defineConfig({
  plugins: [react(), tailwindcss()],
  root: __dirname,
  base: "/relay/",
  publicDir: false,
  resolve: { alias: { "@": resolve(repo, "src/web") } },
  build: {
    outDir: resolve(process.env.PPM_RELAY_PAGE_OUT ?? "/tmp/relay-through-ppm"),
    emptyOutDir: true,
    sourcemap: false,
    modulePreload: { polyfill: false },
  },
});
