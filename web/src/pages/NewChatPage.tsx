import { useEffect, useRef, useState } from "react";
import { apiGet } from "../lib/api";
import type {
  CredentialsPayload,
  NodeItem,
  StatusPayload,
  TargetItem,
} from "../lib/api";
import {
  IconCheck,
  IconChevronDown,
  IconCopy,
  IconExternalLink,
  IconFolderPlus,
} from "../components/Icons";
import {
  Badge,
  Button,
  CodeTag,
  Collapse,
  PageHead,
  StatusIndicator,
} from "../components/ui";
import { NewChatTargetSection } from "../features/workspace/NewChatTargetSection";
import {
  DEFAULT_MENTION,
  type LogicalSession,
  type SettingsSubTab,
} from "../features/workspace/workspaceTypes";
import {
  buildNewDefaultChatPrompt,
  buildNewProjectChatPrompt,
  formatPath,
  projectDisplayName,
} from "../features/workspace/workspaceUtils";

interface TaskPreset {
  id: string;
  label: string;
  template: string;
}

const TASK_PRESETS: readonly TaskPreset[] = [
  { id: "custom", label: "自由输入", template: "" },
  {
    id: "feature",
    label: "功能开发与改动",
    template: "先阅读相关模块现状并给出简明改动方案，确认边界后落盘实现并通过类型检查与测试。具体目标：",
  },
  {
    id: "debug",
    label: "排障与修复报错",
    template: "请定位根因、复现或核对日志与调用链，给出最小干净修复并跑通相关测试。问题现象：",
  },
  {
    id: "arch",
    label: "全仓架构梳理",
    template: "请只读扫描当前工作区目录结构、核心入口与模块依赖边界，输出清晰的架构脉络与关键风险点。",
  },
  {
    id: "refactor",
    label: "代码解耦与精修",
    template: "请在不改变对外契约的前提下，对目标模块做单一职责解耦与坏味道清理，并确保编译与测试零警告通过。目标范围：",
  },
];

const AI_PLATFORMS = [
  {
    id: "gemini",
    name: "复制并打开 Gemini",
    desc: "自动写入剪贴板，新标签页打开 Gemini Web",
    url: "https://gemini.google.com/app",
    dotColor: "var(--vgo-brand-gemini)",
    primary: true,
  },
  {
    id: "claude",
    name: "复制并打开 Claude",
    desc: "自动写入剪贴板，新标签页打开 Claude.ai",
    url: "https://claude.ai/new",
    dotColor: "var(--vgo-brand-claude)",
    primary: false,
  },
  {
    id: "chatgpt",
    name: "复制并打开 ChatGPT",
    desc: "自动写入剪贴板，新标签页打开 ChatGPT",
    url: "https://chatgpt.com/",
    dotColor: "var(--vgo-brand-chatgpt)",
    primary: false,
  },
] as const;

export interface NewChatPageProps {
  status: StatusPayload | null;
  targets: TargetItem[];
  selectedProject: TargetItem | null;
  defaultRoot: string;
  remoteNodes: NodeItem[];
  nodeMap: Map<string, NodeItem>;
  logicalSessions: LogicalSession[];
  onSelectTarget: (targetId: string | null) => void;
  onOpenCreateProject: () => void;
  onOpenSettingsTab: (tab: SettingsSubTab) => void;
  onCopyText: (text: string, successMessage: string) => Promise<boolean | void> | boolean | void;
}

