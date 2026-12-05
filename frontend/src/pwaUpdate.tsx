import { create } from "zustand";

export const usePwaUpdate = create<{ reload: (() => void) | null }>(() => ({ reload: null }));

export function PwaUpdatePrompt() {
  const reload = usePwaUpdate((s) => s.reload);
  return reload ? <aside className="pwa-update" role="status">
    New version available — <button type="button" onClick={reload}>Reload</button>
  </aside> : null;
}
