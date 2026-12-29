// The smallest Vite config that draws a component on the app's own stylesheet (Tailwind included).
import { fileURLToPath } from "node:url";
import { dirname, resolve } from "node:path";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

const here = dirname(fileURLToPath(import.meta.url));
const repo = resolve(here, "../../../..");

export default {
  root: here,
  plugins: [react(), tailwindcss()],
  resolve: { alias: { "@": resolve(repo, "src/web") } },
  define: { __PPM_WEB_VERSION__: JSON.stringify("harness") },
  server: { host: "127.0.0.1", fs: { allow: [repo, resolve(repo, "node_modules")] } },
  logLevel: "warn",
};
