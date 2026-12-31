import { useEffect, useState, type ReactNode } from "react";
import {
  clearApprovalGrants,
  fetchApprovals,
  type CommandPolicyConfig,
} from "../../lib/api";
import { IconPlus, IconShieldAlert, IconX } from "../../components/Icons";
import {
  Button,
  Card,
  CardHead,
  InfoTip,
  NumberStepper,
  Segmented,
  SettingRow,
  Switch,
  TextInput,
  useToast,
} from "../../components/ui";

function RulePatternListEditor({
  title,
  placeholder,
  patterns,
  onChange,
}: {
  title: ReactNode;
  placeholder: string;
  patterns: string[];
  onChange: (next: string[]) => void;
}) {
  const [draft, setDraft] = useState("");

  const handleAdd = () => {
    const clean = draft.trim();
    if (!clean) return;
    if (!patterns.includes(clean)) {
      onChange([...patterns, clean]);
    }
    setDraft("");
  };

  return (
    <div
      className="st-setting-row"
      style={{ flexDirection: "column", alignItems: "stretch", gap: 10 }}
    >
      <div
        style={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          gap: "10px 20px",
          flexWrap: "wrap",
        }}
      >
        <div className="st-setting-row__info">
          <div className="st-setting-row__title">{title}</div>
        </div>

        <div className="st-setting-row__ctrl" style={{ width: 220 }}>
          <TextInput
            size="sm"
            mono
            className="nx-flex-1"
            value={draft}
            onChange={setDraft}
            placeholder={placeholder}
            suffix={
              draft.trim() ? (
                <button
                  type="button"
                  className="nx-input-action-btn"
                  title="添加规则"
                  aria-label="添加规则"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={handleAdd}
                >
                  <IconPlus size={12} />
                </button>
              ) : undefined
            }
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.nativeEvent.isComposing) {
                e.preventDefault();
                handleAdd();
              }
            }}
            onBlur={() => {
              if (draft.trim()) handleAdd();
            }}
          />
        </div>
      </div>

      {patterns.length > 0 && (
        <div className="pol-rule-chips">
          {patterns.map((pat) => (
            <span key={pat} className="pol-rule-chip">
              <span>{pat}</span>
              <button
                type="button"
                className="pol-rule-chip__rm"
                title={`移除规则 ${pat}`}
                onClick={() => onChange(patterns.filter((p) => p !== pat))}
              >
                <IconX size={12} />
              </button>
            </span>
          ))}
        </div>
      )}
    </div>
  );
}

export function CommandPolicySection({
  policy,
  onChange,
  showHeader = true,
}: {
  policy: CommandPolicyConfig;
  onChange: (next: CommandPolicyConfig) => void;
  showHeader?: boolean;
}) {
  const toast = useToast();
  const [activeGrants, setActiveGrants] = useState(0);
  const [clearingGrants, setClearingGrants] = useState(false);

  useEffect(() => {
    if (!showHeader) return;
    let alive = true;
    fetchApprovals()
      .then((res) => {
        if (alive) setActiveGrants(res.activeGrants ?? 0);
      })
      .catch(() => undefined);
    return () => {
      alive = false;
    };
  }, [showHeader]);

  const handleClearGrants = async () => {
    setClearingGrants(true);
    try {
      const snap = await clearApprovalGrants();
      setActiveGrants(snap.activeGrants ?? 0);
      toast("已清空所有 30 分钟会话级放行缓存", "success");
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setClearingGrants(false);
    }
  };

  return (
    <Card>
      {showHeader && (
        <CardHead
          title="命令闸门"
          trailing={
            activeGrants > 0 ? (
              <Button
                size="xs"
                variant="ghost"
                disabled={clearingGrants}
                onClick={() => void handleClearGrants()}
              >
                <IconShieldAlert size={13} />
                清空临时放行 ({activeGrants})
              </Button>
            ) : undefined
          }
        />
      )}

      <div className="st-setting-list">
        <SettingRow
          title={
            <>
              <span>内置审批表</span>
              <InfoTip
                label="内置审批表"
                summary="默认拦截常见高危命令，执行前弹出审批卡片，经人工允许后才放行"
                items={[
                  {
                    label: "典型拦截项",
                    desc: "递归或越界删除（rm -rf、find -delete、shred）、破坏性 Git（reset --hard、clean -f、push --force）及嵌套 Shell",
                  },
                  {
                    label: "内置硬禁止",
                    desc: "磁盘格式化、分区、引导与裸设备写入始终无条件拦截，关闭此项也不会放行",
                  },
                ]}
              />
            </>
          }
        >
          <Switch
            checked={policy.builtinAskEnabled}
            onChange={(builtinAskEnabled) =>
              onChange({ ...policy, builtinAskEnabled })
            }
          />
        </SettingRow>

        <SettingRow
          title={
            <>
              <span>审批超时自动拒绝</span>
              <InfoTip
                label="审批超时自动拒绝"
                summary="审批小窗超过该时长仍未响应时自动拒绝并通知 AI，防止任务无限挂起"
              />
            </>
          }
        >
          <NumberStepper
            value={policy.approvalTimeoutSec}
            step={15}
            min={15}
            max={600}
            unit="秒"
            onChange={(approvalTimeoutSec) =>
              onChange({ ...policy, approvalTimeoutSec })
            }
          />
        </SettingRow>

        <RulePatternListEditor
          title={
            <>
              <span>始终询问</span>
              <InfoTip
                label="始终询问"
                summary="命中通配模式的子命令在执行前一律弹出审批卡片，输入后按回车添加，支持 * 通配符"
                items={[
                  {
                    label: "判定优先级",
                    desc: "黑名单 ＞ 白名单拒绝 ＞ 始终询问 ＞ 内置审批表 ＞ 其余放行，复合命令会扫描全部子段",
                  },
                ]}
              />
            </>
          }
          placeholder="docker rm *"
          patterns={policy.ask}
          onChange={(ask) => onChange({ ...policy, ask })}
        />

        <RulePatternListEditor
          title={
            <>
              <span>黑名单</span>
              <InfoTip
                label="黑名单"
                summary="最高优先级硬拦截，任意命令段命中后直接拒绝且不弹窗，优先于白名单与始终询问"
              />
            </>
          }
          placeholder="shutdown *"
          patterns={policy.deny}
          onChange={(deny) => onChange({ ...policy, deny })}
        />

        <RulePatternListEditor
          title={
            <>
              <span>白名单</span>
              <InfoTip
                label="白名单"
                summary="留空时不启用，添加规则后仅命中白名单且未命中黑名单的命令才继续判定或放行"
              />
            </>
          }
          placeholder="git status *"
          patterns={policy.allow}
          onChange={(allow) => onChange({ ...policy, allow })}
        />

        {policy.allow.length > 0 && (
          <SettingRow
            title={
              <>
                <span>未命中白名单</span>
                <InfoTip
                  label="未命中白名单"
                  summary="白名单非空且命令未命中任何规则时的兜底动作"
                  items={[
                    { label: "拒绝", desc: "严格白名单模式，未命中的命令一律直接拒绝" },
                    { label: "放行", desc: "宽松模式，未命中时继续走「始终询问」与「内置审批表」判定" },
                  ]}
                />
              </>
            }
          >
            <Segmented
              size="sm"
              value={policy.onUnmatched}
              options={[
                { value: "deny", label: "拒绝" },
                { value: "allow", label: "放行" },
              ]}
              onChange={(onUnmatched) => onChange({ ...policy, onUnmatched })}
            />
          </SettingRow>
        )}
      </div>
    </Card>
  );
}
