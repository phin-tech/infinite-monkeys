import { defineConfig } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";
import { viteSingleFile } from "vite-plugin-singlefile";

const apiTarget = "http://127.0.0.1:8088";

export default defineConfig({
  plugins: [svelte(), viteSingleFile()],
  build: {
    outDir: "dist",
    emptyOutDir: true,
    assetsInlineLimit: 100_000_000,
    cssCodeSplit: false,
  },
  server: {
    proxy: {
      "/me": apiTarget,
      "/login": apiTarget,
      "/logout": apiTarget,
      "/auth": apiTarget,
      "/healthz": apiTarget,
      "/projects": apiTarget,
      "/issues": apiTarget,
      "/runs": apiTarget,
      "/schedules": apiTarget,
      "/workflows": apiTarget,
      "/workflow-runs": apiTarget,
      "/webhooks": apiTarget,
      "/plugins": apiTarget,
      "/workers": apiTarget,
      "/agent-profiles": apiTarget,
      "/agent-types": apiTarget,
      "/mcp": apiTarget,
      "/acp": "http://127.0.0.1:8089",
    },
  },
});
