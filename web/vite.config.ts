import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";
import { viteSingleFile } from "vite-plugin-singlefile";

const PANEL_TARGET = process.env.NEXUS_PANEL_TARGET ?? "http://127.0.0.1:8788";

export default defineConfig({
  plugins: [react(), viteSingleFile()],
  server: {
    port: 5173,
    strictPort: false,
    proxy: {
      "/api": {
        target: PANEL_TARGET,
        changeOrigin: true,
        configure(proxy) {
          proxy.on("proxyReq", (proxyReq) => {
            proxyReq.setHeader("origin", PANEL_TARGET);
          });
        },
      },
    },
  },
  build: {
    outDir: "dist",
    emptyOutDir: true,
    assetsInlineLimit: 100_000_000,
    cssCodeSplit: false,
    target: "es2022",
  },
});
