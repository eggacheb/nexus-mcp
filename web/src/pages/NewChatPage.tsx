import { useEffect, useRef, useState } from "react";
import { apiGet } from "../lib/api";
import { openExternalUrl } from "../lib/tauriDesktop";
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
} from "../components/Icons";
import {
  Button,
  CodeTag,
  Collapse,
  PageHead,
  StatusIndicator,
  TextInput,
  useToast,
} from "../components/ui";
import {
  DEFAULT_CONNECTOR_MENTION,
  loadConnectorMention,
  saveConnectorMention,
} from "../lib/connectorMention.mjs";
import { WorkspaceTargetPicker } from "../features/workspace/WorkspaceTargetPicker";
import {
  DEFAULT_WORKSPACE_ID,
  type SettingsSubTab,
} from "../features/workspace/workspaceTypes";
import {
  buildNewDefaultChatPrompt,
  buildNewProjectChatPrompt,
  formatPath,
  projectDisplayName,
  writeClipboardText,
} from "../features/workspace/workspaceUtils";

interface TaskPreset {
  id: string;
  label: string;
  template: string;
}

const TASK_PRESETS: readonly TaskPreset[] = [
  {
    id: "feature",
    label: "功能开发",
    template: "先阅读相关模块现状并给出简明方案，确认边界后实现并通过编译与测试。具体目标：",
  },
  {
    id: "debug",
    label: "排障修复",
    template: "请定位根因、核对日志与调用链，给出最小干净修复并验证测试通过。问题现象：",
  },
  {
    id: "arch",
    label: "架构梳理",
    template: "请只读扫描当前工作区目录结构、核心入口与模块边界，输出清晰的架构脉络与关键风险点。",
  },
  {
    id: "refactor",
    label: "解耦精修",
    template: "请在不改变对外契约的前提下对目标模块做单一职责解耦，并确保零警告通过测试。目标范围：",
  },
];

const HTTPS_PROTO = "https:" + "//";
const HTTP_PROTO = "http:" + "//";

const AI_PLATFORMS = [
  {
    id: "gemini",
    name: "Gemini",
    url: `${HTTPS_PROTO}gemini.google.com/app`,
    dotColor: "var(--nx-brand-gemini)",
  },
  {
    id: "claude",
    name: "Claude",
    url: `${HTTPS_PROTO}claude.ai/new`,
    dotColor: "var(--nx-brand-claude)",
  },
  {
    id: "chatgpt",
    name: "ChatGPT",
    url: `${HTTPS_PROTO}chatgpt.com/`,
    dotColor: "var(--nx-brand-chatgpt)",
  },
] as const;

export interface NewChatPageProps {
  status: StatusPayload | null;
  targets: TargetItem[];
  composeTargetId: string | null;
  selectedProject: TargetItem | null;
  defaultRoot: string;
  nodeMap: Map<string, NodeItem>;
  onSelectTarget: (targetId: string | null) => void;
  onOpenCreateProject: () => void;
  onOpenSettingsTab: (tab: SettingsSubTab) => void;
  onCopyText: (text: string, successMessage: string) => Promise<boolean | void> | boolean | void;
}

