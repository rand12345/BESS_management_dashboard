import type { ReactNode } from "react";
import type { Status } from "../../theme";

export function Kpi({ label, value, unit, delta, status }: {
  label: string; value: ReactNode; unit?: string; delta?: ReactNode; status?: Status;
}) {
  return <div className="kpi" data-status={status}>
    <div className="muted">{label}</div>
    <div className="kpi-value">{value} {unit && <small>{unit}</small>}</div>
    {delta != null && <div className="kpi-delta">{delta}</div>}
  </div>;
}
