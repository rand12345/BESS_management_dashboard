import { siteTimeZone } from "./timezone";

export type Instance = { demo: boolean; auth_mode: "open" | "network"; open_access_warning: boolean };
export type Role = "admin" | "site_owner" | "read_only";
export type Me = { role: Role; email: string | null; sites: string[]; ingress: string };

export type Plant = {
  id: string;
  name: string;
  status: string | null;
  country: string;
  city: string;
  commissioned: string;
  system_size_kwp: number | null;
  today_yield_kwh: number | null;
  total_yield_kwh: number | null;
  inverter_count: number;
};

export type Device = {
  id: string;
  plant: string; // owning site id; "" when orphaned
  name: string;
  sn: string;
  category: string; // Inverter | Battery | Meter | DataLogger | Accessory
  soc_pct: number | null;
  communication: string; // online | offline
  grid: string | null; // on_grid | off_grid
  status: string;
  assigned: boolean; // false = orphaned (no site)
  control_supported?: boolean;
  parent_inverter?: string; // batteries: parent inverter id
};

export type AlertSeverity = "info" | "warning" | "fault";

export type Alert = {
  id: string;
  plant: string;
  device_sn: string;
  severity: AlertSeverity;
  code: string;
  message: string;
  recorded_at: number;
  active: boolean;
};

export type AlertFilters = {
  site?: string;
  severity?: AlertSeverity;
  active?: boolean;
  from_ms?: number;
  to_ms?: number;
};

export type AlertsResult =
  | { status: "ready"; alerts: Alert[] }
  | { status: "not_configured" }
  | { status: "upstream_error"; message: string };

export type HistoryPoint = { t: number; v: Array<number | null> };

export type HistoryResult =
  | { status: "ready"; points: HistoryPoint[] }
  | { status: "not_configured" }
  | { status: "upstream_error"; message: string };

export type HistoryRequest = {
  site: string;
  battery?: string;
  fields: string[];
  from_ms: number;
  to_ms: number;
  window_s: number;
};

export type FieldStats = {
  classification: "cumulative" | "instantaneous";
  unit: string;
  /** Present only for a verified monotonic cumulative counter. */
  delta: number | null;
  min: number | null;
  max: number | null;
  mean: number | null;
  last: number | null;
  count: number;
};

export type PlantReport = {
  plant: string;
  from_ms: number;
  to_ms: number;
  stats: Record<string, FieldStats>;
  alert_counts: Record<string, number>;
  narrative: string | null;
};

export type ReportResult =
  | { status: "ready"; report: PlantReport }
  | { status: "not_configured" }
  | { status: "upstream_error"; message: string };

export type FoxessScheduleGroup = {
  start_hour: number;
  start_minute: number;
  end_hour: number;
  end_minute: number;
  work_mode: string;
  force_power_w: number | null;
  target_soc_pct: number | null;
  min_soc_on_grid_pct: number | null;
  max_soc_pct: number | null;
  /** Receipt-owned Octopus group; it repeats daily until same-day cleanup. */
  temporary: boolean;
};

export type FoxessSettings = {
  work_mode: string;
  scheduler_enabled: boolean;
  max_group_count: number;
  default_filler_group_present: boolean;
  groups: FoxessScheduleGroup[];
};

type SchedulerMutationResponse = { applied: boolean };

export type OctopusEventKind =
  | "free_electricity"
  | "saving_session_turn_down"
  | "saving_session_turn_up"
  | "weekend_happy_hour"
  | "import_incentive"
  | "export_incentive"
  | "demand_turn_down"
  | "demand_turn_up";

export type OctopusRefusal = {
  operation: "join" | "book";
  code: string;
  message: string;
  first_ms: number;
  last_ms: number;
  attempts: number;
};

export type OctopusCapacityStatus = "available" | "low" | "full" | "unknown";

export type OctopusScheduleIntent =
  | {
      type: "no_action";
      kind: OctopusEventKind;
    }
  | {
      type: "group";
      start_hour: number;
      start_minute: number;
      end_hour: number;
      end_minute: number;
      work_mode: "SelfUse" | "Feedin" | "Backup" | "ForceCharge" | "ForceDischarge";
      fd_pwr: number | null;
      fd_soc: number | null;
      min_soc_on_grid: number | null;
      max_soc: number | null;
    };

export type OctopusEvent = {
  code: string;
  name: string;
  start_ms: number;
  end_ms: number;
  kind: OctopusEventKind;
  joined: boolean;
  octopus_confirmed: boolean;
  provider: string;
  upstream_confirmed: boolean;
  capacity_status: OctopusCapacityStatus;
  reward_points_per_kwh: number | null;
  /** The one retained historical event, never an action about to run. */
  finished: boolean;
  intended_action: OctopusScheduleIntent | null;
  /** Planned group intent; dry-run and safety guards still apply. */
  will_change_inverter?: boolean;
  intent_error?: string;
  refusal?: OctopusRefusal;
  write_failure?: string;
};

