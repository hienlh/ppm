import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { resolve } from "node:path";
export default defineConfig({
  root: resolve(import.meta.dirname), plugins: [react(), tailwindcss()],
  resolve: { alias: { "@": resolve(import.meta.dirname, "../../../../src/web") } },
  build: { outDir: resolve(import.meta.dirname, "../../../../dist/passkey-gate"), emptyOutDir: true },
});
