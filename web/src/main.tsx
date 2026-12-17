import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { initTheme } from "./design/theme";

import "./styles/vgo-tokens.css";
import "./styles/vgo-layout.css";
import "./styles/vgo-data.css";
import "./styles/vgo-controls.css";
import "./styles/vgo-overlays.css";

import "./styles/ws-shell.css";
import "./styles/ws-menus.css";
import "./styles/ws-inspector.css";
import "./styles/ws-tools-logs.css";
import "./styles/ws-compose.css";
import "./styles/ws-jobs.css";
import "./styles/ws-dir-browser.css";
import "./styles/ws-approvals.css";
import "./styles/ws-history.css";
import "./styles/ws-desktop.css";

import { App } from "./App";
import { AppErrorBoundary } from "./components/AppErrorBoundary";

try {
  initTheme();
} catch {
  // ignore theme bootstrap failure
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <AppErrorBoundary>
      <App />
    </AppErrorBoundary>
  </StrictMode>
);