export function NewChatPage({
  status,
  targets,
  composeTargetId,
  selectedProject,
  defaultRoot,
  nodeMap,
  onSelectTarget,
  onOpenCreateProject,
  onOpenSettingsTab,
  onCopyText,
}: NewChatPageProps) {
  const [activePreset, setActivePreset] = useState<string | null>(null);
  const [taskText, setTaskText] = useState("");
  const [connectorMentionInput, setConnectorMentionInput] = useState<string>(() => {
    const saved = loadConnectorMention();
    return saved === DEFAULT_CONNECTOR_MENTION ? "" : saved;
  });
  const [showRawPrompt, setShowRawPrompt] = useState(false);
  const [copied, setCopied] = useState(false);
  const [creds, setCreds] = useState<CredentialsPayload | null>(null);
  const toast = useToast();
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
  }, [selectedProject?.id, composeTargetId]);

  const basePrompt = selectedProject
    ? buildNewProjectChatPrompt(selectedProject, connectorMentionInput)
    : buildNewDefaultChatPrompt(connectorMentionInput);
  const fullPrompt = taskText.trim() ? `${basePrompt}${taskText.trim()}` : basePrompt;

  const currentDir = formatPath(selectedProject ? selectedProject.path : defaultRoot);
  const publicMcpUrl =
    creds?.publicUrl?.trim() ||
    status?.publicUrl?.trim() ||
    status?.tunnel?.publicUrl?.trim() ||
    "";
  const localMcpUrl =
    creds?.url?.trim() || `${HTTP_PROTO}127.0.0.1:${status?.service?.port ?? 8787}/mcp`;
  const svcLoading = status === null;
  const svcRunning = status?.service?.state === "running";

  const pageTitle = selectedProject
    ? `新建会话 · ${projectDisplayName(selectedProject)}`
    : composeTargetId === DEFAULT_WORKSPACE_ID
      ? "新建会话 · 默认工作区"
      : "新建会话";

  const triggerCopy = async (toastMsg = "已复制对话启动指令") => {
    const res = await onCopyText(fullPrompt, toastMsg);
    if (res === false) return;
    setCopied(true);
    if (copyTimerRef.current) window.clearTimeout(copyTimerRef.current);
    copyTimerRef.current = window.setTimeout(() => setCopied(false), 1800);
  };

  const handleTogglePreset = (preset: TaskPreset) => {
    if (activePreset === preset.id) {
      setActivePreset(null);
      if (taskText === preset.template) setTaskText("");
      setCopied(false);
      return;
    }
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

  const stripProtocol = (u: string) => u.replace(/^[a-z]+:\/\//i, "");

  return (
    <div className="st-page-container">
      <PageHead
        meta={
          <>
            <h2 className="st-page-head__title">{pageTitle}</h2>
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
                  ? "检测服务中…"
                  : !svcRunning
                    ? "服务未运行"
                    : publicMcpUrl
                      ? "公网与本地就绪"
                      : "仅本机直连"
              }
            />
          </>
        }
        actions={
          publicMcpUrl ? (
            <CodeTag
              title="点击复制公网 MCP 接入地址"
              onClick={() => void onCopyText(publicMcpUrl, "已复制公网 MCP 地址")}
            >
              {stripProtocol(publicMcpUrl)}
            </CodeTag>
          ) : (
            <div className="nx-row" style={{ gap: 10 }}>
              <CodeTag
                title="点击复制本机直连 MCP 地址"
                onClick={() => void onCopyText(localMcpUrl, "已复制本机直连 MCP 地址")}
              >
                {stripProtocol(localMcpUrl)}
              </CodeTag>
              <button
                type="button"
                className="st-cell-link"
                onClick={() => onOpenSettingsTab("access")}
              >
                配置公网入口 →
              </button>
            </div>
          )
        }
      />

      <div className="st-stage-body st-stage-in">
        <div className="nc-stage">
          <div className="nc-card">
            <div className="nc-card__top">
              <div className="nc-card__target">
                <WorkspaceTargetPicker
                  targets={targets}
                  selectedProject={selectedProject}
                  defaultRoot={defaultRoot}
                  nodeMap={nodeMap}
                  onSelectTarget={(tid) => onSelectTarget(tid)}
                  onOpenCreateProject={onOpenCreateProject}
                />
                {currentDir && (
                  <CodeTag
                    title={`点击复制工作区目录：${currentDir}`}
                    onClick={() => void onCopyText(currentDir, "已复制工作路径")}
                  >
                    {currentDir}
                  </CodeTag>
                )}
              </div>

              <button
                type="button"
                aria-expanded={showRawPrompt}
                className={`nc-preview-toggle ${showRawPrompt ? "is-open" : ""}`.trim()}
                onClick={() => setShowRawPrompt((v) => !v)}
              >
                <span>{showRawPrompt ? "收起指令" : "预览指令"}</span>
                <IconChevronDown size={13} />
              </button>
            </div>

            <div
              className="nx-row"
              style={{
                padding: "8px 14px",
                borderBottom: "1px solid var(--nx-border)",
                gap: 8,
                alignItems: "center",
              }}
            >
              <span className="nx-muted" style={{ fontSize: 12, whiteSpace: "nowrap" }}>
                连接器名称
              </span>
              <div style={{ flex: 1, maxWidth: 280 }}>
                <TextInput
                  size="sm"
                  value={connectorMentionInput}
                  onChange={(val) => {
                    setConnectorMentionInput(val);
                    saveConnectorMention(undefined, val);
                    if (copied) setCopied(false);
                  }}
                  placeholder={`默认 ${DEFAULT_CONNECTOR_MENTION}（清空回退默认）`}
                />
              </div>
            </div>

            <textarea
              ref={textareaRef}
              aria-label="任务描述"
              className="nc-textarea"
              rows={4}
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
              placeholder="输入要交给 AI 的具体需求（留空则直接复制干净的工作区握手指令，Ctrl + Enter 快捷复制）…"
            />

            <div className="nc-presets-bar">
              <div className="nc-presets" role="group" aria-label="快捷场景">
                {TASK_PRESETS.map((p) => (
                  <button
                    key={p.id}
                    type="button"
                    aria-pressed={activePreset === p.id}
                    className={`nc-preset-chip ${activePreset === p.id ? "is-active" : ""}`.trim()}
                    onClick={() => handleTogglePreset(p)}
                  >
                    {p.label}
                  </button>
                ))}
              </div>
              {taskText && (
                <button
                  type="button"
                  className="nc-clear-btn"
                  onClick={() => {
                    setTaskText("");
                    setActivePreset(null);
                    setCopied(false);
                  }}
                >
                  清空
                </button>
              )}
            </div>

            <Collapse open={showRawPrompt}>
              <pre className="nc-raw-preview">{fullPrompt}</pre>
            </Collapse>

            <div className="nc-card__foot">
              <div className="nc-plat-row" aria-label="复制并打开 AI 对话页">
                <span className="nc-plat-row__hint">复制并前往</span>
                {AI_PLATFORMS.map((plat) => (
                  <button
                    key={plat.id}
                    type="button"
                    className="nc-plat-pill"
                    onClick={() => {
                      void (async () => {
                        const copyOk = await writeClipboardText(fullPrompt);
                        if (copyOk) {
                          setCopied(true);
                          if (copyTimerRef.current) window.clearTimeout(copyTimerRef.current);
                          copyTimerRef.current = window.setTimeout(() => setCopied(false), 1800);
                        }
                        const opened = await openExternalUrl(plat.url);
                        if (opened && copyOk) {
                          toast(`已复制启动指令，正在打开 ${plat.name}…`, "success");
                        } else if (opened) {
                          toast(`已打开 ${plat.name}，但复制指令失败，请点击右侧按钮手动复制`, "error");
                        } else if (copyOk) {
                          toast(`已复制启动指令，但未能拉起系统浏览器，请手动打开 ${plat.name}`, "error");
                        } else {
                          toast(`未能复制指令且未能打开 ${plat.name}`, "error");
                        }
                      })();
                    }}
                  >
                    <span
                      className="nc-brand-dot"
                      style={{ background: plat.dotColor }}
                    />
                    <span>{plat.name}</span>
                    <IconExternalLink size={12} />
                  </button>
                ))}
              </div>

              <Button
                size="sm"
                variant="primary"
                onClick={() => void triggerCopy()}
              >
                {copied ? <IconCheck size={15} /> : <IconCopy size={15} />}
                {copied ? "已复制指令" : "复制启动指令"}
              </Button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