export function NewChatPage({
  status,
  targets,
  selectedProject,
  defaultRoot,
  remoteNodes,
  nodeMap,
  logicalSessions,
  onSelectTarget,
  onOpenCreateProject,
  onOpenSettingsTab,
  onCopyText,
}: NewChatPageProps) {
  const [activePreset, setActivePreset] = useState<string>("custom");
  const [taskText, setTaskText] = useState("");
  const [showRawPrompt, setShowRawPrompt] = useState(false);
  const [copied, setCopied] = useState(false);
  const [creds, setCreds] = useState<CredentialsPayload | null>(null);
  const copyTimerRef = useRef<number | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);

  useEffect(() => {
    let alive = true;
    apiGet<CredentialsPayload>("/api/credentials")
      .then((res) => {
        if (alive) setCreds(res);
      })
      .catch(() => undefined);
    return () => {
      alive = false;
      if (copyTimerRef.current) window.clearTimeout(copyTimerRef.current);
    };
  }, []);

  useEffect(() => {
    setCopied(false);
  }, [selectedProject?.id]);

  const selectedRemoteNode =
    selectedProject && selectedProject.nodeId && selectedProject.nodeId !== "local"
      ? nodeMap.get(selectedProject.nodeId) ?? null
      : null;
  const selectedNodeOffline = Boolean(
    selectedProject &&
      selectedProject.nodeId &&
      selectedProject.nodeId !== "local" &&
      (!selectedRemoteNode || !selectedRemoteNode.online)
  );

  const basePrompt = selectedProject
    ? buildNewProjectChatPrompt(selectedProject)
    : buildNewDefaultChatPrompt();
  const fullPrompt = taskText.trim() ? `${basePrompt}${taskText.trim()}` : basePrompt;

  const currentDir = formatPath(selectedProject ? selectedProject.path : defaultRoot);
  const publicMcpUrl =
    creds?.publicUrl?.trim() ||
    status?.publicUrl?.trim() ||
    status?.tunnel?.publicUrl?.trim() ||
    "";
  const localMcpUrl = creds?.url?.trim() || `http://127.0.0.1:${status?.service.port ?? 8787}/mcp`;
  const svcLoading = status === null;
  const svcRunning = status?.service.state === "running";

  const triggerCopy = async (toastMsg = "已复制新对话启动指令") => {
    const res = await onCopyText(fullPrompt, toastMsg);
    if (res === false) return;
    setCopied(true);
    if (copyTimerRef.current) window.clearTimeout(copyTimerRef.current);
    copyTimerRef.current = window.setTimeout(() => setCopied(false), 1800);
  };

  const handleApplyPreset = (preset: TaskPreset) => {
    setActivePreset(preset.id);
    setTaskText(preset.template);
    setCopied(false);
    window.requestAnimationFrame(() => {
      const el = textareaRef.current;
      if (el) {
        el.focus();
        el.setSelectionRange(el.value.length, el.value.length);
      }
    });
  };

  return (
    <div className="st-page-container">
      <PageHead
        meta={
          <>
            <h2 className="st-page-head__title">新对话启动台</h2>
            <StatusIndicator
              tone={
                svcLoading
                  ? "neutral"
                  : !svcRunning
                    ? "error"
                    : publicMcpUrl
                      ? "success"
                      : "warning"
              }
              label={
                svcLoading
                  ? "检测服务状态中…"
                  : !svcRunning
                    ? "MCP 服务未运行"
                    : publicMcpUrl
                      ? "云端与本地链路已就绪"
                      : "仅本机直连（网页 AI 需配置公网入口）"
              }
            />
            {publicMcpUrl ? (
              <CodeTag
                title="点击复制公网 MCP 接入地址"
                onClick={() => void onCopyText(publicMcpUrl, "已复制公网 MCP 地址")}
              >
                {publicMcpUrl.replace(/^https?:\/\//, "")}
              </CodeTag>
            ) : (
              <button
                type="button"
                className="st-cell-link"
                onClick={() => onOpenSettingsTab("access")}
              >
                配置公网隧道 →
              </button>
            )}
          </>
        }
        actions={
          <Button onClick={onOpenCreateProject}>
            <IconFolderPlus size={15} />
            新建项目
          </Button>
        }
      />

      <div className="st-stage-body st-stage-in">
        <div className="nc-launchpad">
          <NewChatTargetSection
            targets={targets}
            selectedProject={selectedProject}
            defaultRoot={defaultRoot}
            remoteNodes={remoteNodes}
            nodeMap={nodeMap}
            logicalSessions={logicalSessions}
            onSelectTarget={onSelectTarget}
            onOpenSettingsTab={onOpenSettingsTab}
          />

          <section className="nc-section">
            <div className="nc-section__head">
              <div className="nc-section__title-group">
                <span className="nc-step-badge">2</span>
                <h3 className="nc-section__title">描述首条任务（可选）</h3>
                <span className="nc-section__sub">
                  工作区绑定指令已自动就绪，直接补充任务即可一并发送
                </span>
              </div>

              <div className="nc-presets" role="group" aria-label="任务场景模板">
                {TASK_PRESETS.map((p) => (
                  <button
                    key={p.id}
                    type="button"
                    aria-pressed={activePreset === p.id}
                    className={`nc-preset-pill ${activePreset === p.id ? "is-active" : ""}`}
                    onClick={() => handleApplyPreset(p)}
                  >
                    {p.label}
                  </button>
                ))}
              </div>
            </div>

            <div className="nc-composer-box">
              <div className="nc-composer-context">
                <div className="nc-composer-directive">
                  <span className="nc-mention-pill">{DEFAULT_MENTION}</span>
                  <span>
                    {selectedProject
                      ? `target_bind("${selectedProject.id}") → ${projectDisplayName(selectedProject)}`
                      : "默认工作区绑定"}
                  </span>
                  {selectedProject && selectedProject.nodeId && selectedProject.nodeId !== "local" && (
                    <Badge tone={selectedNodeOffline ? "warning" : "brand"}>
                      {selectedRemoteNode?.label || selectedProject.nodeId}
                    </Badge>
                  )}
                </div>

                <div className="nx-row" style={{ gap: 8 }}>
                  {currentDir && (
                    <CodeTag
                      title={`点击复制目录路径：${currentDir}`}
                      onClick={() => void onCopyText(currentDir, "已复制工作路径")}
                    >
                      {currentDir}
                    </CodeTag>
                  )}
                  <button
                    type="button"
                    aria-expanded={showRawPrompt}
                    className="st-cell-link"
                    onClick={() => setShowRawPrompt((v) => !v)}
                  >
                    {showRawPrompt ? "收起完整指令" : "预览完整指令"}
                    <IconChevronDown size={13} />
                  </button>
                </div>
              </div>

              <textarea
                ref={textareaRef}
                aria-label="首条任务描述"
                className="nc-composer-textarea"
                rows={3}
                value={taskText}
                onChange={(e) => {
                  setTaskText(e.target.value);
                  if (copied) setCopied(false);
                }}
                onKeyDown={(e) => {
                  if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                    e.preventDefault();
                    void triggerCopy();
                  }
                }}
                placeholder="在此输入你要交给 AI 的具体需求（留空则仅生成干净的工作区绑定握手指令）…"
              />

              <Collapse open={showRawPrompt}>
                <pre className="nc-raw-preview">{fullPrompt}</pre>
              </Collapse>

              <div className="nc-composer-foot">
                <span>支持 Ctrl + Enter 快捷复制完整绑定与任务指令</span>
                <div className="nx-row" style={{ gap: 8 }}>
                  {taskText && (
                    <Button
                      size="sm"
                      variant="ghost"
                      onClick={() => {
                        setTaskText("");
                        setActivePreset("custom");
                        setCopied(false);
                      }}
                    >
                      清空需求
                    </Button>
                  )}
                  <Button
                    size="sm"
                    variant="primary"
                    onClick={() => void triggerCopy()}
                  >
                    {copied ? <IconCheck size={15} /> : <IconCopy size={15} />}
                    {copied ? "已复制完整指令" : "复制启动指令"}
                  </Button>
                </div>
              </div>
            </div>
          </section>

          <section className="nc-section">
            <div className="nc-section__head">
              <div className="nc-section__title-group">
                <span className="nc-step-badge">3</span>
                <h3 className="nc-section__title">一键复制并打开 AI 平台</h3>
                <span className="nc-section__sub">
                  点击任一入口自动复制完整指令并打开对应对话页，粘贴发送即完成工作区绑定
                </span>
              </div>
              <CodeTag
                title="点击复制本机直连 MCP 地址（供 Claude Code / Gemini CLI / Cursor 使用）"
                onClick={() => void onCopyText(localMcpUrl, "已复制本机直连 MCP 地址")}
              >
                本地端点 {localMcpUrl.replace(/^https?:\/\//, "")}
              </CodeTag>
            </div>

            <div className="nc-launch-grid">
              {AI_PLATFORMS.map((plat) => (
                <button
                  key={plat.id}
                  type="button"
                  className={`nc-launch-btn ${plat.primary ? "nc-launch-btn--primary" : ""}`.trim()}
                  onClick={() => {
                    void triggerCopy(`已复制指令，正在打开 ${plat.id.toUpperCase()}…`);
                    window.open(plat.url, "_blank", "noopener,noreferrer");
                  }}
                >
                  <div className="nc-launch-btn__info">
                    <span className="nc-launch-btn__title">
                      <span
                        className="nc-brand-dot"
                        style={{ background: plat.dotColor }}
                      />
                      {plat.name}
                    </span>
                    <span className="nc-launch-btn__desc">{plat.desc}</span>
                  </div>
                  <IconExternalLink size={15} />
                </button>
              ))}
            </div>
          </section>
        </div>
      </div>
    </div>
  );
}
