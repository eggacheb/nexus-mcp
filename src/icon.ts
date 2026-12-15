import type { IncomingMessage, ServerResponse } from "node:http";

/**
 * Nexus MCP 内置品牌图标（极简终端提示符 `>_` 圆角徽章，SVG / PNG / ICO）。
 * 纯常量零磁盘依赖，单文件打包与本地/隧道模式均可直接返回。
 */
const SVG_NS = "http:" + "//www.w3.org/2000/svg";

export const ICON_SVG =
  `<svg xmlns="${SVG_NS}" viewBox="0 0 64 64" width="64" height="64">` +
  `<defs><linearGradient id="nxbg" x1="0" y1="0" x2="1" y2="1">` +
  `<stop offset="0%" stop-color="#5d71cf"/><stop offset="100%" stop-color="#4558b4"/>` +
  `</linearGradient></defs>` +
  `<rect width="64" height="64" rx="15" fill="url(#nxbg)"/>` +
  `<rect x="0.75" y="0.75" width="62.5" height="62.5" rx="14.25" fill="none" stroke="#ffffff" stroke-opacity="0.18" stroke-width="1.5"/>` +
  `<path d="M18.5 22 30.5 32 18.5 42" fill="none" stroke="#ffffff" stroke-width="5.6" stroke-linecap="round" stroke-linejoin="round"/>` +
  `<path d="M35 42H45.5" fill="none" stroke="#dce3ff" stroke-width="5.6" stroke-linecap="round"/>` +
  `</svg>`;

export const ICON_SVG_BASE64 = Buffer.from(ICON_SVG, "utf8").toString("base64");
export const ICON_DATA_URI_SVG = `data:image/svg+xml;base64,${ICON_SVG_BASE64}`;

/** 64x64 4x 超采样抗锯齿 PNG（与 ICON_SVG 同款极简 `>_` 徽章） */
const ICON_PNG_BASE64 =
  "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAYAAACqaXHeAAAIa0lEQVR42uVbSVNb2RlVe+m9l176t8QzNmBbgIRBE0hIAiExuLEZ7WXSDnibyVVJVqkk1QsMNALNEhISIITdnTRKp1Odruq2nVSaquBAf/nO1TyCnmUQ0qs69UqySvice79zv/t0j0x2xNVpCZ/TDEcu6sc2W00TW88GpqJ2y0w0NjgT3WXEAcs0sFWIqa34wNRmISY34/2TG4WYiMTNxTAejpsKsB43PUrA+Gh91/gwFDOMhew9o8FnKmugVWH2Xryjd5+TSb2UlvBH2tGNS8bxrZnBme2Y7cn2PhMlFoEMDzep9+MN6nkARNLQAaNAOA1tCiPrOdAAw6ECqIeDpB7KxxqpbMUQoG5rAvgMkycWgUyPQvt9LIh2ODCj6Pdeau1xfVQRedVQ5Lzh4Zaaie9YH28fsgj8H4uQ0rJOHf0hajcDQWo3BaktB2sJGNdInkYggb4A3RPwZ2Dw010BXwb6BO7ovRn0JtDa68mgB3BTSxbw+q7eTR1mL4sZIBbh0DAW3FFZ/Wp5n/v8scirhzcumCeiszziexjtbls4i3Ttkm/RAS6B5uS9zejh2RYg48PgHs+G2Xaj58KR5Psno8+Z/EHv2CYpB3jEzWePvIAWcPJnXdRl8fFsCB7oRgLP24zuCyWnfXLkD1Dbiv6zTx64nbwr+71CBM2Qf/aewXW+wPBQ85j2GPl6In87S4T7FhZhbG2va9CrbtY6MsYIt4fhoebrYdrnk7+tcQg065zEM4D0DwI77Ub3pfQ6j6UObi8Mr07J30qCpz8ZPg4cqmy+GZ4F52RocrDOY6k7i25fCflbmlXxWmX1Ue+DQEze57ooQ4eHJgfrfL2Tv6VOgIljFux3DnhaZWhv0eGhyWkE8kCzzsFdo5/UNu8zGXp7mF8td3jVJN+UvDN50o347DJsbNDbNwr5JvUKNalWeEn0YBbEZNjVYWPTSOQBZb+bekf9uxAgjs6vkcgLAcxCgHhSgEhDkb/JUAgBfHEZHmbkClD/5G+q7CyAiz1ACLCVJYA08nKjn1tofMZ/Jsjf7M4TQCcEkEZ+cHqDFhzf0vbn/xZ3vK518oUCjEYkkdeOhATx7Gv37z/Q9NMY/3vtkhcCmFiAkbQAYUk1/2TuJe2/O6T867vX/6W5X/+Fv9NXk+RvdC9TR74AUgzvydxOUQFw/bD3P/r9n79ib/DXHPmEAE4WwMsCTGULUJnb4ylufglkX+9YnCXXt1wqwZoif6MrIYAOAuA5vVYIIG2pg+mFt9/S4Y8/FhUB769H35BlKlwz5EsLIHGd142GxEi/K1EOKXOc/FmUy+H0yRcKMLL+3k0Oah01j9ovdcEcZ3/5OX+v51TJ3+j6jDqMLMBwlgDV6PDkfV6a+9UXgmipCwL97k9/Ez9enBb564x2oyNfgOq0t3f0Hpr8ZFtM+XLmuOj8J6mH/KdC/vr9lAAeFmAyT4Aq9fYwPZhfeXN8Tf0ToRMnnxJACwHwq6wmJUCVNzaa4TVa4pEuZ47RV2+pa9B3ouQLBeD1/EPt6lDrqPlS5ri/f0hTn2ydKPnr95eovS9PgA+1pT2uACdJ/poQYJW0QzkCVJ+8ZiggzO7IErB4T5T8tc4lahMCuIsIUCXyA5PrR5vg1msyjwdPnHyuABORjABVII/3J7jj2/3qP+WXQcc34hea0yCfEkADAXAGB8dSqkEeHR46vaMaod/+Mc4u7D418tc6F/MEGAp+cLdPtcI//8Ur/l7nqZK/CgEMK7kCvA/545jdl1wS4z/d5M6vuNu39jiFMDnocfD7edCt8t9koVgUqeSvKpMC2IoJUCH545odOr5iSx2IP5l7RZ/aX9Oi+20aC4CrOF4439Jv/vAPFt4niTwgFwK48gSokLzK6udl7F9Hm53NV3KdB/nYlwf016+pYrxwvuFadlZM/qpyIUuA8XAcZ+ykLHXTT7fLPhLLNbvi0x4jL4U88HL3kGyPIxWTzxEApy5x6FDK09vpp9GSD0UTZucq2+G1cE2/vwDhiskLAfR2UmcLIOXpbXeREsiYnfNY7e3juZeSS2CeS0DOPX2l5K8oyglQ4dNb83iI5le+ES0t7ujsKtnYtOgcQoRPl78vaXqFJviGTfBrJuCTRD4tgNWZJ4DER9ctOiePhFvcpe7qmrWrBUtdLlgs7Qp/LgHh/hLJX1G8oHsZAdYTAtTYc/v3aXKOIp8rwCMIEGgo8gkBljMC4Lh5I5G/DAF6l7mPYQEQNsgRoAHIX+5IzACV1bErQ9ICjVAjkb/cMc97ATt1DzpismTMJOEBDUIerxWmFbo/sGqXIWODmAmSFo1AHrjW+YK6LA6I8EyGgBEyNuKXmgYgD9xWL2IF2GcjbJUhXYWAETI2LQ1AHmjv4/q3OGK31IsXZYiWIV2FgBEyNvVM/ieMpu4FUg06DtuN9pmryvlErA7RMqSrEDBCxqZeyV9RzAvz67as7jRrFi+lEyPI1SFahnQVAkbNdUge97u9n3HtO/bk+mX1lY753CwhcnWIliFYhIBRs9ZZV+RbdUsgf9BhtM/e7FooniFErg7RMoiAgBEyNvUw7ZMjf6A0rTxvUi2Uzw4iV4doGdJVCBghYyNmwhl0exgeah7THiN/JPnUhVwdomVIV4mAkdUnYiZIWggRarjDQ5ODdR5LHdwehoeaLzntS13I1SFahnQVAkbI2CRjJiJsgPP2OHKuEHBlYHKJQ4g4hJQDo1P8Jp+DPof4lbYtH4YVAXk2eP+ewr00lsWuDnf09hhtdHhocrDOY6mD2xcYXoVCnEO6CgEjZGwQM0HSAmEDnLfHkfOebIyk4I3rsjGcgieuzcYQ4BbQZMMGuNJQp8Bb2GyoBBy72Nigt0d7iw4PTU56nS9z/R8y6sndTi5VOgAAAABJRU5ErkJggg==";

