import {
  Button,
  Group,
  NumberInput,
  Select,
  Switch,
  Text,
} from "@mantine/core";
import { useEffect, useState } from "react";
import { useStore, canWriteSite } from "../store";
import { api, type FoxessScheduleGroup, type FoxessSettings } from "../api";
import { useAsync } from "../hooks";
import ErrorBoundary from "./ErrorBoundary";
import DeviceTable from "./DeviceTable";
import Loaded from "./Loaded";
import OctopusEventsPanel from "./OctopusEventsPanel";
import SiteDetail from "./SiteDetail";
import OctopusIntegration from "./OctopusIntegration";
import { Sheet } from "./ui/Sheet";
import { schedulerLabel } from "../automation";
import { SITE_TABS, type SiteTab } from "../route";
import { useSwipeTabs } from "../useSwipeTabs";
import {
  emptySchedulerGroup,
  periodLabel,
  schedulerNumberInputValue,
  schedulerOptionalNumber,
  SCHEDULER_WORK_MODES,
  type SchedulerNumberInput,
  validateSchedulerGroup,
} from "../scheduler";

function sameGroup(left: FoxessScheduleGroup, right: FoxessScheduleGroup): boolean {
  return left.start_hour === right.start_hour
    && left.start_minute === right.start_minute
    && left.end_hour === right.end_hour
    && left.end_minute === right.end_minute
    && left.work_mode === right.work_mode
    && left.force_power_w === right.force_power_w
    && left.target_soc_pct === right.target_soc_pct
    && left.min_soc_on_grid_pct === right.min_soc_on_grid_pct
    && left.max_soc_pct === right.max_soc_pct;
}

type SchedulerDraft = Omit<FoxessScheduleGroup,
  | "start_hour"
  | "start_minute"
  | "end_hour"
  | "end_minute"
  | "force_power_w"
  | "target_soc_pct"
  | "min_soc_on_grid_pct"
  | "max_soc_pct"
> & {
  start_hour: SchedulerNumberInput;
  start_minute: SchedulerNumberInput;
  end_hour: SchedulerNumberInput;
  end_minute: SchedulerNumberInput;
  force_power_w: SchedulerNumberInput;
  target_soc_pct: SchedulerNumberInput;
  min_soc_on_grid_pct: SchedulerNumberInput;
  max_soc_pct: SchedulerNumberInput;
};

type SchedulerEdit = {
  original: FoxessScheduleGroup | null;
  index: number | null;
  draft: SchedulerDraft;
};

function SchedulerEditorRow({
  edit,
  disabled,
  onChange,
  onSave,
  onCancel,
}: {
  edit: SchedulerEdit;
  disabled: boolean;
  onChange: (draft: SchedulerDraft) => void;
  onSave: () => void;
  onCancel: () => void;
}) {
  const group = edit.draft;
  const number = (
    label: string,
    value: SchedulerNumberInput,
    min: number,
    max: number,
    set: (next: SchedulerNumberInput) => void,
    forceDisabled = false,
  ) => (
    <NumberInput
      hideControls
      aria-label={label}
      label={label}
      min={min}
      max={max}
      value={value ?? ""}
      clampBehavior="none"
      disabled={disabled || forceDisabled}
      onChange={(next) => set(schedulerNumberInputValue(next))}
    />
  );
  const time = (
    label: string,
    value: SchedulerNumberInput,
    max: number,
    set: (next: SchedulerNumberInput) => void,
  ) => number(label, value, 0, max, set);
  const forceDisabled = group.work_mode !== "ForceCharge" && group.work_mode !== "ForceDischarge";
  return (
    <div className="scheduler-fields">
      <div>{time("Start hour", group.start_hour, 23, (start_hour) => onChange({ ...group, start_hour }))}</div>
      <div>{time("Start minute", group.start_minute, 59, (start_minute) => onChange({ ...group, start_minute }))}</div>
      <div>{time("End hour", group.end_hour, 23, (end_hour) => onChange({ ...group, end_hour }))}</div>
      <div>{time("End minute", group.end_minute, 59, (end_minute) => onChange({ ...group, end_minute }))}</div>
      <div>
        <Select
          label="Work mode"
          aria-label="Scheduler work mode"
          value={group.work_mode}
          disabled={disabled}
          data={SCHEDULER_WORK_MODES}
          onChange={(work_mode) => onChange({ ...group, work_mode: work_mode ?? group.work_mode })}
        />
      </div>
      <div>{number("Force power (W)", group.force_power_w, 0, 30000, (force_power_w) => onChange({ ...group, force_power_w }), forceDisabled)}</div>
      <div>{number("Target SOC (%)", group.target_soc_pct, 10, 100, (target_soc_pct) => onChange({ ...group, target_soc_pct }), forceDisabled)}</div>
      <div>
        {number("Minimum grid SOC (%)", group.min_soc_on_grid_pct, 10, 100, (min_soc_on_grid_pct) => onChange({ ...group, min_soc_on_grid_pct }))}
        {number("Maximum SOC (%)", group.max_soc_pct, 10, 100, (max_soc_pct) => onChange({ ...group, max_soc_pct }))}
      </div>
      <div>
        <Group gap="xs" wrap="nowrap">
          <Button size="compact-xs" disabled={disabled} onClick={onSave}>Save</Button>
          <Button size="compact-xs" variant="subtle" disabled={disabled} onClick={onCancel}>Cancel</Button>
        </Group>
      </div>
    </div>
  );
}

