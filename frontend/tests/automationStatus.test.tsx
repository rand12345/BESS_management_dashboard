import { MantineProvider } from "@mantine/core";
import { cleanup, fireEvent, render, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { OctopusEventsResult } from "../src/api";
import { AutomationStatus } from "../src/components/AutomationStatus";

beforeEach(() => {
  vi.stubGlobal("matchMedia", () => ({
    matches: false, addListener() {}, removeListener() {}, addEventListener() {}, removeEventListener() {},
  }));
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

it.each([
  { armed: false, tripped: false, label: "Off", status: "idle" },
  { armed: true, tripped: false, label: "Armed", status: "generation" },
  { armed: false, tripped: true, label: "Tripped at 12:34", status: "fault" },
  { armed: true, tripped: true, label: "Tripped at 12:34", status: "fault" },
])("shows $label for armed=$armed and tripped=$tripped", ({ armed, tripped, label, status }) => {
  const result: Extract<OctopusEventsResult, { status: "ready" }> = {
    status: "ready", provider: "octopus", control_supported: true, timezone: "Etc/UTC",
    dry_run: true, auto_join: false, credits: null, events: [],
    money_breaker: {
      armed, tripped, reason: tripped ? "Paid import limit exceeded" : null,
      tripped_at_ms: tripped ? Date.UTC(2026, 0, 1, 12, 34) : null,
      paid_kwh: 0, paid_cost_gbp: 0, meter_source: null,
    },
  };
  const onResetBreaker = vi.fn();
  const view = render(<MantineProvider env="test"><AutomationStatus
    result={result} admin canWrite onResetBreaker={onResetBreaker}
  /></MantineProvider>);
  const tile = within(view.getByLabelText(/^Money protection:/));
  expect(tile.getByText(label).getAttribute("data-status")).toBe(status);
  if (tripped) {
    fireEvent.click(tile.getByRole("button", { name: "Reset breaker" }));
    expect(onResetBreaker).toHaveBeenCalledOnce();
    for (const [admin, canWrite] of [[true, false], [false, true]]) {
      view.rerender(<MantineProvider env="test"><AutomationStatus
        result={result} admin={admin} canWrite={canWrite} onResetBreaker={onResetBreaker}
      /></MantineProvider>);
      expect(tile.queryByRole("button", { name: "Reset breaker" })).toBeNull();
    }
  } else {
    expect(tile.queryByRole("button", { name: "Reset breaker" })).toBeNull();
  }
});
