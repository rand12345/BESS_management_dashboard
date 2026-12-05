import { useEffect, useState } from "react";
import { Button, Group, Loader, Select, Text } from "@mantine/core";
import { IconPlus, IconRefresh } from "@tabler/icons-react";
import { adminApi, type AdminDevice, type AdminPlant, type AlertRule, type ModelMap, type Source, type UsersResponse, type UsersSaved, type VppSettings } from "../adminApi";
import type { Instance } from "../api";
import { ADMIN_SECTIONS, type AdminRoute, type Route } from "../route";
import { useStore } from "../store";
import { Section } from "../components/ui/Section";
import { Pager, usePagedList } from "../components/ui/Pager";
import { Confirm, useSave } from "./ui";
import { PlantEditor } from "./PlantEditor";
import { ModelEditor } from "./ModelEditor";
import { SourceEditor } from "./SourceEditor";
import { VppEditor } from "./VppEditor";
import { AlertsEditor } from "./AlertsEditor";
import { UsersEditor } from "./UsersEditor";
import { SignInsSection } from "./SignInsSection";
import { cleanUsers } from "./state";
import "./admin.css";
const titles = { plants: "Plants", models: "Device models", sources: "Inverter sources", alerts: "Alert options", vpp: "FoxESS Cloud + Axle VPP", users: "Users & access", signins: "Sign-ins" };
type Edit = { type: "plant"; plant?: AdminPlant } | { type: "model"; name?: string; model?: ModelMap }
  | { type: "source"; id: string; source: Source } | { type: "vpp"; plant: AdminPlant; settings: VppSettings | null }
  | { type: "alerts"; plant: AdminPlant; rules: AlertRule[] } | { type: "user"; index?: number };
