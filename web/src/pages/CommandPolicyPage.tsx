import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  apiGet,
  apiPost,
  clearApprovalGrants,
  fetchApprovals,
  parseCommandPolicyJson,
  serializeCommandPolicyJson,
  type CommandPolicyConfig,
  type SettingsPayload,
  type StatusPayload,
} from "../lib/api";
import { IconShieldAlert } from "../components/Icons";
import { Button, Card, PageHead, useToast } from "../components/ui";
import { CommandPolicySection } from "../features/advanced/CommandPolicySection";

export function CommandPolicyPage({
  active = true,
  status,
  onRefresh,
  headMetaSlot,
  headActionsSlot,
}: {
  active?: boolean;
  status?: StatusPayload | null;
  onRefresh: () => void;
  headMetaSlot?: HTMLElement | null;
  headActionsSlot?: HTMLElement | null;
}) {
  const toast = useToast();
  const isRemoteMode = !status || Boolean(status.remoteAdminMode);
  const isPureRelayTenant = Boolean(status?.tenantSlug && status?.localExecutorDisabled);
  const policyReadOnly = isRemoteMode && !isPureRelayTenant;
  const [policy, setPolicy] = useState<CommandPolicyConfig | null>(null);
  const [savedSnapshot, setSavedSnapshot] = useState("");
  const savedSnapshotRef = useRef("");
  savedSnapshotRef.current = savedSnapshot;
  const [saving, setSaving] = useState(false);
  const [activeGrants, setActiveGrants] = useState(0);
  const [clearingGrants, setClearingGrants] = useState(false);
  const loadSeqRef = useRef(0);

  const loadPolicy = useCallback(async () => {
    const seq = ++loadSeqRef.current;
    try {
      const [st, appr] = await Promise.all([
        apiGet<SettingsPayload>("/api/settings"),
        fetchApprovals().catch(() => null),
      ]);
      if (seq !== loadSeqRef.current) return;
      const parsed = parseCommandPolicyJson(st.commandPolicy);
      const serialized = serializeCommandPolicyJson(parsed);
      const curSnap = savedSnapshotRef.current;
      setPolicy((prev) =>
        prev && curSnap && serializeCommandPolicyJson(prev) !== curSnap ? prev : parsed
      );
      if (!curSnap) {
        savedSnapshotRef.current = serialized;
        setSavedSnapshot(serialized);
      }
      if (appr) setActiveGrants(appr.activeGrants ?? 0);
    } catch (err) {
      if (seq !== loadSeqRef.current) return;
      toast((err as Error).message, "error");
    }
  }, [toast]);

  useEffect(() => {
    void loadPolicy();
  }, [loadPolicy]);

  const dirty = useMemo(
    () => Boolean(policy) && serializeCommandPolicyJson(policy!) !== savedSnapshot,
    [policy, savedSnapshot]
  );

  const handleSave = async () => {
    if (!policy || policyReadOnly) return;
    setSaving(true);
    try {
      const normalized = serializeCommandPolicyJson(policy);
      await apiPost("/api/settings", { commandPolicy: normalized });
      savedSnapshotRef.current = normalized;
      setSavedSnapshot(normalized);
      toast("命令闸门已保存", "success");
      onRefresh();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setSaving(false);
    }
  };

  const handleClearGrants = async () => {
    setClearingGrants(true);
    try {
      const snap = await clearApprovalGrants();
      setActiveGrants(snap.activeGrants ?? 0);
      toast("已清空临时放行缓存", "success");
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setClearingGrants(false);
    }
  };

  const headActionsContent = !policyReadOnly ? (
    <>
      {activeGrants > 0 && (
        <Button
          variant="ghost"
          disabled={clearingGrants}
          onClick={() => void handleClearGrants()}
        >
          <IconShieldAlert size={14} />
          清空临时放行 ({activeGrants})
        </Button>
      )}
      <Button
        variant={dirty ? "primary" : "standard"}
        disabled={saving || !dirty}
        onClick={() => void handleSave()}
      >
        {saving ? "保存中…" : "保存"}
      </Button>
    </>
  ) : null;

  const useExternalHead = headMetaSlot !== undefined || headActionsSlot !== undefined;

  return (
    <div
      className={useExternalHead ? "st-stage-body" : "st-page-container"}
      style={!useExternalHead && !active ? { display: "none" } : undefined}
    >
      {active &&
        headActionsSlot &&
        headActionsContent &&
        createPortal(
          <div className="nx-row nx-fade-in">{headActionsContent}</div>,
          headActionsSlot
        )}

      {!useExternalHead && <PageHead actions={headActionsContent} />}

      {policyReadOnly ? (
        <Card>
          <span className="nx-muted">远程管理模式不支持修改命令闸门，请在本机面板操作</span>
        </Card>
      ) : policy ? (
        <CommandPolicySection
          policy={policy}
          onChange={setPolicy}
          showHeader={false}
        />
      ) : (
        <Card>
          <div className="nx-muted" style={{ minHeight: 180, display: "flex", alignItems: "center" }}>
            正在加载…
          </div>
        </Card>
      )}
    </div>
  );
}
