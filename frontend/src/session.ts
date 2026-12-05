import { create } from "zustand";
import { type Me } from "./api";
import { useStore } from "./store";

export type SessionState = "checking" | "ready" | "offline" | "signed-out" | "no-access" | "unavailable";
export const useSession = create<{ state: SessionState }>(() => ({ state: "checking" }));
export const isAccess = (me: Me | null) => me?.ingress === "loopback" && !!me.email;
const online = () => navigator.onLine !== false;
let pending: Promise<boolean> | undefined;

/** The public origin can expire before we have ever learned its identity.
 * Local origins only acquire Access behavior from an authenticated identity. */
function accessIngress() {
  const me = useStore.getState().me;
  const accessHost = import.meta.env.VITE_ACCESS_HOST?.trim().toLowerCase();
  return isAccess(me) || (!me && location.hostname === accessHost);
}

export function checkSession(): Promise<boolean> {
  if (pending) return pending;
  pending = (async () => {
    if (!online()) { useSession.setState({ state: "offline" }); return false; }
    try {
      const response = await fetch("/api/me", { redirect: "manual", credentials: "same-origin" });
      if (response.type === "opaqueredirect" || response.status === 0 || response.status === 401 || response.status === 403) {
        useSession.setState({ state: !online() ? "offline" : accessIngress() ? "signed-out" : "unavailable" });
        return false;
      }
      if (!response.ok) throw new Error("Identity unavailable");
      const me = await response.json() as Me;
      // An offline event can arrive while the identity request is in flight.
      if (!online()) { useSession.setState({ state: "offline" }); return false; }
      useStore.setState({ me });
      const state = isAccess(me) && me.sites.length === 0 ? "no-access" : "ready";
      useSession.setState({ state });
      return state === "ready";
    } catch {
      // An online transport/server failure is not proof that Access expired.
      useSession.setState({ state: online() ? "unavailable" : "offline" });
      return false;
    }
  })().finally(() => { pending = undefined; });
  return pending;
}

/** Only root query routes are valid return targets; never navigate to input. */
export function safeReturn(value: string | null): string {
  if (!value || !(value === "/" || value.startsWith("/?")) || /[\\\r\n]/.test(value)) return "/";
  const url = new URL(value, location.origin);
  return url.origin === location.origin && url.pathname === "/" && !url.hash ? value : "/";
}

export function restoreReauth() {
  if (location.pathname === "/reauth") {
    const params = new URLSearchParams(location.search);
    let target = safeReturn(params.get("return"));
    // Also accept the human-readable /reauth?return=/?site=x&tab=y form.
    // The button itself always encodes the entire return route.
    params.delete("return");
    if (target.startsWith("/?") && params.size) {
      const route = new URL(target, location.origin);
      for (const [key, value] of params) route.searchParams.append(key, value);
      target = safeReturn(`${route.pathname}${route.search}`);
    }
    history.replaceState(history.state, "", target);
  }
}

export function signIn() {
  location.assign(`/reauth?return=${encodeURIComponent(safeReturn(`${location.pathname}${location.search}`))}`);
}

export function startSession() {
  let hiddenAt: number | undefined = document.hidden ? Date.now() : undefined;
  let retry: ReturnType<typeof setTimeout> | undefined;
  const check = () => {
    clearTimeout(retry);
    useSession.setState({ state: online() ? "checking" : "offline" });
    void checkSession();
  };
  const unsubscribe = useSession.subscribe(({ state }) => {
    clearTimeout(retry);
    if (state === "unavailable") retry = setTimeout(check, 15_000);
  });
  const visibility = () => {
    if (document.hidden) hiddenAt = Date.now();
    else {
      if (hiddenAt !== undefined && Date.now() - hiddenAt > 60_000) check();
      hiddenAt = undefined;
    }
  };
  const offline = () => { clearTimeout(retry); useSession.setState({ state: "offline" }); };
  document.addEventListener("visibilitychange", visibility);
  window.addEventListener("online", check);
  window.addEventListener("offline", offline);
  check();
  return () => {
    unsubscribe();
    clearTimeout(retry);
    document.removeEventListener("visibilitychange", visibility);
    window.removeEventListener("online", check);
    window.removeEventListener("offline", offline);
  };
}
