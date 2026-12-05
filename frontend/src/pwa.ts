import { Workbox } from "workbox-window";
import { usePwaUpdate } from "./pwaUpdate";

export function registerPwa() {
  if (import.meta.env.DEV || !isSecureContext || !("serviceWorker" in navigator)) return;
  const worker = new Workbox("/sw.js");
  let requested = false;
  let reloaded = false;
  worker.addEventListener("waiting", () => usePwaUpdate.setState({ reload: () => {
    if (requested) return;
    requested = true;
    worker.messageSkipWaiting();
  } }));
  navigator.serviceWorker.addEventListener("controllerchange", () => {
    if (requested && !reloaded) { reloaded = true; location.reload(); }
  });
  void worker.register().catch(() => { /* The live app remains usable without installation. */ });
}
