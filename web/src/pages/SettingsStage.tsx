import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { StatusPayload } from "../lib/api";
import {
  PageHead,
  Segmented,
  TabSlidePanel,
  TabSlideViewport,
} from "../components/ui";
import {
  SETTINGS_TABS,
  SETTINGS_TAB_ORDER,
  type SettingsSubTab,
} from "../features/workspace/workspaceTypes";
import { AccessPage } from "./AccessPage";
import { AdvancedPage } from "./AdvancedPage";
import { CommandPolicyPage } from "./CommandPolicyPage";
import { NodesPage } from "./NodesPage";
import { ServiceLogsPage } from "./ServiceLogsPage";
import { TenantsPage } from "./TenantsPage";
import { UpstreamsPage } from "./UpstreamsPage";
import { UserscriptPage } from "./UserscriptPage";
import { DesktopModeSection } from "../features/settings/DesktopModeSection";
import { useDesktopConnectionInfo } from "../lib/tauriDesktop";

export interface SettingsStageProps {
  initialSettingsTab: SettingsSubTab;
  settingsTab: SettingsSubTab;
  settingsNavEpoch: number;
  onSyncSettingsTab: (tab: SettingsSubTab) => void;
  status: StatusPayload | null;
  onRefreshStatus: (patched?: StatusPayload) => void | Promise<unknown>;
  onOpenHistory?: () => void;
}

