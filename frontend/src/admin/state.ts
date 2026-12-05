import type { AdminPlant, AdminUser, AlertRule, Source, VppSettings } from "../adminApi";
export const REDACTED = "***";
export const blankVpp = (): VppSettings => ({ foxess_device_sn: "", foxess_api_key: "", axle_api_key: "", charge_power_w: 0, discharge_power_w: 0, min_soc_pct: 0, max_soc_pct: 100, remove_event_after_use: true });
export function sourceBody(source: Source): Source {
  if (source.type === "simulated") return source;
  return source.type === "mqtt" ? { ...source, password: source.password || REDACTED } : source;
}
export function validateVpp(s: VppSettings) {
  if (!s.foxess_device_sn.trim()) return "FoxESS device serial is required";
  if (!s.foxess_api_key || !s.axle_api_key) return "Both API key environment references are required";
  if (s.min_soc_pct > s.max_soc_pct) return "Minimum SOC cannot exceed maximum SOC";
}
export function validateAlerts(rules: AlertRule[]) {
  for (const r of rules) for (const c of r.channels)
    if (c.type === "whats_app" && !/^\+\d{7,15}$/.test(c.number || "")) return `Rule "${r.name}": WhatsApp number must be E.164 (+digits)`;
}
export function cleanUsers(users: AdminUser[], plants: AdminPlant[]): AdminUser[] {
  return users.map(u => ({ ...u, email: u.email.trim(), sites: u.sites.includes("*") ? ["*"] : plants.length ? u.sites.filter(s => plants.some(p => p.id === s)) : u.sites.slice() }));
}
export function validateUsers(users: AdminUser[]) {
  for (const u of users) if (!u.email || !u.email.includes("@")) return `Invalid email: ${u.email || "(blank)"}`;
}
