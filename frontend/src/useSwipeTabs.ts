import { useEffect, useRef } from "react";
import type { SiteTab } from "./route";
import { lockSwipeAxis, swipeResult, swipeStartAllowed, type SwipeAxis } from "./swipeMath";

const controls = 'input,textarea,select,[contenteditable],[role="slider"],[role="switch"],.mantine-Switch-root,[data-no-swipe],.time-series,.history-chart,.chart-link';
const overlays = '.mantine-Modal-content,.mantine-Drawer-content,.mantine-Menu-dropdown,.mantine-Popover-dropdown';
const selectedText = () => Boolean(window.getSelection()?.toString());
const overlayOpen = () => [...document.querySelectorAll<HTMLElement>(overlays)]
  .some((element) => element.getClientRects().length > 0 && getComputedStyle(element).visibility !== "hidden");

function excluded(target: EventTarget | null, surface: HTMLElement): boolean {
  if (!(target instanceof Element) || target.closest(controls)) return true;
  for (let element: Element | null = target; element; element = element.parentElement) {
    if (element.scrollWidth > element.clientWidth && /^(auto|scroll)$/.test(getComputedStyle(element).overflowX)) return true;
    if (element === surface) break;
  }
  return false;
}

/** Touch-only enhancement. The visible bottom bar is the breakpoint authority. */
export function useSwipeTabs(tab: SiteTab, tabs: readonly SiteTab[], onTab?: (tab: SiteTab) => void) {
  const surface = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const root = surface.current, body = content.current;
    if (!root || !body || !onTab) return;
    let gesture: { id: number; x: number; y: number; started: number; axis: SwipeAxis } | null = null;
    let frame = 0, timer = 0, busy = false;
    const reduced = window.matchMedia("(prefers-reduced-motion: reduce)");
    const mobile = () => {
      const bar = document.querySelector(".app-bottom");
      return Boolean(bar && getComputedStyle(bar).display !== "none");
    };
    const paint = (x: number) => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => { body.style.transform = x ? `translate3d(${x}px,0,0)` : ""; });
    };
    const clear = () => {
      gesture = null;
      cancelAnimationFrame(frame);
      window.clearTimeout(timer);
      body.style.transform = "";
      body.style.transition = "";
      busy = false;
    };
    const snap = () => {
      gesture = null;
      cancelAnimationFrame(frame);
      body.style.transition = reduced.matches ? "" : "transform 200ms ease-out";
      body.style.transform = "";
      busy = true;
      timer = window.setTimeout(clear, reduced.matches ? 0 : 200);
    };
    const blocked = () => !mobile() || selectedText() || overlayOpen();
    const down = (event: PointerEvent) => {
      if (gesture || !event.isPrimary) { if (gesture) snap(); return; }
      if (busy || event.pointerType !== "touch" || blocked()
        || !swipeStartAllowed(event.clientX, window.innerWidth) || excluded(event.target, root)) return;
      gesture = { id: event.pointerId, x: event.clientX, y: event.clientY, started: event.timeStamp, axis: "pending" };
      body.style.transition = "";
    };
    const move = (event: PointerEvent) => {
      if (!gesture || event.pointerId !== gesture.id) return;
      if (blocked() || excluded(event.target, root)) { snap(); return; }
      const dx = event.clientX - gesture.x, dy = event.clientY - gesture.y;
      gesture.axis = lockSwipeAxis(gesture.axis, dx, dy);
      if (gesture.axis === "vertical") { snap(); return; }
      const result = swipeResult({ axis: gesture.axis, dx, dy, elapsed: event.timeStamp - gesture.started,
        index: tabs.indexOf(tab), count: tabs.length, width: root.clientWidth, reducedMotion: reduced.matches });
      paint(result.translation);
    };
    const up = (event: PointerEvent) => {
      if (!gesture || event.pointerId !== gesture.id) return;
      if (blocked() || excluded(event.target, root)) { snap(); return; }
      const dx = event.clientX - gesture.x, dy = event.clientY - gesture.y;
      const result = swipeResult({ axis: lockSwipeAxis(gesture.axis, dx, dy), dx, dy,
        elapsed: event.timeStamp - gesture.started, index: tabs.indexOf(tab), count: tabs.length,
        width: root.clientWidth, reducedMotion: reduced.matches });
      gesture = null;
      if (result.next === tabs.indexOf(tab)) { snap(); return; }
      cancelAnimationFrame(frame);
      if (!result.duration) { clear(); onTab(tabs[result.next]); return; }
      busy = true;
      body.style.transition = `transform ${result.duration}ms ease-out`;
      body.style.transform = `translate3d(${Math.sign(dx) * root.clientWidth * 0.3}px,0,0)`;
      timer = window.setTimeout(() => { clear(); onTab(tabs[result.next]); }, result.duration);
    };
    const cancel = () => { if (gesture) snap(); };
    const selection = () => { if (selectedText()) cancel(); };
    // No preventDefault: native vertical pan and pinch zoom retain control.
    root.addEventListener("pointerdown", down, { passive: true });
    window.addEventListener("pointermove", move, { passive: true });
    window.addEventListener("pointerup", up, { passive: true });
    window.addEventListener("pointercancel", cancel, { passive: true });
    window.addEventListener("resize", clear, { passive: true });
    document.addEventListener("selectionchange", selection);
    reduced.addEventListener("change", clear);
    return () => {
      clear();
      root.removeEventListener("pointerdown", down);
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", cancel);
      window.removeEventListener("resize", clear);
      document.removeEventListener("selectionchange", selection);
      reduced.removeEventListener("change", clear);
    };
  }, [tab, tabs, onTab]);
  return { surface, content };
}