/** 含 32x32 与 64x64 PNG 帧的标准 ICO，供浏览器与云端连接器抓取 /favicon.ico */
const ICON_ICO_BASE64 =
  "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";

export const ICON_PNG = Buffer.from(ICON_PNG_BASE64, "base64");
export const ICON_ICO = Buffer.from(ICON_ICO_BASE64, "base64");

/**
 * MCP initialize serverInfo.icons（SEP-973）：PNG 与 SVG 双格式兜底。
 * src 一律用可公网访问的 HTTPS URL，不内嵌 data URI——
 * Gemini 连接器对 serverInfo 解析严格，内嵌 base64 会让整个连接被拒（2026-11-26 实测）。
 */
export function serverIcons(baseUrl: string): Array<{ src: string; mimeType: string; sizes: string[] }> {
  const base = baseUrl.replace(/\/+$/, "");
  return [
    { src: `${base}/icon.png`, mimeType: "image/png", sizes: ["64x64"] },
    { src: `${base}/favicon.svg`, mimeType: "image/svg+xml", sizes: ["any"] },
  ];
}

const ICON_ROUTES: Record<string, { contentType: string; body: Buffer }> = {
  "/favicon.ico": { contentType: "image/x-icon", body: ICON_ICO },
  "/favicon.svg": { contentType: "image/svg+xml; charset=utf-8", body: Buffer.from(ICON_SVG, "utf8") },
  "/icon.png": { contentType: "image/png", body: ICON_PNG },
  "/apple-touch-icon.png": { contentType: "image/png", body: ICON_PNG },
};

export function isIconPath(pathname: string): boolean {
  return Object.prototype.hasOwnProperty.call(ICON_ROUTES, pathname);
}

/**
 * 免鉴权响应常见图标路径（GET / HEAD），不刷服务日志。
 * 云端连接器（如 Gemini）常向根域名的 /favicon.ico 抓取图标。
 */
export function handleIconRequest(req: IncomingMessage, res: ServerResponse, pathname: string): boolean {
  const asset = ICON_ROUTES[pathname];
  if (!asset) return false;
  const method = req.method ?? "GET";
  if (method !== "GET" && method !== "HEAD") {
    res.writeHead(405, { Allow: "GET, HEAD" });
    res.end();
    return true;
  }
  res.writeHead(200, {
    "Content-Type": asset.contentType,
    "Content-Length": String(asset.body.byteLength),
    "Cache-Control": "public, max-age=86400",
  });
  res.end(method === "HEAD" ? undefined : asset.body);
  return true;
}
