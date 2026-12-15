import type { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import type { AppConfig } from "./config.js";
import {
  TOOL_SUMMARY,
  createToolsRuntime,
  type RegisterToolsOptions,
} from "./tools/context.js";
import { registerGroup as registerFsTools } from "./tools/fsTools.js";
import { registerGroup as registerJobTargetTools } from "./tools/jobTargetTools.js";
import { registerGroup as registerShellSearchTools } from "./tools/shellSearchTools.js";

export { TOOL_SUMMARY, type RegisterToolsOptions };

export function registerTools(
  server: McpServer,
  config: AppConfig,
  options?: RegisterToolsOptions,
): void {
  const rt = createToolsRuntime(config, options);
  registerFsTools(server, rt);
  registerShellSearchTools(server, rt);
  registerJobTargetTools(server, rt);
}
