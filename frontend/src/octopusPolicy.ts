export type OctopusPolicy = { auto_join: boolean; dry_run: boolean };

export async function putOctopusPolicy(site: string, policy: OctopusPolicy): Promise<OctopusPolicy> {
  const response = await fetch(`/api/plants/${encodeURIComponent(site)}/octopus/policy`, {
    method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify(policy),
  });
  if (!response.ok) throw new Error(`Could not save Octopus policy (${response.status}).`);
  return response.json();
}
