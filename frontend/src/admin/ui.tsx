import { useState, type ReactNode } from "react";
import { Button, Group, Modal, PasswordInput, Text, TextInput } from "@mantine/core";
import { Sheet } from "../components/ui/Sheet";
import { REDACTED } from "./state";

export function Secret({ label, value, onChange }: { label: string; value?: string; onChange: (s: string) => void }) {
  const [replacing, setReplacing] = useState(false);
  return <div className="admin-secret"><Group justify="space-between"><Text size="sm">{label}: {value ? "configured ✓" : "not set"}</Text>
    <Button variant="subtle" onClick={() => { setReplacing(true); onChange(""); }}>Replace {label}</Button></Group>
    {replacing && <PasswordInput rightSectionWidth={44} label={label} autoComplete="new-password" value={value === REDACTED ? "" : value ?? ""} onChange={e => onChange(e.currentTarget.value)} />}
  </div>;
}
export function Editor({ title, close, pages, save, saving, error, saveLabel = "Save", extra, success }: {
  title: string; close: () => void; pages: { label: string; content: ReactNode }[];
  save: () => void; saving: boolean; error?: string; saveLabel?: string; extra?: ReactNode; success?: string;
}) {
  const [page, setPage] = useState(0);
  const current = Math.min(page, Math.max(0, pages.length - 1));
  return <Sheet opened onClose={close} title={title}><form noValidate className="admin-editor" onSubmit={e => { e.preventDefault(); save(); }}>
    <div className="admin-editor-heading"><Text fw={600}>{pages[current]?.label}</Text>
      <Group gap="xs" justify="space-between"><Button variant="default" disabled={current === 0} onClick={() => setPage(current - 1)}>Previous fields</Button>
        <Text size="xs">{current + 1} / {pages.length}</Text><Button variant="default" disabled={current === pages.length - 1} onClick={() => setPage(current + 1)}>Next fields</Button></Group></div>
    <div className="admin-fields">{pages[current]?.content}</div>
    {error && <Text role="alert" c="var(--text-fault)" size="sm">{error}</Text>}
    {success && <Text role="status" c="var(--text-generation)" size="sm">{success}</Text>}
    <Group className="admin-editor-actions" gap="xs">{extra}<Button type="submit" loading={saving}>{saveLabel}</Button><Button variant="default" onClick={close} disabled={saving}>Close</Button></Group>
  </form></Sheet>;
}
export function Confirm({ text, token, confirm, close, busy, error }: {
  text: string; token: string; confirm: () => void; close: () => void; busy: boolean; error?: string;
}) {
  const [typed, setTyped] = useState("");
  return <Modal opened onClose={close} title="Confirm destructive action" centered closeOnClickOutside={!busy} closeOnEscape={!busy} withCloseButton={!busy}>
    <Text>{text}</Text><TextInput mt="sm" label={`Type ${token} to confirm`} value={typed} onChange={e => setTyped(e.currentTarget.value)} />
    {error && <Text role="alert" c="var(--text-fault)">{error}</Text>}
    <Group mt="md"><Button color="red" disabled={typed !== token} loading={busy} onClick={confirm}>Confirm</Button><Button variant="default" onClick={close} disabled={busy}>Cancel</Button></Group>
  </Modal>;
}
export function useSave() {
  const [saving, setSaving] = useState(false), [error, setError] = useState<string>(), [success, setSuccess] = useState<string>();
  async function run(work: () => Promise<void>) {
    setSaving(true); setError(undefined); setSuccess(undefined);
    try { await work(); setSuccess("Saved — server state refreshed"); } catch (e) { setError(e instanceof Error ? e.message : String(e)); } finally { setSaving(false); }
  }
  return { saving, error, success, run };
}
