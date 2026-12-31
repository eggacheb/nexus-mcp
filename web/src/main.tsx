import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { initTheme } from "./design/theme";

import "./styles/nexus-tokens.css";
import "./styles/nexus-layout.css";
import "./styles/nexus-data.css";
import "./styles/nexus-controls.css";
import "./styles/nexus-overlays.css";

import "./styles/ws-shell.css";
import "./styles/ws-menus.css";
import "./styles/ws-inspector.css";
import "./styles/ws-tools-logs.css";
import "./styles/ws-compose.css";
import "./styles/ws-jobs.css";
import "./styles/ws-dir-browser.css";
import "./styles/ws-approvals.css";
import "./styles/ws-history.css";
import "./styles/ws-userscript.css";
import "./styles/ws-desktop.css";
import "./styles/ws-onboarding.css";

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
