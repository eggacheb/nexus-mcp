import { useEffect, useState } from "react";
import type { StatusPayload } from "../lib/api";
import {
  PageHead,
  Segmented,
  TabKeepAlivePanel,
  useTabDirection,
} from "../components/ui";
import {
  SETTINGS_TABS,
  SETTINGS_TAB_ORDER,
  type SettingsSubTab,
} from "../features/workspace/workspaceTypes";
import { AccessPage } from "./AccessPage";
import { AdvancedPage } from "./AdvancedPage";
import { NodesPage } from "./NodesPage";
import { TenantsPage } from "./TenantsPage";
import { UserscriptPage } from "./UserscriptPage";
import { DesktopModeSection } from "../features/settings/DesktopModeSection";

export interface SettingsStageProps {
  initialSettingsTab: SettingsSubTab;
  settingsTab: SettingsSubTab;
  setSettingsTab: (tab: SettingsSubTab) => void;
  status: StatusPayload | null;
  onRefreshStatus: () => void;
}

export function SettingsStage({
  initialSettingsTab,
  settingsTab,
  setSettingsTab,
  status,
  onRefreshStatus,
}: SettingsStageProps) {
  const [settingsMetaSlot, setSettingsMetaSlot] = useState<HTMLDivElement | null>(null);
  const [settingsActionsSlot, setSettingsActionsSlot] = useState<HTMLDivElement | null>(null);
  const [nodesHeadFused, setNodesHeadFused] = useState(true);
  const showTenantsTab = !status?.tenantSlug && status?.tenantsEnabled !== false;
  const visibleTabs = showTenantsTab
    ? SETTINGS_TABS
    : SETTINGS_TABS.filter((t) => t.value !== "tenants");
  const [visitedSettingsTabs, setVisitedSettingsTabs] = useState<Record<SettingsSubTab, boolean>>(
    () => ({
      nodes: initialSettingsTab === "nodes",
      access: initialSettingsTab === "access",
      tenants: initialSettingsTab === "tenants",
      advanced: initialSettingsTab === "advanced",
      userscript: initialSettingsTab === "userscript",
    })
  );
  const settingsDir = useTabDirection(settingsTab, SETTINGS_TAB_ORDER);

  useEffect(() => {
    if (!showTenantsTab && settingsTab === "tenants") {
      setSettingsTab("nodes");
      return;
    }
    setVisitedSettingsTabs((prev) =>
      prev[settingsTab] ? prev : { ...prev, [settingsTab]: true }
    );
  }, [settingsTab, showTenantsTab, setSettingsTab]);

  return (
    <div className="st-page-container">
      <PageHead
        fused={settingsTab === "nodes" && nodesHeadFused}
        meta={
          <>
            <Segmented
              value={settingsTab}
              options={visibleTabs}
              onChange={(v) => setSettingsTab(v as SettingsSubTab)}
            />
            <div ref={setSettingsMetaSlot} className="st-head-slot-meta" />
          </>
        }
        actions={<div ref={setSettingsActionsSlot} className="st-page-head__actions" />}
      />
      {(visitedSettingsTabs.nodes || settingsTab === "nodes") && (
        <TabKeepAlivePanel active={settingsTab === "nodes"} dir={settingsDir}>
          <NodesPage
            active={settingsTab === "nodes"}
            status={status}
            onRefresh={onRefreshStatus}
            headMetaSlot={settingsMetaSlot}
            headActionsSlot={settingsActionsSlot}
            onFusedChange={setNodesHeadFused}
          />
        </TabKeepAlivePanel>
      )}
      {(visitedSettingsTabs.access || settingsTab === "access") && (
        <TabKeepAlivePanel active={settingsTab === "access"} dir={settingsDir}>
          <AccessPage
            active={settingsTab === "access"}
            status={status}
            onRefresh={onRefreshStatus}
            headMetaSlot={settingsMetaSlot}
            headActionsSlot={settingsActionsSlot}
          />
        </TabKeepAlivePanel>
      )}
      {showTenantsTab && (visitedSettingsTabs.tenants || settingsTab === "tenants") && (
        <TabKeepAlivePanel active={settingsTab === "tenants"} dir={settingsDir}>
          <TenantsPage
            active={settingsTab === "tenants"}
            status={status}
            onRefresh={onRefreshStatus}
            headMetaSlot={settingsMetaSlot}
            headActionsSlot={settingsActionsSlot}
          />
        </TabKeepAlivePanel>
      )}
      {(visitedSettingsTabs.advanced || settingsTab === "advanced") && (
        <TabKeepAlivePanel active={settingsTab === "advanced"} dir={settingsDir}>
          <div className="st-stage-body">
            <DesktopModeSection onConnectionChanged={onRefreshStatus} />
            <AdvancedPage
              active={settingsTab === "advanced"}
              status={status}
              onRefresh={onRefreshStatus}
              headMetaSlot={settingsMetaSlot}
              headActionsSlot={settingsActionsSlot}
            />
          </div>
        </TabKeepAlivePanel>
      )}
      {(visitedSettingsTabs.userscript || settingsTab === "userscript") && (
        <TabKeepAlivePanel active={settingsTab === "userscript"} dir={settingsDir}>
          <UserscriptPage
            active={settingsTab === "userscript"}
            status={status}
            headMetaSlot={settingsMetaSlot}
            headActionsSlot={settingsActionsSlot}
          />
        </TabKeepAlivePanel>
      )}
    </div>
  );
}
