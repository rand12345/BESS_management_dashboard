/** Missing site timezones use the deployment's established default. */
export function siteTimeZone(timeZone?: string | null): string {
  return timeZone ?? "Europe/London";
}

/** Unknown IANA zones fall back to London, then the browser's own zone. */
export function siteDateTimeFormat(locale?: string, options: Intl.DateTimeFormatOptions = {}): Intl.DateTimeFormat {
  for (const timeZone of [options.timeZone, "Europe/London", undefined]) {
    try {
      return new Intl.DateTimeFormat(locale, { ...options, timeZone });
    } catch (error) {
      if (!(error instanceof RangeError)) throw error;
    }
  }
  return new Intl.DateTimeFormat(locale);
}
