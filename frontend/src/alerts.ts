export type AlertDateRange = [Date | null, Date | null];

export function alertRangeMs(range: AlertDateRange): { from: number; to: number } | null {
  const [from, to] = range;
  if (!from || !to) return null;
  return { from: from.getTime(), to: to.getTime() };
}

export function alertEmptyMessage(range: AlertDateRange): string {
  const window = alertRangeMs(range);
  if (!window) return "Choose both dates to view alert transitions.";
  const hours = (window.to - window.from) / (60 * 60 * 1_000);
  if (hours === 24) return "No alert transitions in the last 24 hours for the selected filters.";
  return `No alert transitions from ${new Date(window.from).toLocaleDateString()} to ${new Date(window.to).toLocaleDateString()} for the selected filters.`;
}