export const SettingsStage = React.memo(function SettingsStage({
  initialSettingsTab,
  settingsTab,
  settingsNavEpoch,
  onSyncSettingsTab,
  status,
  onRefreshStatus,
  onOpenHistory,
}: SettingsStageProps) {
  const [settingsMetaSlot, setSettingsMetaSlot] = useState<HTMLDivElement | null>(null);
  const [settingsActionsSlot, setSettingsActionsSlot] = useState<HTMLDivElement | null>(null);
  const [nodesHeadFused, setNodesHeadFused] = useState(true);
  const [activeTab, setActiveTab] = useState<SettingsSubTab>(initialSettingsTab);
  const lastNavEpochRef = useRef(settingsNavEpoch);

  const desktopConn = useDesktopConnectionInfo();
  const isLegacyRemoteDesktop = desktopConn?.mode === "remote";
  const isPureRelay = Boolean(status?.localExecutorDisabled);
  const showDevicesTab = !isPureRelay || (status?.nodeCount ?? 0) > 1;
  const showTenantsTab = Boolean(!status?.tenantSlug && status?.tenantsEnabled);
  const showUpstreamsTab = !status?.tenantSlug;
  const visibleTabs = useMemo(
    () =>
      SETTINGS_TABS.filter((t) => {
        if (t.value === "nodes") return showDevicesTab;
        if (t.value === "tenants") return showTenantsTab;
        if (t.value === "upstreams") return showUpstreamsTab;
        return true;
      }),
    [showDevicesTab, showTenantsTab, showUpstreamsTab]
  );

  const [visitedSettingsTabs, setVisitedSettingsTabs] = useState<Record<SettingsSubTab, boolean>>(
    () => ({
      nodes: initialSettingsTab === "nodes",
      access: initialSettingsTab === "access",
      tenants: initialSettingsTab === "tenants",
      advanced: initialSettingsTab === "advanced",
      policy: initialSettingsTab === "policy",
      upstreams: initialSettingsTab === "upstreams",
      logs: initialSettingsTab === "logs",
      userscript: initialSettingsTab === "userscript",
    })
  );

  // Sync only when external navigation occurs (Dashboard shortcut / NewChat / Back / hashchange)
  useEffect(() => {
    if (settingsNavEpoch === lastNavEpochRef.current) return;
    lastNavEpochRef.current = settingsNavEpoch;
    setActiveTab(settingsTab);
    setVisitedSettingsTabs((prev) =>
      prev[settingsTab] ? prev : { ...prev, [settingsTab]: true }
    );
  }, [settingsTab, settingsNavEpoch]);

  useEffect(() => {
    if (
      (!showTenantsTab && activeTab === "tenants") ||
      (!showDevicesTab && activeTab === "nodes") ||
      (!showUpstreamsTab && activeTab === "upstreams")
    ) {
      setActiveTab("access");
      onSyncSettingsTab("access");
    }
  }, [activeTab, showTenantsTab, showDevicesTab, showUpstreamsTab, onSyncSettingsTab]);

  // Keep URL hash (/settings#<tab>) and document title synced without re-rendering WorkspacePage
  useEffect(() => {
    onSyncSettingsTab(activeTab);
    if (typeof window !== "undefined") {
      const curPath = window.location.pathname;
      const isInSettingsUrl = curPath === "/settings" || curPath.startsWith("/settings/");
      const targetUrl = `/settings#${activeTab}`;
      const curFull = `${curPath}${window.location.search}${window.location.hash}`;
      if (isInSettingsUrl && curFull !== targetUrl) {
        window.history.replaceState(null, "", targetUrl);
      }
    }
    const label = SETTINGS_TABS.find((t) => t.value === activeTab)?.label ?? "系统设置";
    document.title = `${label} · Nexus`;
  }, [activeTab, onSyncSettingsTab]);

  const handleSelectTab = useCallback((next: SettingsSubTab) => {
    setActiveTab((cur) => (cur === next ? cur : next));
    setVisitedSettingsTabs((prev) =>
      prev[next] ? prev : { ...prev, [next]: true }
    );
  }, []);

  return (
    <div className="st-page-container">
      <PageHead
        fused={activeTab === "nodes" && nodesHeadFused}
        meta={
          <>
            <Segmented
              equalWidth
              value={activeTab}
              options={visibleTabs}
              onChange={(v) => handleSelectTab(v as SettingsSubTab)}
            />
            <div ref={setSettingsMetaSlot} className="st-head-slot-meta" />
          </>
        }
        actions={<div ref={setSettingsActionsSlot} className="st-page-head__actions" />}
      />

      <TabSlideViewport activeKey={activeTab} order={SETTINGS_TAB_ORDER}>
        {showDevicesTab && (visitedSettingsTabs.nodes || activeTab === "nodes") && (
          <TabSlidePanel tabKey="nodes">
            <NodesPage
              active={activeTab === "nodes"}
              status={status}
              onRefresh={onRefreshStatus}
              headMetaSlot={settingsMetaSlot}
              headActionsSlot={settingsActionsSlot}
              onFusedChange={setNodesHeadFused}
            />
          </TabSlidePanel>
        )}

        {(visitedSettingsTabs.access || activeTab === "access") && (
          <TabSlidePanel tabKey="access">
            <div className="st-stage-body">
              {isLegacyRemoteDesktop && (
                <DesktopModeSection status={status} onConnectionChanged={onRefreshStatus} />
              )}
              <AccessPage
                active={activeTab === "access"}
                status={status}
                onRefresh={onRefreshStatus}
                headMetaSlot={settingsMetaSlot}
                headActionsSlot={settingsActionsSlot}
              />
            </div>
          </TabSlidePanel>
        )}

        {showTenantsTab && (visitedSettingsTabs.tenants || activeTab === "tenants") && (
          <TabSlidePanel tabKey="tenants">
            <TenantsPage
              active={activeTab === "tenants"}
              status={status}
              onRefresh={onRefreshStatus}
              headMetaSlot={settingsMetaSlot}
              headActionsSlot={settingsActionsSlot}
            />
          </TabSlidePanel>
        )}

        {(visitedSettingsTabs.advanced || activeTab === "advanced") && (
          <TabSlidePanel tabKey="advanced">
            <AdvancedPage
              active={activeTab === "advanced"}
              status={status}
              onRefresh={onRefreshStatus}
              onOpenHistory={onOpenHistory}
              headMetaSlot={settingsMetaSlot}
              headActionsSlot={settingsActionsSlot}
            />
          </TabSlidePanel>
        )}

        {(visitedSettingsTabs.policy || activeTab === "policy") && (
          <TabSlidePanel tabKey="policy">
            <CommandPolicyPage
              active={activeTab === "policy"}
              status={status}
              onRefresh={onRefreshStatus}
              headMetaSlot={settingsMetaSlot}
              headActionsSlot={settingsActionsSlot}
            />
          </TabSlidePanel>
        )}

        {showUpstreamsTab && (visitedSettingsTabs.upstreams || activeTab === "upstreams") && (
          <TabSlidePanel tabKey="upstreams">
            <UpstreamsPage
              active={activeTab === "upstreams"}
              status={status}
              headMetaSlot={settingsMetaSlot}
              headActionsSlot={settingsActionsSlot}
            />
          </TabSlidePanel>
        )}

        {(visitedSettingsTabs.logs || activeTab === "logs") && (
          <TabSlidePanel tabKey="logs">
            <ServiceLogsPage active={activeTab === "logs"} status={status} />
          </TabSlidePanel>
        )}

        {(visitedSettingsTabs.userscript || activeTab === "userscript") && (
          <TabSlidePanel tabKey="userscript">
            <UserscriptPage
              active={activeTab === "userscript"}
              status={status}
              headMetaSlot={settingsMetaSlot}
              headActionsSlot={settingsActionsSlot}
            />
          </TabSlidePanel>
        )}
      </TabSlideViewport>
    </div>
  );
});
