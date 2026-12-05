// Shared number formatting so large figures read cleanly (e.g. 13,435 kWh).
const locale = "en-GB";

/** Format a number with thousands separators and a fixed number of decimals. */
export function fmtNum(n: number, digits = 0): string {
  return n.toLocaleString(locale, {
    minimumFractionDigits: digits,
    maximumFractionDigits: digits,
  });
}