export type OctopusEventsResult =
  | { status: "not_configured" }
  | { status: "upstream_error"; message: string }
  | {
      status: "ready";
      provider: string;
      control_supported: boolean;
      timezone: string;
      credits: { token_balance: number; updated_at_ms: number } | null;
      events: OctopusEvent[];
      /** Site policy: false means a planned action really is written to the inverter. */
      dry_run: boolean;
      /** Site policy: false means no session is ever joined on the owner's behalf. */
      auto_join: boolean;
      /** Report-only: another actor removed one of its own scheduler groups. */
      scheduler_wipe_warnings?: string[];
      policy_warnings?: string[];
      policy_notices?: string[];
      money_breaker: MoneyBreakerStatus;
    };

export type MoneyBreakerStatus = {
  armed: boolean;
  tripped: boolean;
  reason: string | null;
  tripped_at_ms: number | null;
  paid_kwh: number;
  paid_cost_gbp: number;
  meter_source: "grid_consumption" | "grid_consumption_power" | null;
};

export type AxleDirection = "import" | "export";

export type AxleEventState = "upcoming" | "active" | "ended";

export type AxleEvent = {
  start_ms: number;
  end_ms: number;
  direction: AxleDirection;
  opted_out: boolean;
  state: AxleEventState;
  updated_at_ms: number | null;
};

export type AxleEventsResponse = {
  configured: boolean;
  events: AxleEvent[];
  error: string | null;
};

export type SiteEnergyToday = {
  site: string;
  timezone: string;
  day_start_ms: number;
  as_of_ms: number;
  grid_consumption_kwh: number | null;
  solar_generation_kwh: number | null;
  inverter_generation_kwh: number | null;
  fault_count: number;
};

async function get<T>(path: string): Promise<T> {
  const r = await fetch(path);
  if (!r.ok) throw new Error(`${path} → ${r.status}`);
  return r.json() as Promise<T>;
}

async function write<T>(path: string, init: RequestInit): Promise<T> {
  const r = await fetch(path, init);
  if (!r.ok) {
    const detail = (await r.text()).trim();
    throw new Error(detail || `${path} → ${r.status}`);
  }
  return r.json() as Promise<T>;
}

async function getOctopusEvents(id: string): Promise<OctopusEventsResult> {
  const path = `/api/plants/${encodeURIComponent(id)}/octopus/events?allow_unconfigured=true`;
  const r = await fetch(path);
  if (r.status === 204 || r.status === 501) return { status: "not_configured" };
  if (r.status === 503) {
    const message = (await r.text()).trim();
    return {
      status: "upstream_error",
      message: message || "The latest energy provider poll failed.",
    };
  }
  if (!r.ok) throw new Error(`${path} → ${r.status}`);
  const body = (await r.json()) as {
    provider: string;
    control_supported: boolean;
    timezone?: string;
    credits?: { token_balance: number; updated_at_ms: number } | null;
    scheduler_wipe_warnings?: string[];
    policy_warnings?: string[];
    policy_notices?: string[];
    dry_run: boolean;
    auto_join: boolean;
    money_breaker: MoneyBreakerStatus;
    events: OctopusEvent[];
  };
  return {
    status: "ready",
    provider: body.provider,
    control_supported: body.control_supported,
    timezone: siteTimeZone(body.timezone),
    credits: body.credits ?? null,
    events: body.events,
    dry_run: body.dry_run,
    auto_join: body.auto_join,
    money_breaker: body.money_breaker,
    scheduler_wipe_warnings: body.scheduler_wipe_warnings,
    policy_warnings: body.policy_warnings,
    policy_notices: body.policy_notices,
  };
}

async function resetMoneyBreaker(id: string): Promise<MoneyBreakerStatus> {
  return write<MoneyBreakerStatus>(`/api/plants/${encodeURIComponent(id)}/money-breaker/reset`, {
    method: "POST",
  });
}

async function getAxleEvents(id: string): Promise<AxleEventsResponse> {
  return get<AxleEventsResponse>(`/api/plants/${encodeURIComponent(id)}/axle/events`);
}

/** Historical endpoints distinguish an absent store from a failing store so a
 * chart never makes either operational problem look like an empty day. */
