import { useCallback, useEffect, useState } from "react";
import { apiGet, type UpstreamItem, type UpstreamsSnapshot } from "../lib/api";
import { useToast } from "../components/ui";
import { UpstreamsSection } from "../features/advanced/UpstreamsSection";

export function UpstreamsPage({
  active = true,
  headMetaSlot,
  headActionsSlot,
}: {
  active?: boolean;
  headMetaSlot?: HTMLElement | null;
  headActionsSlot?: HTMLElement | null;
}) {
  const toast = useToast();
  const [upstreams, setUpstreams] = useState<UpstreamItem[]>([]);
  const [loaded, setLoaded] = useState(false);

  const loadUpstreams = useCallback(
    async (silent = false) => {
      try {
        const up = await apiGet<UpstreamsSnapshot>("/api/upstreams");
        setUpstreams(up.upstreams ?? up.servers ?? []);
      } catch (err) {
        if (!silent) toast((err as Error).message, "error");
      } finally {
        setLoaded(true);
      }
    },
    [toast]
  );

  useEffect(() => {
    void loadUpstreams(false);
  }, [loadUpstreams]);

  return (
    <div className="st-stage-body">
      <UpstreamsSection
        active={active}
        loaded={loaded}
        upstreams={upstreams}
        setUpstreams={setUpstreams}
        headMetaSlot={headMetaSlot}
        headActionsSlot={headActionsSlot}
      />
    </div>
  );
}
