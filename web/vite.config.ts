import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";
import { viteSingleFile } from "vite-plugin-singlefile";

const PANEL_TARGET = process.env.NEXUS_PANEL_TARGET ?? "http://127.0.0.1:8788";

function readLocalPanelToken(): string {
  const fromEnv = process.env.NEXUS_PANEL_TOKEN?.trim();
  if (fromEnv) return fromEnv;

  const candidates: string[] = [];
  if (process.env.NEXUS_MCP_CONFIG?.trim()) {
    candidates.push(path.join(path.dirname(process.env.NEXUS_MCP_CONFIG.trim()), ".panel-token"));
  }
  if (process.platform === "win32" && process.env.LOCALAPPDATA) {
    candidates.push(path.join(process.env.LOCALAPPDATA, "Programs", "nexus-mcp", ".panel-token"));
  } else if (process.platform === "darwin") {
    candidates.push(
      path.join(os.homedir(), "Library", "Application Support", "nexus-mcp", ".panel-token"),
    );
  } else {
    candidates.push(path.join(os.homedir(), ".config", "nexus-mcp", ".panel-token"));
  }
  candidates.push(path.resolve(process.cwd(), "..", ".panel-token"));

  for (const file of candidates) {
    try {
      const tok = fs.readFileSync(file, "utf8").trim();
      if (tok && !/[\r\n]/.test(tok)) return tok;
    } catch {
      // ignore missing/unreadable candidate
    }
  }
  return "";
}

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
            const panelOrigin = PANEL_TARGET.replace(/\/+$/, "");
            proxyReq.setHeader("origin", panelOrigin);
            proxyReq.setHeader("referer", `${panelOrigin}/`);
            const panelToken = readLocalPanelToken();
            if (panelToken) {
              proxyReq.setHeader("x-nexus-panel-token", panelToken);
            }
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
