import { useEffect, useMemo, useRef, useState } from "react";
import { apiGet } from "../lib/api";
import { resolvePublicHttpsMcpUrl } from "../lib/publicUrl";
import { GEMINI_CONNECTOR_URL } from "../lib/releaseLinks";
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
  IconEdit,
  IconExternalLink,
} from "../components/Icons";
import {
  Collapse,
  StatusIndicator,
  useToast,
} from "../components/ui";
import {
  DEFAULT_CONNECTOR_MENTION,
  loadConnectorMention,
  normalizeConnectorMention,
  saveConnectorMention,
} from "../lib/connectorMention.mjs";
import { WorkspaceTargetPicker } from "../features/workspace/WorkspaceTargetPicker";
import type { SettingsSubTab } from "../features/workspace/workspaceTypes";
import {
  buildNewDefaultChatPrompt,
  buildNewProjectChatPrompt,
  formatPath,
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

const AI_PLATFORMS = [
  {
    id: "gemini",
    name: "Gemini",
    url: `${HTTPS_PROTO}gemini.google.com/app`,
    brandColor: "#2563eb",
  },
  {
    id: "claude",
    name: "Claude",
    url: `${HTTPS_PROTO}claude.ai/new`,
    brandColor: "#d97757",
  },
  {
    id: "chatgpt",
    name: "ChatGPT",
    url: `${HTTPS_PROTO}chatgpt.com/`,
    brandColor: "#10a37f",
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
  const [editingMention, setEditingMention] = useState(false);
  const [mentionDraft, setMentionDraft] = useState("");
  const [showRawPrompt, setShowRawPrompt] = useState(false);
  const [copied, setCopied] = useState(false);
  const [copiedDir, setCopiedDir] = useState(false);
  const [creds, setCreds] = useState<CredentialsPayload | null>(null);
  const toast = useToast();
  const copyTimerRef = useRef<number | null>(null);
  const dirTimerRef = useRef<number | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const mentionInputRef = useRef<HTMLInputElement | null>(null);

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
      if (dirTimerRef.current) window.clearTimeout(dirTimerRef.current);
    };
  }, []);

  useEffect(() => {
    setCopied(false);
  }, [selectedProject?.id, composeTargetId]);

  useEffect(() => {
    if (!editingMention) return;
    const raf = window.requestAnimationFrame(() => {
      const el = mentionInputRef.current;
      if (!el) return;
      el.focus();
      el.select();
    });
    return () => window.cancelAnimationFrame(raf);
  }, [editingMention]);

  const effectiveMention = useMemo(
    () => normalizeConnectorMention(connectorMentionInput),
    [connectorMentionInput]
  );
  const isCustomMention = effectiveMention !== DEFAULT_CONNECTOR_MENTION;

  const basePrompt = useMemo(
    () =>
      selectedProject
        ? buildNewProjectChatPrompt(selectedProject, connectorMentionInput)
        : buildNewDefaultChatPrompt(connectorMentionInput),
    [selectedProject, connectorMentionInput]
  );
  const trimmedTask = taskText.trim();
  const fullPrompt = trimmedTask ? `${basePrompt}${trimmedTask}` : basePrompt;
  const handshakeTail = basePrompt.startsWith(effectiveMention)
    ? basePrompt.slice(effectiveMention.length)
    : basePrompt;

  const currentDir = formatPath(selectedProject ? selectedProject.path : defaultRoot);
  const publicMcpUrl = resolvePublicHttpsMcpUrl({
    candidates: [creds?.publicUrl, status?.publicUrl, status?.tunnel?.publicUrl],
    tenantSlug: status?.tenantSlug,
  });
  const svcLoading = status === null;
  const svcRunning = status?.service?.state === "running";

  const flashCopied = () => {
    setCopied(true);
    if (copyTimerRef.current) window.clearTimeout(copyTimerRef.current);
    copyTimerRef.current = window.setTimeout(() => setCopied(false), 1800);
  };

  const triggerCopy = async (toastMsg = "已复制启动指令") => {
    const res = await onCopyText(fullPrompt, toastMsg);
    if (res === false) return;
    flashCopied();
  };

  const handleCopyDir = async () => {
    if (!currentDir) return;
    const res = await onCopyText(currentDir, "已复制工作路径");
    if (res === false) return;
    setCopiedDir(true);
    if (dirTimerRef.current) window.clearTimeout(dirTimerRef.current);
    dirTimerRef.current = window.setTimeout(() => setCopiedDir(false), 1200);
  };

  const startEditMention = () => {
    setMentionDraft(effectiveMention);
    setEditingMention(true);
  };

  const commitMention = () => {
    const normalized = saveConnectorMention(undefined, mentionDraft);
    setConnectorMentionInput(normalized === DEFAULT_CONNECTOR_MENTION ? "" : normalized);
    setEditingMention(false);
    if (copied) setCopied(false);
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

  const handleLaunchPlatform = (plat: (typeof AI_PLATFORMS)[number]) => {
    void (async () => {
      const copyOk = await writeClipboardText(fullPrompt);
      if (copyOk) flashCopied();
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
  };

  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.max(136, Math.min(280, el.scrollHeight))}px`;
  }, [taskText]);

  const isUnboundClient = svcRunning && Boolean(publicMcpUrl) && (status?.security?.authorizedClients ?? 0) === 0;
  const showStatusNotice = !svcLoading && (!svcRunning || !publicMcpUrl || isUnboundClient);

  return (
    <div className="st-page-container nc-page">
      <div className="nc-stage st-stage-in">
        {showStatusNotice && (
          <div className="nc-notice">
            <StatusIndicator
              tone={!svcRunning ? "error" : "warning"}
              label={
                !svcRunning
                  ? "服务未运行"
                  : !publicMcpUrl
                    ? "公网 HTTPS 未就绪"
                    : "尚未绑定 Gemini MCP 连接器"
              }
            />
            {svcRunning && !publicMcpUrl && (
              <button
                type="button"
                className="nc-head-link"
                onClick={() => onOpenSettingsTab("access")}
              >
                开启公网隧道 / 配置 HTTPS →
              </button>
            )}
            {isUnboundClient && (
              <div className="nx-row" style={{ gap: 10 }}>
                <button
                  type="button"
                  className="nc-head-link"
                  onClick={() => {
                    void openExternalUrl(GEMINI_CONNECTOR_URL).then((ok) => {
                      if (!ok) toast("未能打开浏览器", "error");
                    });
                  }}
                >
                  打开 Gemini 配置页 ↗
                </button>
                <button
                  type="button"
                  className="nc-head-link"
                  onClick={() => onOpenSettingsTab("access")}
                >
                  前往连接与接入 →
                </button>
              </div>
            )}
          </div>
        )}

        <section className="nc-composer" aria-label="新建对话作曲器">
          <div className="nc-composer__head">
            <div className="nc-composer__target">
              <WorkspaceTargetPicker
                targets={targets}
                selectedProject={selectedProject}
                defaultRoot={defaultRoot}
                nodeMap={nodeMap}
                onSelectTarget={(tid) => onSelectTarget(tid)}
                onOpenCreateProject={onOpenCreateProject}
              />
              {currentDir && (
                <button
                  type="button"
                  className={`nc-path-btn ${copiedDir ? "is-copied" : ""}`.trim()}
                  title={`点击复制目录 ${currentDir}`}
                  onClick={() => void handleCopyDir()}
                >
                  <span className="nc-path-btn__text">{currentDir}</span>
                  {copiedDir ? (
                    <IconCheck size={12} />
                  ) : (
                    <IconCopy size={11} className="nc-path-btn__icon" />
                  )}
                </button>
              )}
            </div>

            <div className="nc-composer__mention">
              {editingMention ? (
                <input
                  ref={mentionInputRef}
                  type="text"
                  className="nc-mention-input"
                  aria-label="自定义连接器名称"
                  value={mentionDraft}
                  placeholder={DEFAULT_CONNECTOR_MENTION}
                  onChange={(e) => setMentionDraft(e.target.value)}
                  onBlur={commitMention}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && !e.nativeEvent.isComposing) {
                      e.preventDefault();
                      commitMention();
                    } else if (e.key === "Escape") {
                      e.preventDefault();
                      setEditingMention(false);
                    }
                  }}
                />
              ) : (
                <button
                  type="button"
                  className={`nc-mention-pill ${isCustomMention ? "is-custom" : ""}`.trim()}
                  title="点击自定义自动注入的连接器名称"
                  onClick={startEditMention}
                >
                  <span>{effectiveMention}</span>
                  <IconEdit size={11} className="nc-mention-pill__edit" />
                </button>
              )}
            </div>
          </div>

          <div className="nc-composer__body">
            <textarea
              ref={textareaRef}
              aria-label="任务描述"
              className="nc-textarea"
              rows={4}
              value={taskText}
              onChange={(e) => {
                setTaskText(e.target.value);
                if (activePreset) {
                  const matched = TASK_PRESETS.find((p) => p.id === activePreset);
                  if (matched && e.target.value !== matched.template) {
                    setActivePreset(null);
                  }
                }
                if (copied) setCopied(false);
              }}
              onKeyDown={(e) => {
                if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                  e.preventDefault();
                  void triggerCopy();
                }
              }}
              placeholder="描述你的任务需求，留空将直接复制握手指令"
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
          </div>

          <div className="nc-composer__foot">
            <div className="nc-plat-row" aria-label="复制并打开 AI 对话页">
              {AI_PLATFORMS.map((plat) => (
                <button
                  key={plat.id}
                  type="button"
                  className="nc-plat-pill"
                  style={{ ["--plat-accent" as string]: plat.brandColor }}
                  title={`复制启动指令并打开 ${plat.name}`}
                  onClick={() => handleLaunchPlatform(plat)}
                >
                  <span className="nc-brand-dot" aria-hidden="true" />
                  <span>{plat.name}</span>
                  <IconExternalLink size={11} className="nc-plat-pill__ext" />
                </button>
              ))}
            </div>

            <div className="nc-foot-acts">
              <button
                type="button"
                aria-expanded={showRawPrompt}
                className={`nc-preview-toggle ${showRawPrompt ? "is-open" : ""}`.trim()}
                title={showRawPrompt ? "收起完整指令" : "查看即将复制的完整指令"}
                onClick={() => setShowRawPrompt((v) => !v)}
              >
                <span>指令</span>
                <IconChevronDown size={12} />
              </button>

              <button
                type="button"
                className={`nc-copy-cta ${copied ? "is-copied" : ""}`.trim()}
                title="复制启动指令 (Ctrl+Enter)"
                onClick={() => void triggerCopy()}
              >
                {copied ? <IconCheck size={14} /> : <IconCopy size={14} />}
                <span>{copied ? "已复制" : "复制指令"}</span>
              </button>
            </div>
          </div>
        </section>

        <Collapse open={showRawPrompt}>
          <section className="nc-preview-island" aria-label="完整启动指令预览">
            <div className="nc-preview-island__head">
              <span className="nc-preview-island__title">启动指令预览</span>
              <span className="nc-preview-island__meta">
                {fullPrompt.length} 字 · Ctrl+Enter 复制
              </span>
            </div>
            <div className="nc-preview-code">
              <span className="nc-preview-mention">{effectiveMention}</span>
              <span className="nc-preview-handshake">{handshakeTail}</span>
              {trimmedTask && (
                <span className="nc-preview-task">{trimmedTask}</span>
              )}
            </div>
          </section>
        </Collapse>
      </div>
    </div>
  );
}
