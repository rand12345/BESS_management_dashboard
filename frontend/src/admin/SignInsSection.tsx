import { useEffect, useState } from "react";
import { Button, Group, Loader, SegmentedControl, Select, Text } from "@mantine/core";
import { api, type SignInsResponse } from "../api";
import { Pager, usePagedList } from "../components/ui/Pager";
import { Section } from "../components/ui/Section";
import { Sheet } from "../components/ui/Sheet";

function relative(time: number | null) {
  if (time === null) return "Never";
  const minutes = Math.max(0, Math.floor((Date.now() - time) / 60000));
  return minutes < 1 ? "Just now" : minutes < 60 ? `${minutes} min ago` : minutes < 1440 ? `${Math.floor(minutes / 60)} h ago` : `${Math.floor(minutes / 1440)} d ago`;
}

function device(ua: string) {
  const browser = /Edg\//.test(ua) ? "Edge" : /Firefox|FxiOS/.test(ua) ? "Firefox" : /Chrome|CriOS/.test(ua) ? "Chrome" : /Safari/.test(ua) ? "Safari" : "Unknown browser";
  const os = /iPhone|iPad|iPod/.test(ua) ? "iOS" : /Android/.test(ua) ? "Android" : /Windows/.test(ua) ? "Windows" : /Macintosh|Mac OS/.test(ua) ? "macOS" : /Linux/.test(ua) ? "Linux" : "Unknown OS";
  return `${browser} · ${os}`;
}

type Row = { id: string; email: string; summary: string; fields: Record<string, string> };

export function SignInsSection() {
  const [view, setView] = useState("history");
  const [days, setDays] = useState("30"), [user, setUser] = useState<string | null>(null);
  const [data, setData] = useState<SignInsResponse>(), [error, setError] = useState<string>();
  const [loading, setLoading] = useState(false), [refresh, setRefresh] = useState(0);
  const [selected, setSelected] = useState<Row | null>(null);
  useEffect(() => {
    let active = true;
    setLoading(true);
    setError(undefined);
    api.signIns(Number(days)).then(back => { if (active) setData(back); }).catch(e => { if (active) setError(String(e)); }).finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [days, refresh]);
  const rows: Row[] = view === "history"
    ? (data?.sign_ins ?? []).filter(e => !user || e.email === user).map((entry, index) => {
      const time = new Date(entry.time_ms).toLocaleString();
      return { id: `${entry.time_ms}-${entry.email}-${index}`, email: entry.email, summary: `${time} · ${entry.outcome}`,
        fields: { Time: time, Outcome: entry.outcome, Country: entry.country, IP: entry.ip, Device: device(entry.user_agent), "User agent": entry.user_agent } };
    })
    : (data?.users ?? []).map(entry => ({
      id: entry.email, email: entry.email, summary: relative(entry.last_seen_ms),
      fields: { Role: entry.role?.replace(/_/g, " ") ?? "Not on allow-list", Sites: entry.sites.join(", "),
        "Last seen": entry.last_seen_ms === null ? "Never" : new Date(entry.last_seen_ms).toLocaleString(), Country: entry.country ?? "", IP: entry.ip ?? "" },
    }));
  const paged = usePagedList(rows, 52, 56, JSON.stringify([view, days, user, refresh]));
  return <Section title="Sign-ins" action={<Button loading={loading} onClick={() => setRefresh(n => n + 1)}>Refresh</Button>}>
    <div className="sign-in-filters">
      <SegmentedControl aria-label="Sign-in view" value={view} onChange={setView}
        data={[{ value: "history", label: "Sign-in history" }, { value: "seen", label: "Last seen" }]} />
      {view === "history" && <Group gap="xs" grow>
        <Select label="Range" value={days} allowDeselect={false} onChange={v => setDays(v ?? "30")}
          data={[{ value: "1", label: "24 h" }, { value: "7", label: "7 d" }, { value: "30", label: "30 d" }, { value: "90", label: "90 d" }, { value: "365", label: "365 d" }]} />
        <Select label="User" placeholder="All users" searchable clearable value={user} onChange={setUser}
          data={[...new Set(data?.sign_ins.map(e => e.email) ?? [])].sort()} />
      </Group>}
    </div>
    {error && <Text role="alert" c="red">{error}</Text>}
    {loading && <Loader aria-label="Loading sign-ins" />}
    {view === "history" && data?.truncated && <Text size="sm">Showing the newest 1,000 sign-ins. Choose a shorter range for more detail.</Text>}
    <div className="paged-region" ref={paged.ref}>
      {!loading && data && !rows.length && <Text c="dimmed">{view === "history" ? "No sign-ins in this range" : "No users"}</Text>}
      <ul className="sign-in-list">{paged.items.map(row => <li key={row.id}>
        <button className="sign-in-row" type="button" onClick={() => setSelected(row)}>
          <strong className="truncate">{row.email}</strong>
          <span className="muted truncate">{row.summary}</span>
        </button>
      </li>)}</ul>
      <Pager total={paged.total} page={paged.page} pageSize={paged.pageSize} onChange={paged.setPage} />
    </div>
    <Sheet opened={!!selected} onClose={() => setSelected(null)} title="Sign-in details">
      {selected && <dl className="detail-fields">{Object.entries({ Email: selected.email, ...selected.fields }).map(([label, value]) =>
        <div key={label}><dt>{label}</dt><dd>{value || "—"}</dd></div>)}</dl>}
    </Sheet>
  </Section>;
}