async function getHistory(request: HistoryRequest): Promise<HistoryResult> {
  const query = new URLSearchParams({
    site: request.site,
    fields: request.fields.join(","),
    from_ms: String(request.from_ms),
    to_ms: String(request.to_ms),
    window_s: String(request.window_s),
  });
  if (request.battery) query.set("battery", request.battery);
  const path = `/api/history?${query}`;
  const response = await fetch(path);
  if (response.status === 501) return { status: "not_configured" };
  if (response.status === 503) {
    return {
      status: "upstream_error",
      message: (await response.text()).trim() || "The history database is unavailable.",
    };
  }
  if (!response.ok) throw new Error(`${path} → ${response.status}`);
  return { status: "ready", points: (await response.json()) as HistoryPoint[] };
}

async function getAlerts(filters: AlertFilters = {}): Promise<AlertsResult> {
  const query = new URLSearchParams();
  if (filters.site) query.set("site", filters.site);
  if (filters.severity) query.set("severity", filters.severity);
  if (filters.active !== undefined) query.set("active", String(filters.active));
  if (filters.from_ms !== undefined) query.set("from_ms", String(filters.from_ms));
  if (filters.to_ms !== undefined) query.set("to_ms", String(filters.to_ms));
  const path = `/api/alerts${query.size ? `?${query}` : ""}`;
  const response = await fetch(path);
  if (response.status === 501) return { status: "not_configured" };
  if (response.status === 503) {
    return {
      status: "upstream_error",
      message: (await response.text()).trim() || "The history database is unavailable.",
    };
  }
  if (!response.ok) throw new Error(`${path} → ${response.status}`);
  return { status: "ready", alerts: (await response.json()) as Alert[] };
}

async function getReport(
  id: string,
  range: { from_ms: number; to_ms: number; narrative?: boolean },
): Promise<ReportResult> {
  const query = new URLSearchParams({
    from_ms: String(range.from_ms),
    to_ms: String(range.to_ms),
  });
  if (range.narrative) query.set("narrative", "true");
  const path = `/api/plants/${encodeURIComponent(id)}/report?${query}`;
  const response = await fetch(path);
  if (response.status === 501) return { status: "not_configured" };
  if (response.status === 503) {
    return {
      status: "upstream_error",
      message: (await response.text()).trim() || "The history database is unavailable.",
    };
  }
  if (!response.ok) throw new Error(`${path} → ${response.status}`);
  return { status: "ready", report: (await response.json()) as PlantReport };
}

function reportCsvUrl(id: string, fromMs: number, toMs: number): string {
  const query = new URLSearchParams({
    from_ms: String(fromMs),
    to_ms: String(toMs),
    format: "csv",
  });
  return `/api/plants/${encodeURIComponent(id)}/report?${query}`;
}

export type SignIn = { time_ms: number; email: string; outcome: string; ip: string; country: string; user_agent: string };
export type AccessUser = { email: string; role: Role | null; sites: string[]; last_seen_ms: number | null; ip: string | null; country: string | null };
export type SignInsResponse = { users: AccessUser[]; sign_ins: SignIn[]; truncated: boolean };
export const api = {
  instance: () => get<Instance>("/api/instance"),
  signIns: (days: number) => get<SignInsResponse>(`/api/admin/sign-ins?days=${days}`),
  me: () => get<Me>("/api/me"),
  plants: () => get<Plant[]>("/api/plants"),
  devices: () => get<Device[]>("/api/devices"),
  plantDevices: (id: string) => get<Device[]>(`/api/plants/${encodeURIComponent(id)}/devices`),
  foxessSettings: (id: string) => get<FoxessSettings>(`/api/plants/${encodeURIComponent(id)}/foxess-settings`),
  setFoxessSchedulerEnabled: (id: string, enabled: boolean) =>
    write<SchedulerMutationResponse>(
      `/api/plants/${encodeURIComponent(id)}/foxess-scheduler/flag`,
      {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ enabled }),
      },
    ),
  deleteFoxessSchedulerGroup: (id: string, group: FoxessScheduleGroup) =>
    write<SchedulerMutationResponse>(
      `/api/plants/${encodeURIComponent(id)}/foxess-scheduler/groups`,
      {
        method: "DELETE",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(group),
      },
    ),
  upsertFoxessSchedulerGroup: (
    id: string,
    original: FoxessScheduleGroup | null,
    replacement: FoxessScheduleGroup,
  ) =>
    write<SchedulerMutationResponse>(
      `/api/plants/${encodeURIComponent(id)}/foxess-scheduler/groups`,
      {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ original, replacement }),
      },
    ),
  octopusEvents: getOctopusEvents,
  resetMoneyBreaker,
  axleEvents: getAxleEvents,
  history: getHistory,
  report: getReport,
  reportCsvUrl,
  energyToday: (id: string) =>
    get<SiteEnergyToday>(`/api/plants/${encodeURIComponent(id)}/energy/today`),
  alerts: getAlerts,
};
