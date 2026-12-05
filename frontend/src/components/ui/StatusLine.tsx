import { IconAlertTriangle, IconCircleCheck, IconCircleX, IconInfoCircle } from "@tabler/icons-react";
import type { Status } from "../../theme";

export function StatusLine({ children, severity = "idle" }: { children: string; severity?: Status }) {
  const Icon = severity === "fault" ? IconCircleX : severity === "attention" ? IconAlertTriangle
    : severity === "generation" || severity === "export" ? IconCircleCheck : IconInfoCircle;
  return <p className="status-line" data-status={severity} role="status">
    <Icon size={20} aria-hidden="true" /><span className="sr-only">{severity}: </span>{children}
  </p>;
}
