import { useEffect, useState } from "react";
import { api } from "./api";
import { useAsync } from "./hooks";

export function useAutomationData(siteId: string) {
  const [refresh, setRefresh] = useState(0);
  useEffect(() => {
    const timer = window.setInterval(() => setRefresh((value) => value + 1), 30_000);
    return () => window.clearInterval(timer);
  }, [siteId]);
  const octopus = useAsync(() => api.octopusEvents(siteId), [siteId, refresh], siteId);
  const axle = useAsync(() => api.axleEvents(siteId), [siteId, refresh], siteId);
  return { octopus, axle, refresh: () => setRefresh((value) => value + 1) };
}
