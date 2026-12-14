import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { initTheme } from "./design/theme";
import "./styles/vgo.css";
import "./styles/workspace.css";
import { App } from "./App";

initTheme();

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
