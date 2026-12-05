import type { ReactNode } from "react";

export function Section({ title, action, children }: { title: string; action?: ReactNode; children: ReactNode }) {
  return <section className="section" aria-label={title}>
    <div className="section-heading"><h2>{title}</h2>{action}</div>
    {children}
  </section>;
}
