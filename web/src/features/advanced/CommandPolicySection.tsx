import { useEffect, useState } from "react";
import {
  clearApprovalGrants,
  fetchApprovals,
  type CommandPolicyConfig,
} from "../../lib/api";
import { IconPlus, IconShieldAlert, IconX } from "../../components/Icons";
import {
  Badge,
  Button,
  Card,
  CardHead,
  NumberStepper,
  Segmented,
  SettingRow,
  Switch,
  TextInput,
  useToast,
} from "../../components/ui";

function RulePatternListEditor({
  title,
  desc,
  placeholder,
  patterns,
  onChange,
}: {
  title: string;
  desc: string;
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
          {desc && <div className="st-setting-row__desc">{desc}</div>}
        </div>

        <div className="st-setting-row__ctrl">
          <TextInput
            size="sm"
            mono
            value={draft}
            onChange={setDraft}
            placeholder={placeholder}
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
          <Button size="sm" disabled={!draft.trim()} onClick={handleAdd}>
            <IconPlus size={14} />
            添加
          </Button>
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
}: {
  policy: CommandPolicyConfig;
  onChange: (next: CommandPolicyConfig) => void;
}) {
  const toast = useToast();
  const [activeGrants, setActiveGrants] = useState(0);
  const [clearingGrants, setClearingGrants] = useState(false);

  useEffect(() => {
    let alive = true;
    fetchApprovals()
      .then((res) => {
        if (alive) setActiveGrants(res.activeGrants ?? 0);
      })
      .catch(() => undefined);
    return () => {
      alive = false;
    };
  }, []);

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
      <CardHead
        title="高危命令审批小窗授权与策略闸门"
        meta={
          policy.builtinAskEnabled
            ? "内置高危破坏性命令审批小窗保护已开启"
            : "内置审批小窗拦截已关闭"
        }
        trailing={
          <div className="nx-row" style={{ gap: 8 }}>
            {activeGrants > 0 && (
              <Badge tone="brand">{activeGrants} 项 30 分钟同类放行生效中</Badge>
            )}
            <Button
              size="xs"
              variant="ghost"
              disabled={clearingGrants || activeGrants === 0}
              onClick={() => void handleClearGrants()}
            >
              <IconShieldAlert size={13} />
              清空临时放行缓存
            </Button>
          </div>
        }
      />

      <div className="st-setting-list">
        <SettingRow
          title="内置高危破坏性命令审批小窗授权（递归/批量/越界删除、破坏性 Git、终止进程等）"
          desc="执行递归删除（rm -rf / rmdir /s / del /s / Remove-Item -Recurse）、批量或越界/动态路径删除、shred、find -delete、git reset --hard、git clean -f、git push --force、taskkill 等高危命令前弹出审批小窗（工作区内普通单/多文件字面删除直接放行，自动穿透 bash -c / pwsh / cmd / xargs / find -exec）"
        >
          <Switch
            checked={policy.builtinAskEnabled}
            onChange={(builtinAskEnabled) =>
              onChange({ ...policy, builtinAskEnabled })
            }
          />
        </SettingRow>

        <SettingRow
          title="客户端授权等待超时"
          desc="高危命令挂起等待点击「允许 / 拒绝」的最长秒数，超时未响应将按安全默认原则自动拒绝"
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
          title="自定义审批小窗询问规则 (ask)"
          desc="支持 * 与 ? 通配符，命中后弹出审批小窗确认（例如 docker rm *、kubectl delete *、npm publish *）"
          placeholder="例如 docker rm *"
          patterns={policy.ask}
          onChange={(ask) => onChange({ ...policy, ask })}
        />

        <RulePatternListEditor
          title="硬性禁止黑名单 (deny)"
          desc="优先级最高（Deny > Ask > Allow），任一子命令段命中即直接拦截拒绝，不可通过审批小窗放行（内置已永久禁止 format / diskpart / mkfs / bcdedit / dd / reg delete）"
          placeholder="例如 shutdown *"
          patterns={policy.deny}
          onChange={(deny) => onChange({ ...policy, deny })}
        />

        <RulePatternListEditor
          title="命令白名单限制 (allow，留空表示不启用白名单)"
          desc="仅当列表非空时生效；可配合下方未命中策略限制只读环境仅允许特定命令前缀"
          placeholder="例如 git status *"
          patterns={policy.allow}
          onChange={(allow) => onChange({ ...policy, allow })}
        />

        {policy.allow.length > 0 && (
          <SettingRow
            title="未命中白名单时的处理策略"
            desc="当白名单非空且命令未匹配任何 allow 模式时的处置方式"
          >
            <Segmented
              size="sm"
              value={policy.onUnmatched}
              options={[
                { value: "deny", label: "直接拒绝 (deny)" },
                { value: "allow", label: "默认放行 (allow)" },
              ]}
              onChange={(onUnmatched) => onChange({ ...policy, onUnmatched })}
            />
          </SettingRow>
        )}
      </div>
    </Card>
  );
}
