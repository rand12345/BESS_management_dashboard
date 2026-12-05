import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { IconChevronLeft, IconChevronRight } from "@tabler/icons-react";

export function pageSizeForHeight(height: number, rowHeight: number, reservedHeight = 56): number {
  return Math.max(1, Math.floor((Math.max(0, height) - Math.max(0, reservedHeight)) / Math.max(1, rowHeight)));
}

export function pageRange(total: number, page: number, pageSize: number) {
  const size = Math.max(1, Math.floor(pageSize));
  const pages = Math.max(1, Math.ceil(total / size));
  const current = Math.min(pages - 1, Math.max(0, page));
  const start = total === 0 ? 0 : current * size + 1;
  const end = Math.min(total, (current + 1) * size);
  return { page: current, pages, start, end, text: `${start}–${end} of ${total}` };
}

export function availableListHeight(element: HTMLElement): number {
  const parent = element.parentElement;
  if (!parent) return 0;
  const style = getComputedStyle(parent);
  const number = (value: string) => parseFloat(value) || 0;
  const siblings = Array.from(parent.children).filter((child) => child !== element && getComputedStyle(child).display !== "none");
  const occupied = siblings.reduce((height, child) => {
    const css = getComputedStyle(child);
    return height + child.getBoundingClientRect().height + number(css.marginTop) + number(css.marginBottom);
  }, 0);
  return Math.max(0, parent.getBoundingClientRect().height - occupied - siblings.length * number(style.rowGap)
    - number(style.paddingTop) - number(style.paddingBottom) - number(style.borderTopWidth) - number(style.borderBottomWidth));
}

export function usePagedList<T>(items: readonly T[], rowHeight: number, reservedHeight = 56, identity?: unknown, compactRowHeight?: number) {
  const ref = useRef<HTMLDivElement>(null);
  const [height, setHeight] = useState(0);
  const [page, setPage] = useState(0);
  useLayoutEffect(() => {
    const element = ref.current;
    if (!element) return;
    let disposed = false;
    const measure = () => { if (!disposed) setHeight(availableListHeight(element)); };
    measure();
    const observer = new ResizeObserver(measure);
    if (element.parentElement) {
      observer.observe(element.parentElement);
      for (const sibling of element.parentElement.children) if (sibling !== element) observer.observe(sibling);
    }
    window.addEventListener("resize", measure);
    window.visualViewport?.addEventListener("resize", measure);
    void document.fonts?.ready.then(measure);
    return () => {
      disposed = true;
      observer.disconnect();
      window.removeEventListener("resize", measure);
      window.visualViewport?.removeEventListener("resize", measure);
    };
  }, []);
  useEffect(() => setPage(0), [identity]);
  const effectiveRowHeight = compactRowHeight && height > 0 && items.length * rowHeight + reservedHeight > height ? compactRowHeight : rowHeight;
  const pageSize = height > 0 ? pageSizeForHeight(height, effectiveRowHeight, reservedHeight) : Math.max(1, items.length);
  const range = pageRange(items.length, page, pageSize);
  useEffect(() => setPage(range.page), [range.page]);
  return { ref, items: items.slice(range.page * pageSize, (range.page + 1) * pageSize),
    page: range.page, pageSize, total: items.length, setPage, rowHeight: effectiveRowHeight };
}

export function Pager({ total, page, pageSize, onChange }: {
  total: number; page: number; pageSize: number; onChange: (page: number) => void;
}) {
  const range = pageRange(total, page, pageSize);
  return <nav className="pager" aria-label="Pagination" onKeyDown={(event) => {
    if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
      event.preventDefault();
      onChange(Math.max(0, Math.min(range.pages - 1, range.page + (event.key === "ArrowLeft" ? -1 : 1))));
    }
  }}>
    <span aria-live="polite">{range.text}</span>
    <button type="button" aria-label="Previous page" disabled={range.page === 0} onClick={() => onChange(range.page - 1)}>
      <IconChevronLeft aria-hidden="true" />
    </button>
    <button type="button" aria-label="Next page" disabled={range.page >= range.pages - 1} onClick={() => onChange(range.page + 1)}>
      <IconChevronRight aria-hidden="true" />
    </button>
  </nav>;
}
