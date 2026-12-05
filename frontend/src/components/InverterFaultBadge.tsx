import { Badge, Tooltip } from "@mantine/core";
import type { Telemetry } from "../types";

// Values an inverter uses to mean "no fault". Mirrors the backend's
// `is_no_fault_text` in domain/telemetry.rs.
const NO_FAULT = new Set(["", "0", "-", "--", "none", "null", "normal", "no fault", "nofault", "ok"]);

/** The active inverter fault text, or null when there is none. */
export function activeFault(t: Telemetry): string | null {
  const text = t.status?.currentFault?.trim() ?? "";
  if (!NO_FAULT.has(text.toLowerCase())) return text;
  const count = Number(t.status?.currentFaultCount);
  return Number.isFinite(count) && count > 0 ? `${count} active fault(s)` : null;
}

/** Red badge shown while the inverter itself reports a fault. */
export default function InverterFaultBadge({ t }: { t: Telemetry }) {
  const fault = activeFault(t);
  if (!fault) return null;
  return (
    <Tooltip multiline w={240} withArrow label={`Inverter fault: ${fault}`}>
      <Badge color="red" variant="filled" maw={140}>
        Fault {fault}
      </Badge>
    </Tooltip>
  );
}
