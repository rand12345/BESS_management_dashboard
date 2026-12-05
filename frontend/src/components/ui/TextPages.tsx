import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { Pager } from "./Pager";

/** Measure wrapped text against the remaining sheet height, including newlines. */
export function TextPages({ text }: { text: string }) {
  const ref = useRef<HTMLDivElement>(null);
  const [pages, setPages] = useState<string[]>([""]);
  const [page, setPage] = useState(0);
  useEffect(() => setPage(0), [text]);
  useLayoutEffect(() => {
    const region = ref.current;
    if (!region) return;
    const measure = () => {
      if (!region.clientWidth || !region.clientHeight) return;
      const probe = document.createElement("p");
      Object.assign(probe.style, { position: "fixed", visibility: "hidden", margin: "0", top: "0", left: "0", width: `${region.clientWidth}px` });
      region.appendChild(probe);
      const characters = Array.from(text);
      const next: string[] = [];
      try {
        for (let start = 0; start < characters.length;) {
          let low = 1, high = characters.length - start, fit = 1;
          while (low <= high) {
            const size = Math.floor((low + high) / 2);
            probe.textContent = characters.slice(start, start + size).join("");
            if (probe.getBoundingClientRect().height <= region.clientHeight) { fit = size; low = size + 1; }
            else high = size - 1;
          }
          next.push(characters.slice(start, start + fit).join("")); start += fit;
        }
      } finally { probe.remove(); }
      setPages(next.length ? next : [""]);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(region);
    return () => observer.disconnect();
  }, [text]);
  const current = Math.min(page, pages.length - 1);
  return <div className="text-pages"><div ref={ref} className="text-page"><p>{pages[current]}</p></div>
    <Pager total={pages.length} page={current} pageSize={1} onChange={setPage} />
  </div>;
}
