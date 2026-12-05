import { IconClock, IconRefresh, IconZoomOut } from "@tabler/icons-react";
import { useEffect, useState } from "react";
import {
  ActionIcon, Button, Group, SegmentedControl, Select, Stack, Text, TextInput,
} from "@mantine/core";
import { Sheet } from "./ui/Sheet";
import { Pager } from "./ui/Pager";
import { DateTimePicker } from "@mantine/dates";
import { parseTimeExpr, QUICK_RANGES, rangeLabel, resolveRange, zoomOut, type TimeRange } from "../timeRange";

export function TimeRangeControl(props: {
  value: TimeRange;
  onChange: (r: TimeRange) => void;
  refreshMs: number | null;
  onRefreshChange: (ms: number | null) => void;
  onRefresh: () => void;
}): JSX.Element {
  const { value, onChange, refreshMs, onRefreshChange, onRefresh } = props;
  const [mode, setMode] = useState("quick");
  const [quickPage, setQuickPage] = useState(0);
  const [opened, setOpened] = useState(false);
  const [filter, setFilter] = useState("");
  const [relativeFrom, setRelativeFrom] = useState("now-6h");
  const [relativeTo, setRelativeTo] = useState("now");
  const [absoluteFrom, setAbsoluteFrom] = useState<Date | null>(null);
  const [absoluteTo, setAbsoluteTo] = useState<Date | null>(null);
  const [relativeError, setRelativeError] = useState<string | null>(null);
  const [absoluteError, setAbsoluteError] = useState<string | null>(null);

  useEffect(() => {
    if (refreshMs === null) return;
    const timer = window.setInterval(onRefresh, refreshMs);
    return () => window.clearInterval(timer);
  }, [refreshMs, onRefresh]);

  function changeOpened(next: boolean) {
    if (next) {
      const bounds = resolveRange(value);
      setRelativeFrom(value.kind === "relative" ? value.from : "now-6h");
      setRelativeTo(value.kind === "relative" ? value.to : "now");
      setAbsoluteFrom(new Date(bounds.from));
      setAbsoluteTo(new Date(bounds.to));
      setFilter("");
      setRelativeError(null);
      setAbsoluteError(null);
    }
    setOpened(next);
  }

  function commit(next: TimeRange) {
    onChange(next);
    setOpened(false);
  }

  function applyRelative() {
    try {
      const now = Date.now();
      parseTimeExpr(relativeFrom, now);
      parseTimeExpr(relativeTo, now);
      const next: TimeRange = { kind: "relative", from: relativeFrom, to: relativeTo };
      resolveRange(next, now);
      commit(next);
    } catch (error) {
      setRelativeError(error instanceof Error ? error.message : "Invalid relative range.");
    }
  }

  function applyAbsolute() {
    try {
      if (!absoluteFrom || !absoluteTo) throw new Error("Choose both From and To dates.");
      const next: TimeRange = { kind: "absolute", from: absoluteFrom.getTime(), to: absoluteTo.getTime() };
      const now = Date.now();
      resolveRange(next, now);
      if (next.to > now) throw new Error("To must not be in the future.");
      commit(next);
    } catch (error) {
      setAbsoluteError(error instanceof Error ? error.message : "Invalid absolute range.");
    }
  }

  return (
    <Group gap="xs" data-no-swipe>
      <Button size="xs" variant="default" leftSection={<IconClock size={18} aria-hidden="true" />}
        className="range-trigger" onClick={() => changeOpened(!opened)} aria-expanded={opened}>{rangeLabel(value)}</Button>
      <Sheet opened={opened} onClose={() => changeOpened(false)} title="History range">
        <SegmentedControl aria-label="Range type" value={mode} onChange={setMode} data={[
          { value: "quick", label: "Quick" }, { value: "relative", label: "Relative" }, { value: "absolute", label: "Absolute" }]} />
        {mode === "quick" && <Stack gap="xs">
          <TextInput size="xs" placeholder="Filter ranges" aria-label="Filter quick ranges" value={filter}
            onChange={(event) => { setFilter(event.currentTarget.value); setQuickPage(0); }} />
          {QUICK_RANGES.filter(({ label }) => label.toLowerCase().includes(filter.toLowerCase())).slice(quickPage * 5, quickPage * 5 + 5).map((quick) =>
            <Button key={quick.label} size="xs" variant="subtle" justify="start" onClick={() => commit(quick.range)}>{quick.label}</Button>)}
          {!QUICK_RANGES.some(({ label }) => label.toLowerCase().includes(filter.toLowerCase())) && <Text size="xs" c="dimmed">No matching ranges.</Text>}
          <Pager total={QUICK_RANGES.filter(({ label }) => label.toLowerCase().includes(filter.toLowerCase())).length} page={quickPage} pageSize={5} onChange={setQuickPage} />
        </Stack>}
        {mode === "relative" && <Stack gap="xs">
          <TextInput size="xs" label="From" value={relativeFrom} onChange={(event) => { setRelativeFrom(event.currentTarget.value); setRelativeError(null); }} />
          <TextInput size="xs" label="To" value={relativeTo} onChange={(event) => { setRelativeTo(event.currentTarget.value); setRelativeError(null); }} />
          {relativeError && <Text size="xs" c="red" role="alert">{relativeError}</Text>}
          <Button size="xs" onClick={applyRelative}>Apply relative range</Button>
        </Stack>}
        {mode === "absolute" && <Stack gap="xs">
          <DateTimePicker size="xs" label="From" value={absoluteFrom} maxDate={new Date()}
            valueFormat="D MMM YYYY HH:mm:ss" withSeconds popoverProps={{ withinPortal: true }}
            onChange={(date) => { setAbsoluteFrom(date); setAbsoluteError(null); }} />
          <DateTimePicker size="xs" label="To" value={absoluteTo} maxDate={new Date()}
            valueFormat="D MMM YYYY HH:mm:ss" withSeconds popoverProps={{ withinPortal: true }}
            onChange={(date) => { setAbsoluteTo(date); setAbsoluteError(null); }} />
          {absoluteError && <Text size="xs" c="red" role="alert">{absoluteError}</Text>}
          <Button size="xs" onClick={applyAbsolute}>Apply absolute range</Button>
        </Stack>}
      </Sheet>
      <Select size="xs" w={90} aria-label="Auto-refresh interval" allowDeselect={false}
        value={refreshMs === null ? "off" : String(refreshMs)}
        onChange={(next) => onRefreshChange(next === null || next === "off" ? null : Number(next))}
        data={[
          { value: "off", label: "Off" }, { value: "10000", label: "10s" },
          { value: "30000", label: "30s" }, { value: "60000", label: "1m" },
          { value: "300000", label: "5m" }, { value: "900000", label: "15m" },
        ]} />
      <ActionIcon size="sm" variant="default" aria-label="Refresh history" title="Refresh history" onClick={onRefresh}><IconRefresh size={18} aria-hidden="true" /></ActionIcon>
      <ActionIcon size="sm" variant="default" aria-label="Zoom out" title="Zoom out" onClick={() => onChange(zoomOut(value))}><IconZoomOut size={18} aria-hidden="true" /></ActionIcon>
    </Group>
  );
}
