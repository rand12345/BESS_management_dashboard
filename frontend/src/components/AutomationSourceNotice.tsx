import type { Async } from "../hooks";
import type { Role } from "../api";
import Loaded from "./Loaded";

/** Preserve Loaded's failed-poll marker without giving a loader a panel. */
export function AutomationSourceNotice<T>({ state, role, message }: { state: Async<T>; role?: Role; message: string }) {
  if (state.loading && state.data === null) return <span className="muted">Loading automation…</span>;
  return <Loaded state={state} role={role} errorMessage={message}>{() => null}</Loaded>;
}
