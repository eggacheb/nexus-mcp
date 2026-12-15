import type { LogLevel } from "../log.js";
import type { ShellKind } from "../shell.js";

export type { LogLevel } from "../log.js";
export { gitBashPath, type ConfiguredShellKind, type ShellKind } from "../shell.js";
export type TunnelMode = "none" | "quick" | "tailscale" | "named";
export type IngressMode = "google" | "any";
export type UpstreamTransport = "streamable-http" | "sse";

export interface CommandPolicyConfig {
  /** 白名单：通配模式（如 "git push *"），非空时启用白名单 */
  allow: string[];
  /** 黑名单：通配模式，命中即拒绝 */
  deny: string[];
  /** 白名单非空且命令未命中时的处理，默认 deny */
  onUnmatched: "deny" | "allow";
}

export interface TunnelConfig {
  /** cloudflared 可执行文件路径，默认 Program Files (x86) 下的安装位置 */
  cloudflaredPath?: string;
  /** 隧道配置（ingress）路径，默认 %USERPROFILE%\.cloudflared\config.yml */
  configPath?: string;
  /** 启动服务时自动拉起隧道，默认开启 */
  autoStart?: boolean;
  /** 进程异常退出后自动重启（守护），默认开启 */
  autoRestart?: boolean;
  /** cloudflared 本地 metrics 端口，默认 20241（cloudflared 自己的默认监听端口） */
  metricsPort?: number;
}

export interface UpstreamConfig {
  /** HTTP 上游 MCP 地址（仅允许 https:// 或本机回环 http://） */
  url: string;
  /** 是否启用，默认 true */
  enabled: boolean;
  /** 传输协议：streamable-http（默认）或 sse */
  transport: UpstreamTransport;
  /** 静态请求头（严禁透传下游 OAuth 令牌） */
  headers?: Record<string, string>;
  /** 单次调用超时（毫秒），省略时沿用 config.defaultTimeoutMs */
  timeoutMs?: number;
  /** 工具名前缀；省略时默认 upstreamId，显式 "" 表示免前缀 */
  prefix?: string;
  /** 运行边界提示（trim 后最长 200 字符），聚合暴露时附加到工具描述末尾 */
  descriptionHint?: string;
  /** 按上游原始工具名匹配的大小写敏感 * 通配白名单（省略或空数组不限制） */
  allow?: string[];
  /** 按上游原始工具名匹配的大小写敏感 * 通配黑名单（优先于 allow） */
  deny?: string[];
}

export interface TargetConfig {
  /** 目标唯一标识 */
  id: string;
  /** 节点标识，默认 "local" */
  nodeId: string;
  /** 目标根目录路径 */
  path: string;
  /** 可选展示标签 */
  label?: string;
}

export interface AllowedPathConfig {
  /** 规范化后的本地绝对路径 */
  path: string;
  /** 是否只读（默认 true；为 true 时仅允许 read / glob / grep，禁止 write / edit / bash / job_start） */
  readonly: boolean;
  /** 可选备注名称 */
  label?: string;
}

export interface AppConfig {
  /** 唯一允许访问的根目录，绝对路径 */
  root: string;
  /** stdio 给本机客户端，http 给云端 AI */
  transport: "stdio" | "http";
  port: number;
  /** 本地面板端口，默认 port + 1；面板与 MCP 分开监听，停服务时面板不掉线 */
  panelPort: number;
  /** http 模式的 Bearer token，空串表示不校验（仅限本机调试） */
  token: string;
  shell: ShellKind;
  /** 单个工具返回内容的上限，超出部分截断 */
  maxOutputBytes: number;
  /** 单条命令默认超时 */
  defaultTimeoutMs: number;
  /** 服务日志输出阈值，默认 info */
  logLevel: LogLevel;
  /** 入口门禁模式：google（默认，仅放行 Google 官方来源与本机直连）或 any */
  ingressMode: IngressMode;
  /** 命令闸门：白/黑名单与未命中策略，原样透传给执行器 */
  commandPolicy: CommandPolicyConfig;
  /** 隧道公网地址（命名隧道固定地址），配了面板才会去探测连通性 */
  tunnelUrl?: string;
  /** Tailscale Funnel 固定公网地址（与命名隧道 tunnelUrl 独立存储，切换不互相覆盖） */
  tailscaleUrl?: string;
  /** 激活的公网隧道渠道：单通道互斥；省略时有 tunnel 段推导为 named，否则 none */
  tunnelMode?: TunnelMode;
  /** 本机 cloudflared 命名隧道管理；配置了这个段面板才提供命名隧道启停 */
  tunnel?: TunnelConfig;
  /** HTTP 上游 MCP 映射（键为可读 upstreamId） */
  upstreams?: Record<string, UpstreamConfig>;
  /** 上游图片转内存型临时媒体链的容量上限（MiB） */
  upstreamMedia?: UpstreamMediaConfig;
  /** 已配置的多项目目标映射（键为 targetId） */
  targets?: Record<string, TargetConfig>;
  /** 附加外部授权目录白名单（免绑定按绝对路径直接访问，默认只读） */
  allowedPaths?: AllowedPathConfig[];
  /** 为 true 时未绑定目标的会话 fail-closed 报错，不回退到 root（默认 false） */
  requireTargetBinding?: boolean;
  /** 外部公网入口地址（原生适配 SSH 隧道 / 自建反代 / VPS 域名，规范化去掉末尾斜杠） */
  publicUrl?: string;
}

export interface UpstreamMediaConfig {
  /** 单张上游图片内存上限（MiB），范围 1..40，默认 20 */
  maxImageMb: number;
  /** 全部内存型临时媒体链总预算（MiB），范围 1..512 且 >= maxImageMb，默认 128 */
  maxTotalMb: number;
  /** 单次上游工具调用原始文本返回上限（KiB），范围 4..1024，默认 64 */
  maxTextKb?: number;
}

export interface ResolvedUpstreamMediaConfig {
  maxImageMb: number;
  maxTotalMb: number;
  maxTextKb: number;
}

export const DEFAULT_UPSTREAM_MEDIA: Readonly<ResolvedUpstreamMediaConfig> = {
  maxImageMb: 20,
  maxTotalMb: 128,
  maxTextKb: 64,
};

export function resolveUpstreamMedia(cfg?: UpstreamMediaConfig): ResolvedUpstreamMediaConfig {
  return {
    maxImageMb: cfg?.maxImageMb ?? DEFAULT_UPSTREAM_MEDIA.maxImageMb,
    maxTotalMb: cfg?.maxTotalMb ?? DEFAULT_UPSTREAM_MEDIA.maxTotalMb,
    maxTextKb: cfg?.maxTextKb ?? DEFAULT_UPSTREAM_MEDIA.maxTextKb,
  };
}
