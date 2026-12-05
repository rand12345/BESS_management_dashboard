import { useEffect, useState } from "react";

/** Read the bookmarked site id from a query string; missing/blank => null. */
export function readUrlSite(search: string): string | null {
  try {
    const value = new URLSearchParams(search).get("site");
    return value && value.trim() ? value : null;
  } catch {
    return null;
  }
}

/** Selected-site state mirrored to `?site=<id>` so a drilled-in site is bookmarkable.
 *  Writing null removes the param. Other query params (e.g. from/to) are preserved.
 *  Also syncs when the user uses browser back/forward. */
export function useUrlSite() {
  const [site, setSite] = useState<string | null>(() => readUrlSite(window.location.search));

  useEffect(() => {
    try {
      const url = new URL(window.location.href);
      if (site) url.searchParams.set("site", site);
      else url.searchParams.delete("site");
      window.history.replaceState(window.history.state, "", url);
    } catch {
      // URL sync must never prevent the dashboard from working.
    }
  }, [site]);

  useEffect(() => {
    const onPop = () => setSite(readUrlSite(window.location.search));
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, []);

  return [site, setSite] as const;
}