/// Per-site scoped dashboard (drill-down target from Plants / Dashboard). Shows
/// the live energy flow + power chart + battery detail for the site, plus that
/// site's device list. Resolves the live `Site` topology from the WS store.
export default function SiteDashboard({
  siteId,
  tab = "now",
  onTab,
  tabs = SITE_TABS,
}: {
  siteId: string;
  siteName?: string;
  tab?: SiteTab;
  tabs?: readonly SiteTab[];
  onTab?: (tab: SiteTab) => void;
}) {
  const swipe = useSwipeTabs(tab, tabs, onTab);
  const site = useStore((s) => s.sites.find((x) => x.id === siteId));
  const me = useStore((s) => s.me);
  const controlSupported = site?.inverters.some((inverter) => inverter.control_supported) ?? false;
  const canWrite = controlSupported && canWriteSite(me, siteId);
  const devState = useAsync(() => api.plantDevices(siteId), [siteId], siteId);
  // Today's energy figures refresh on a slow cadence; the numbers move slowly.
  const [energyRefresh, setEnergyRefresh] = useState(0);
  useEffect(() => {
    const timer = window.setInterval(() => setEnergyRefresh((value) => value + 1), 60_000);
    return () => window.clearInterval(timer);
  }, [siteId]);
  const energyState = useAsync(() => api.energyToday(siteId), [siteId, energyRefresh], siteId);
  const [displaySettings, setDisplaySettings] = useState<FoxessSettings | null>(null);
  const [writeInFlight, setWriteInFlight] = useState(false);
  const [mutationError, setMutationError] = useState<string | null>(null);
  const [mutationNotice, setMutationNotice] = useState<string | null>(null);
  const [schedulerEdit, setSchedulerEdit] = useState<SchedulerEdit | null>(null);
  const [schedulerRefresh, setSchedulerRefresh] = useState(0);
  useEffect(() => {
    if (!controlSupported || writeInFlight || schedulerEdit) return;
    const timer = window.setInterval(() => setSchedulerRefresh((value) => value + 1), 30_000);
    return () => window.clearInterval(timer);
  }, [siteId, controlSupported, writeInFlight, schedulerEdit]);
  const foxessState = useAsync(
    () => controlSupported ? api.foxessSettings(siteId) : Promise.resolve(null),
    [schedulerRefresh],
    `${siteId}/${controlSupported}`,
  );

  useEffect(() => {
    setDisplaySettings(foxessState.data);
    setSchedulerEdit(null);
  }, [foxessState.data, siteId]);

  useEffect(() => {
    setMutationError(null);
    setMutationNotice(null);
  }, [siteId]);

  function clearMutationFeedback() {
    setMutationError(null);
    setMutationNotice(null);
  }

  async function setSchedulerEnabled(enabled: boolean) {
    const current = displaySettings ?? foxessState.data;
    if (!current) return;
    setWriteInFlight(true);
    setMutationError(null);
    setMutationNotice(null);
    try {
      const result = await api.setFoxessSchedulerEnabled(siteId, enabled);
      if (result.applied) {
        setDisplaySettings({ ...current, scheduler_enabled: enabled });
      } else {
        setMutationNotice("Dry run is enabled for this plant; no request was sent to FoxESS.");
      }
    } catch (error) {
      setMutationError(error instanceof Error ? error.message : String(error));
    } finally {
      setWriteInFlight(false);
    }
  }

  async function deleteSchedulerGroup(group: FoxessScheduleGroup) {
    const current = displaySettings ?? foxessState.data;
    if (!current) return;
    const period = periodLabel(group);
    if (!window.confirm(
      `Delete the ${period} ${group.work_mode} scheduled period?\n\nThis cannot be undone from the dashboard.`,
    )) return;

    setWriteInFlight(true);
    setMutationError(null);
    setMutationNotice(null);
    try {
      const result = await api.deleteFoxessSchedulerGroup(siteId, group);
      if (result.applied) {
        setDisplaySettings({
          ...current,
          default_filler_group_present: false,
          groups: current.groups.filter((candidate) => !sameGroup(candidate, group)),
        });
      } else {
        setMutationNotice("Dry run is enabled for this plant; no request was sent to FoxESS.");
      }
    } catch (error) {
      setMutationError(error instanceof Error ? error.message : String(error));
    } finally {
      setWriteInFlight(false);
    }
  }

  async function saveSchedulerGroup() {
    clearMutationFeedback();
    const current = displaySettings ?? foxessState.data;
    if (!current || !schedulerEdit) return;
    const {
      start_hour,
      start_minute,
      end_hour,
      end_minute,
      ...scheduleFields
    } = schedulerEdit.draft;
    const startHour = schedulerOptionalNumber(start_hour);
    const startMinute = schedulerOptionalNumber(start_minute);
    const endHour = schedulerOptionalNumber(end_hour);
    const endMinute = schedulerOptionalNumber(end_minute);
    if (
      startHour === null
      || startMinute === null
      || endHour === null
      || endMinute === null
    ) {
      setMutationError("Start and end times are required.");
      return;
    }
    const draft: FoxessScheduleGroup = {
      ...scheduleFields,
      force_power_w: schedulerOptionalNumber(scheduleFields.force_power_w),
      target_soc_pct: schedulerOptionalNumber(scheduleFields.target_soc_pct),
      min_soc_on_grid_pct: schedulerOptionalNumber(scheduleFields.min_soc_on_grid_pct),
      max_soc_pct: schedulerOptionalNumber(scheduleFields.max_soc_pct),
      start_hour: startHour,
      start_minute: startMinute,
      end_hour: endHour,
      end_minute: endMinute,
    };
    const validationError = validateSchedulerGroup(draft);
    if (validationError) {
      setMutationError(validationError);
      return;
    }
    setWriteInFlight(true);
    setMutationError(null);
    setMutationNotice(null);
    try {
      const result = await api.upsertFoxessSchedulerGroup(
        siteId,
        schedulerEdit.original,
        draft,
      );
      if (result.applied) {
        const savedDraft = { ...draft, temporary: false };
        setDisplaySettings({
          ...current,
          default_filler_group_present: false,
          groups: schedulerEdit.index === null
            ? [...current.groups, savedDraft]
            : current.groups.map((group, index) => index === schedulerEdit.index ? savedDraft : group),
        });
        setSchedulerEdit(null);
      } else {
        setMutationNotice("Dry run is enabled for this plant; no request was sent to FoxESS.");
      }
    } catch (error) {
      setMutationError(error instanceof Error ? error.message : String(error));
    } finally {
      setWriteInFlight(false);
    }
  }

  const settings = controlSupported ? displaySettings ?? foxessState.data : null;
  useEffect(() => {
    if (schedulerEdit?.original && settings && !settings.groups.some((group) => sameGroup(group, schedulerEdit.original!))) {
      setSchedulerEdit(null);
    }
  }, [settings, schedulerEdit]);
  const validationMessage = mutationError != null && /^(Start and end times are required\.|(?:start_hour|end_hour|start_minute|end_minute|fd_pwr|fd_soc|min_soc_on_grid|max_soc) must be |start must be before end|work_mode must be one of|min_soc_on_grid must not exceed)/.test(mutationError);
  const mutationMessage = me?.role === "admin" || validationMessage ? mutationError : "Scheduler changes are temporarily unavailable.";
  const schedulerControls = !controlSupported
    ? <Text size="sm" c="dimmed">Scheduler controls unavailable</Text>
    : <div className="scheduler-settings">
    <Loaded state={foxessState} role={me?.role} errorMessage="Scheduler settings are temporarily unavailable.">
      {() => <>
        <Group gap="xs" className="scheduler-settings-row">
          <Text size="sm">Work mode {settings?.work_mode}</Text>
          {canWrite ? <Switch checked={settings?.scheduler_enabled ?? false} disabled={writeInFlight}
            label="Mode scheduler" aria-label="Enable Mode Scheduler"
            onChange={(event) => void setSchedulerEnabled(event.currentTarget.checked)} />
            : <Text size="sm">Scheduler {settings?.scheduler_enabled ? "on" : "off"}</Text>}
          {canWrite && <Button size="compact-sm" disabled={writeInFlight || schedulerEdit !== null}
            onClick={() => { clearMutationFeedback(); setSchedulerEdit({ original: null, index: null, draft: emptySchedulerGroup() }); }}>Add group</Button>}
        </Group>
        {!canWrite && <Text size="xs" c="dimmed">Read-only.</Text>}
      </>}
    </Loaded>
    {mutationError && <Text role="alert" c="red" size="sm">{mutationMessage}</Text>}
    {mutationNotice && <Text role="status" c="orange" size="sm">{mutationNotice}</Text>}
    {settings?.default_filler_group_present && <Text c="orange" size="xs">
      Saving any scheduler change will remove the inverter&apos;s default 00:00–23:59 entry.
    </Text>}
  </div>;

  return (
    <div className="site-swipe" ref={swipe.surface}>
    <div className="site-fitted" ref={swipe.content}>
      {(tab === "now" || tab === "history") && (site ? (
        <ErrorBoundary key={site.id}><SiteDetail key={site.id} site={site} tab={tab}
          timezone={energyState.data?.timezone} energy={energyState} settings={settings} onTab={onTab} /></ErrorBoundary>
      ) : <Text c="dimmed">Waiting for live topology…</Text>)}
      {tab === "automation" && <ErrorBoundary key={`automation-${siteId}`}>
        <OctopusEventsPanel siteId={siteId} settings={settings} timezone={energyState.data?.timezone} schedulerControls={schedulerControls}
          onEditGroup={canWrite && !writeInFlight && schedulerEdit === null ? (group, index) => { clearMutationFeedback(); setSchedulerEdit({
            original: group, index, draft: { ...group, temporary: false },
          }); } : undefined} />
        {canWrite && <Sheet opened={schedulerEdit !== null} onClose={() => { if (!writeInFlight) setSchedulerEdit(null); }} title="Scheduler group">
          {schedulerEdit && <>
            <Text size="sm" mb="xs">{schedulerLabel(schedulerEdit.draft as FoxessScheduleGroup)}</Text>
            <SchedulerEditorRow edit={schedulerEdit} disabled={writeInFlight}
              onChange={(draft) => { clearMutationFeedback(); setSchedulerEdit({ ...schedulerEdit, draft }); }}
              onSave={() => void saveSchedulerGroup()}
              onCancel={() => { clearMutationFeedback(); setSchedulerEdit(null); }} />
            {schedulerEdit.original && <Button color="red" variant="subtle" disabled={writeInFlight}
              onClick={() => void deleteSchedulerGroup(schedulerEdit.original!)}>Delete group</Button>}
            {mutationError && <Text role="alert" c="red" size="sm">{mutationMessage}</Text>}
            {mutationNotice && <Text role="status" c="orange" size="sm">{mutationNotice}</Text>}
          </>}
        </Sheet>}
      </ErrorBoundary>}

      {tab === "octopus" && <OctopusIntegration key={siteId} siteId={siteId} />}
      {tab === "devices" && <Loaded state={devState} role={me?.role} errorMessage="Devices are temporarily unavailable.">
        {(devices) => <DeviceTable devices={devices} />}
      </Loaded>}
    </div>
    </div>
  );
}
