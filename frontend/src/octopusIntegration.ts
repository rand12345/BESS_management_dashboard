export type OctopusHealth = {
  last_ok_ms: number | null; last_error_ms: number | null;
  last_error: "auth" | "network" | "rate_limited" | "api_error" | "unknown" | null;
  consecutive_failures: number; last_poll_ms: number | null; next_poll_ms: number | null;
};
export type OctopusIntegration = {
  configured: boolean; api_key: "store" | "environment" | "missing";
  account_number: string | null; supply_point: string | null;
  auto_join: boolean; dry_run: boolean; include_dev_events: boolean; poll_ms_effective: number;
  health: OctopusHealth; credits: { token_balance: number; updated_at_ms: number } | null;
  can_edit: boolean; timezone: string;
};
export type OctopusSettings = Partial<{ include_dev_events: boolean; poll_ms: number; account_number: string; supply_point: string }>;
export type OctopusSaved = { saved: boolean; restart_required?: boolean };
export type OctopusSetup = { api_key: string; account_number: string; supply_point: string };

async function request<T>(site: string, suffix: string, method = "GET", body?: unknown): Promise<T> {
  const response = await fetch(`/api/plants/${encodeURIComponent(site)}/octopus${suffix}`, {
    method, ...(body === undefined ? {} : { headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) }),
  });
  if (!response.ok) {
    // Fixed messages prevent an upstream response ever reflecting a submitted key.
    const reason = response.status === 422 ? "Octopus rejected this key, or the configured account is not on it."
      : response.status === 429 ? "Five validation attempts per hour. Try again later."
      : response.status === 400 ? "Check the account, MPAN and API key format."
      : `Could not save Octopus integration (${response.status}).`;
    throw new Error(reason);
  }
  return response.json();
}
export const getOctopusIntegration = (site: string) => request<OctopusIntegration>(site, "/integration");
export const putOctopusSettings = (site: string, settings: OctopusSettings) => request<OctopusSaved>(site, "/settings", "PUT", settings);
export const putOctopusKey = (site: string, api_key: string) => request<OctopusSaved>(site, "/api-key", "PUT", { api_key });
export const deleteOctopusKey = (site: string) => request<OctopusSaved>(site, "/api-key", "DELETE");
export const setupOctopus = (site: string, input: OctopusSetup) => request<OctopusSaved>(site, "", "POST", input);
export const disconnectOctopus = (site: string) => request<OctopusSaved>(site, "", "DELETE");