type Removal = { text: string; token: string; work: () => Promise<void> };
// Separate mount boundary: no admin data effect exists for a non-admin identity.
type AdminProps = { route: AdminRoute; navigate: (r: Route) => void; authMode?: Instance["auth_mode"] };
export default function AdminPage(props: AdminProps) {
  const me = useStore(s => s.me);
  return me?.role === "admin" ? props.route.section === "signins" ? <div className="admin-page"><Select aria-label="Admin section" allowDeselect={false} data={ADMIN_SECTIONS.map(value => ({ value, label: titles[value] }))} value="signins" onChange={value => props.navigate({ view: "admin", section: value as AdminRoute["section"] })} /><SignInsSection /></div> : <AdminContent {...props} /> : <Text>Not found</Text>;
}
function AdminContent({ route, navigate, authMode }: AdminProps) {
  const [plants, setPlants] = useState<AdminPlant[]>([]), [models, setModels] = useState<Record<string, ModelMap>>({}), [devices, setDevices] = useState<AdminDevice[]>([]);
  const [users, setUsers] = useState<UsersResponse>({ users: [], cf_sync_enabled: false });
  const [loading, setLoading] = useState(true), [error, setError] = useState<string>(), [notice, setNotice] = useState<{ text: string; warning: boolean }>();
  const [edit, setEdit] = useState<Edit>(), [removal, setRemoval] = useState<Removal>();
  const action = useSave(), destructive = useSave();
  const section = route.section;
  async function refresh() {
    const back = await adminApi.plants(); setPlants(back);
    if (section === "models") setModels(await adminApi.models());
    if (section === "sources") setDevices((await adminApi.devices()).filter(d => d.category === "Inverter"));
    if (section === "users") setUsers(await adminApi.users());
    setError(undefined);
  }
  // AdminContent remounts for each section. User actions refresh within that section.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  useEffect(() => { let active = true; void refresh().catch(e => { if (active) setError(e.message); }).finally(() => { if (active) setLoading(false); }); return () => { active = false; }; }, []);
  const savedRefresh = async () => { await refresh(); setNotice({ text: "Saved — hot-reloaded", warning: false }); };
  const close = () => { setEdit(undefined); if (route.site || route.inverter) navigate({ view: "admin", section }); };
  async function openPlant(selected: AdminPlant) {
    const back = await adminApi.plants(); setPlants(back);
    const plant = back.find(p => p.id === selected.id);
    if (!plant) throw new Error("Plant not found");
    if (section === "vpp") setEdit({ type: "vpp", plant, settings: await adminApi.vpp(plant.id) });
    else if (section === "alerts") setEdit({ type: "alerts", plant, rules: await adminApi.alerts(plant.id) });
    else setEdit({ type: "plant", plant });
  }
  useEffect(() => {
    if (loading) return;
    if (route.site) { const plant = plants.find(p => p.id === route.site); if (plant) void action.run(() => openPlant(plant)); }
    if (route.inverter) {
      if (devices.some(d => d.id === route.inverter)) void action.run(async () => setEdit({ type: "source", id: route.inverter!, source: await adminApi.source(route.inverter!) }));
      else setError("Inverter not found");
    }
    // Opening reads and replaces the list. Trigger only once when a route selection becomes ready.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [loading, route.site, route.inverter]);
  function result(back: UsersSaved, count: number) {
    const who = count === 1 ? "person" : "people";
    setNotice({ warning: !back.saved || (users.cf_sync_enabled && !back.cf_synced), text: !back.saved ? "Access list was not saved" : back.cf_synced ? `Saved — Cloudflare Access updated (${count} ${who})${back.cf_note ? ` · ${back.cf_note}` : ""}` : users.cf_sync_enabled ? back.cf_note || "Saved, but Cloudflare sync failed" : `Saved to users.toml (${count} ${who}) — hot-reloaded${back.cf_note ? ` · ${back.cf_note}` : ""}` });
  }
  const rows = section === "models" ? Object.keys(models).sort().map(id => ({ id, name: id, detail: `${models[id].registers?.length ?? 0} registers · ${models[id].topics?.length ?? 0} topics` }))
    : section === "sources" ? devices.map(d => ({ id: d.id, name: d.name, detail: `${d.id} · Plant: ${d.plant}` }))
    : section === "users" ? users.users.map((u, index) => ({ id: String(index), name: u.email, detail: `${u.role === "site_owner" ? "Site owner" : "Read only"} · ${u.sites.includes("*") ? "All sites" : u.sites.join(", ") || "No sites"}` }))
    : plants.map(p => ({ id: p.id, name: p.name, detail: `${p.id} · ${[p.city, p.country, p.commissioned, p.system_size_kwp == null ? "" : `${p.system_size_kwp} kWp`, `${p.inverter_count} inverters`].filter(Boolean).join(" · ")}` }));
  const paged = usePagedList(rows, 110, 56, section);
  const open = (id: string) => void action.run(async () => {
    if (section === "models") setEdit({ type: "model", name: id, model: (await adminApi.models())[id] });
    else if (section === "sources") navigate({ view: "admin", section, inverter: id });
    else if (section === "users") setEdit({ type: "user", index: Number(id) });
    else navigate({ view: "admin", section, site: id });
  });
  const remove = (id: string) => {
    if (section === "plants") setRemoval({ text: `Delete plant "${id}"? Its devices stop polling.`, token: id, work: async () => { await adminApi.deletePlant(id); await refresh(); } });
    if (section === "models") setRemoval({ text: `Delete model "${id}"? Inverters using it lose their decoder map.`, token: id, work: async () => { await adminApi.deleteModel(id); await refresh(); } });
    if (section === "users") {
      const user = users.users[Number(id)];
      setRemoval({ text: `Remove user "${user.email}"? They lose public dashboard access. Saving also updates Cloudflare Access when sync is on.`, token: user.email,
        work: async () => { const next = cleanUsers(users.users.filter((_, i) => i !== Number(id)), plants); const back = await adminApi.saveUsers(next); await refresh(); result(back, next.length); } });
    }
  };
  return <div className="admin-page"><Select aria-label="Admin section" allowDeselect={false} data={ADMIN_SECTIONS.map(value => ({ value, label: titles[value] }))} value={section} onChange={value => navigate({ view: "admin", section: value as AdminRoute["section"] })} />
    <Section title={titles[section]} action={<Group gap="xs"><Button variant="subtle" aria-label="Refresh admin data" onClick={() => void action.run(refresh)}><IconRefresh size={18} /></Button>
      {["plants", "models", "users"].includes(section) && <Button disabled={loading || !!error || action.saving} leftSection={<IconPlus size={16} />} onClick={() => setEdit(section === "plants" ? { type: "plant" } : section === "models" ? { type: "model" } : { type: "user" })}>{section === "plants" ? "Add plant" : section === "models" ? "Add model" : "Add person"}</Button>}</Group>}>
      {section === "users" && <Text size="xs">{users.cf_sync_enabled ? "Edits sync to Cloudflare Access" : "File only (Cloudflare sync off)"}. {authMode === "open" ? "Open mode grants admin access to everyone." : authMode === "network" ? "Admin access follows the configured IP ranges." : null}</Text>}
      {(error || action.error) && <Text role="alert" c="var(--text-fault)">{error || action.error}</Text>}
      {notice && <Text role="status" data-status={notice.warning ? "attention" : "generation"}>{notice.text}</Text>}
      {loading && <Loader aria-label="Loading admin data" />}
      <div className="admin-list" ref={paged.ref}>{!loading && !rows.length && <Text c="dimmed">{section === "plants" ? "no plants yet" : section === "models" ? "no models" : section === "sources" ? "no inverters" : section === "users" ? "no one yet — add a person" : "no plants yet"}</Text>}
        {paged.items.map(row => <div className="admin-row" key={row.id}><div><strong>{row.name}</strong><Text size="xs" c="dimmed" lineClamp={1}>{row.detail}</Text></div><Group gap="xs"><Button variant="default" onClick={() => open(row.id)}>{section === "sources" ? "Edit source" : section === "vpp" ? "VPP" : section === "alerts" ? "Alerts" : "Edit"}</Button>{["plants", "models", "users"].includes(section) && <Button color="red" variant="subtle" onClick={() => remove(row.id)}>{section === "users" ? "Remove" : "Delete"}</Button>}</Group></div>)}
        <Pager total={paged.total} page={paged.page} pageSize={paged.pageSize} onChange={paged.setPage} />
      </div>
    </Section>
    {edit?.type === "plant" && <PlantEditor plant={edit.plant} close={close} refresh={savedRefresh} />}
    {edit?.type === "model" && <ModelEditor name={edit.name} model={edit.model} close={close} refresh={savedRefresh} />}
    {edit?.type === "source" && <SourceEditor id={edit.id} source={edit.source} close={close} refresh={savedRefresh} />}
    {edit?.type === "vpp" && <VppEditor id={edit.plant.id} name={edit.plant.name} settings={edit.settings} close={close} refresh={savedRefresh} />}
    {edit?.type === "alerts" && <AlertsEditor id={edit.plant.id} name={edit.plant.name} initial={edit.rules} close={close} refresh={savedRefresh} />}
    {edit?.type === "user" && <UsersEditor index={edit.index} users={users} plants={plants} close={close} refresh={savedRefresh} result={result} />}
    {removal && <Confirm text={removal.text} token={removal.token} close={() => setRemoval(undefined)} busy={destructive.saving} error={destructive.error} confirm={() => void destructive.run(async () => { await removal.work(); setRemoval(undefined); })} />}
  </div>;
}
