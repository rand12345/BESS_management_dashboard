import { useState } from "react";
import { Checkbox, Select, Text, TextInput } from "@mantine/core";
import { adminApi, type AdminPlant, type AdminUser, type UsersResponse, type UsersSaved } from "../adminApi";
import { cleanUsers, validateUsers } from "./state";
import { Editor, useSave } from "./ui";
export function UsersEditor({ index, users, plants, close, refresh, result }: { index?: number; users: UsersResponse; plants: AdminPlant[]; close: () => void; refresh: () => Promise<void>; result: (r: UsersSaved, n: number) => void }) {
  const [user, setUser] = useState<AdminUser>(index == null ? { email: "", role: "read_only", sites: [] } : structuredClone(users.users[index]));
  const state = useSave();
  const unknown = plants.length ? user.sites.filter(s => s !== "*" && !plants.some(p => p.id === s)) : [];
  const pages = [{ label: "Person and role", content: <><TextInput label="Email" value={user.email} onChange={e => setUser({ ...user, email: e.currentTarget.value })} /><Select label="Role" allowDeselect={false} data={[{ value: "read_only", label: "Read only" }, { value: "site_owner", label: "Site owner" }]} value={user.role} onChange={v => setUser({ ...user, role: v as AdminUser["role"] })} /><Text size="sm">Saving updates users.toml immediately{users.cf_sync_enabled ? " and updates the Cloudflare Access allow-list to match." : ". Cloudflare sync is off."}</Text></> }];
  for (let start = 0; start < Math.max(1, plants.length); start += 4) pages.push({ label: `Site scopes ${Math.floor(start / 4) + 1}`, content: <><Checkbox label="All sites" checked={user.sites.includes("*")} onChange={e => setUser({ ...user, sites: e.currentTarget.checked ? ["*"] : [] })} />
    {plants.slice(start, start + 4).map(p => <Checkbox key={p.id} label={`${p.name} (${p.id})`} disabled={user.sites.includes("*")} checked={user.sites.includes(p.id)} onChange={e => setUser({ ...user, sites: [...user.sites.filter(s => s !== "*" && s !== p.id), ...(e.currentTarget.checked ? [p.id] : [])] })} />)}
    {!plants.length && <Text size="sm">no sites configured</Text>}{!!unknown.length && <Text size="xs" c="var(--text-fault)">unknown site id(s): {unknown.join(", ")} — untick or they will be dropped</Text>}</> });
  return <Editor title={index == null ? "Add person" : `Edit ${users.users[index].email}`} pages={pages} close={close} {...state} saveLabel="Save access list" save={() => void state.run(async () => {
    const next = cleanUsers(index == null ? [...users.users, user] : users.users.map((old, i) => i === index ? user : old), plants);
    const error = validateUsers(next); if (error) throw new Error(error);
    const back = await adminApi.saveUsers(next); await refresh(); result(back, next.length); close();
  })} />;
}
