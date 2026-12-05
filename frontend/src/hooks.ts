import { useEffect, useState } from "react";
import { checkSession, isAccess } from "./session";
import { useStore } from "./store";

export type Async<T> = { data: T | null; error: string | null; loading: boolean };

/** Run a fetch; retain successful data on same-selection refresh failures. */
export function useAsync<T>(fn: () => Promise<T>, deps: unknown[] = [], identity?: unknown): Async<T> {
  const [state, setState] = useState<Async<T> & { identity: unknown }>({
    identity,
    data: null,
    error: null,
    loading: true,
  });
  useEffect(() => {
    let alive = true;
    setState((s) => ({ ...s, loading: true }));
    fn()
      .then((data) => {
        // Result-typed APIs report HTTP failures as values. Route those through
        // the same failure path as rejected requests, before replacing data.
        if (data && typeof data === "object" && "status" in data && data.status === "upstream_error") {
          throw new Error("message" in data ? String(data.message) : "Updates unavailable.");
        }
        if (alive) setState({ data, error: null, loading: false, identity });
      })
      .catch((e) => {
        if (!alive) return;
        setState((s) => ({ ...s, error: String(e), loading: false }));
        if (isAccess(useStore.getState().me)) void checkSession();
      });
    return () => {
      alive = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [identity, ...deps]);
  // A different site must never inherit the previous site's values, even for
  // the render before its effect starts. Poll ticks retain the same identity.
  if (state.identity !== identity) {
    const initial = { data: null, error: null, loading: true, identity };
    setState(initial);
    return initial;
  }
  return state;
}
