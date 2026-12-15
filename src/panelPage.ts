import { ICON_DATA_URI_SVG } from "./icon.js";
import { PANEL_BODY_HTML } from "./panelPage/bodyHtml.js";
import { PANEL_SCRIPT_HANDLERS } from "./panelPage/scriptHandlers.js";
import { PANEL_SCRIPT_RENDER } from "./panelPage/scriptRender.js";
import { PANEL_SCRIPT_STATE } from "./panelPage/scriptState.js";
import { PANEL_STYLES } from "./panelPage/styles.js";

export const PANEL_PAGE = `<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<link rel="icon" type="image/svg+xml" href="${ICON_DATA_URI_SVG}" />
<title>nexus-mcp 本地面板</title>
${PANEL_STYLES}
${PANEL_BODY_HTML}
${PANEL_SCRIPT_STATE}
${PANEL_SCRIPT_RENDER}
${PANEL_SCRIPT_HANDLERS}
</body>
</html>
`;
