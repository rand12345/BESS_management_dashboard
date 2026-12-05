// Wire types mirror the existing Rust API; no changes to api.ts.
// domain::features::Plant
export type AdminPlant = { id: string; name: string; country: string; city: string; commissioned: string; system_size_kwp: number | null; inverter_count: number; status: string | null; today_yield_kwh: number | null; total_yield_kwh: number | null };
// domain::site::SiteMeta, rest_api::PlantInput / PlantUpdate
export type PlantWrite = { name: string; meta: { country: string; city: string; commissioned: string; system_size_kwp: number } };
// domain::features::Device (fields used by the source picker)
export type AdminDevice = { id: string; name: string; plant: string; category: string; sn: string; soc_pct: number | null; communication: string; grid: string | null; status: string; assigned: boolean; parent_inverter?: string };
// ports::RegSpec / RegType
export type Register = { field: string; address: number; kind: "u16" | "i16" | "u32" | "i32"; scale: number };
// ports::TopicSpec; retain additional decoder fields received from the server.
export type Topic = { field: string; topic: string; scale: number; pointer?: string; agg?: "value" | "min" | "max" | "max_abs" | "count_truthy" | "any_truthy"; times?: string; offset?: number; map?: Record<string, number>; default?: number };
// ports::ModelMap
export type ModelMap = { registers?: Register[]; topics?: Topic[] };
// domain::site::DataSource
export type Source = { type: "simulated" }
  | { type: "mqtt"; host: string; port: number; base_topic: string; map: string; stale_after_secs?: number; username?: string; password?: string }
  | { type: "modbus_tcp"; host: string; port: number; unit: number; map: string }
  | { type: "foxess_cloud"; device_sn: string; api_key: string; poll_ms?: number; pv_source?: "strings" | "meter2" };
// domain::site::VppSettings
export type VppSettings = { foxess_device_sn: string; foxess_api_key: string; axle_api_key: string; charge_power_w: number; discharge_power_w: number; min_soc_pct: number; max_soc_pct: number; remove_event_after_use: boolean };
// domain::alerts::AlertChannel
export type AlertChannel = { type: "whats_app"; number: string } | { type: "email"; address: string } | { type: "webhook"; url: string };
// domain::alerts::AlertTrigger
export type AlertTrigger = { type: "soc_low"; pct: number } | { type: "offline"; minutes: number } | { type: "fault" };
// domain::alerts::AlertRule
export type AlertRule = { id: string; name: string; enabled: boolean; trigger: AlertTrigger; channels: AlertChannel[] };
// adapters::auth::UserCfg (admin cannot be assigned through this API)
export type AdminUser = { email: string; role: "read_only" | "site_owner"; sites: string[] };
// adapters::admin::UsersResponse
export type UsersResponse = { users: AdminUser[]; cf_sync_enabled: boolean };
// adapters::admin::PutResponse
export type UsersSaved = { saved: boolean; cf_synced: boolean; cf_note?: string };

async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  const response = await fetch(path, { method, credentials: "same-origin",
    ...(body === undefined ? {} : { headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) }) });
  const text = await response.text();
  if (!response.ok) throw new Error(text || `${response.status} ${response.statusText}`);
  return text ? JSON.parse(text) as T : null as T;
}
const plantPath = (id: string) => `/api/plants/${encodeURIComponent(id)}`;
const sourcePath = (id: string) => `/api/inverters/${encodeURIComponent(id)}/source`;
export const adminApi = {
  plants: () => request<AdminPlant[]>("GET", "/api/plants"),
  createPlant: (body: PlantWrite & { id: string }) => request<AdminPlant>("POST", "/api/plants", body),
  updatePlant: (id: string, body: PlantWrite) => request<AdminPlant>("POST", plantPath(id), body),
  deletePlant: (id: string) => request<null>("DELETE", plantPath(id)),
  devices: () => request<AdminDevice[]>("GET", "/api/devices"),
  models: () => request<Record<string, ModelMap>>("GET", "/api/models"),
  saveModel: (name: string, body: ModelMap) => request<null>("PUT", `/api/models/${encodeURIComponent(name)}`, body),
  deleteModel: (name: string) => request<null>("DELETE", `/api/models/${encodeURIComponent(name)}`),
  source: (id: string) => request<Source>("GET", sourcePath(id)),
  saveSource: (id: string, body: Source) => request<Source>("PUT", sourcePath(id), body),
  alerts: (id: string) => request<AlertRule[]>("GET", `${plantPath(id)}/alert-rules`),
  saveAlerts: (id: string, body: AlertRule[]) => request<AlertRule[]>("PUT", `${plantPath(id)}/alert-rules`, body),
  vpp: (id: string) => request<VppSettings | null>("GET", `${plantPath(id)}/vpp`),
  saveVpp: (id: string, body: VppSettings | null) => request<VppSettings | null>("PUT", `${plantPath(id)}/vpp`, body),
  users: () => request<UsersResponse>("GET", "/api/admin/users"),
  saveUsers: (users: AdminUser[]) => request<UsersSaved>("PUT", "/api/admin/users", { users }),
};
