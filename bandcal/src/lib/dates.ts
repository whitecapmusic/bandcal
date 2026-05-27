/**
 * Date parsing utilities for the BandCal Z-suffix convention.
 *
 * All timestamps in the DB are stored with a trailing Z that actually
 * represents a **local** (Europe/Berlin) time — not UTC.  These helpers
 * strip the Z before parsing so the native Date constructor treats the
 * value as local, preventing timezone double-conversion.
 */

/**
 * Parse an ISO string that follows the project convention (Z = local).
 * Strips trailing Z so `new Date()` interprets the value as local time.
 */
export function parseLocalISO(isoString: string): Date {
  let normalized = isoString;
  if (normalized.endsWith('Z')) {
    normalized = normalized.slice(0, -1);
  } else {
    console.warn(
      `[dates] parseLocalISO: expected trailing Z per project convention, got "${isoString}"`,
    );
  }
  const d = new Date(normalized);
  if (isNaN(d.getTime())) {
    throw new Error(`Ungültiges Datum: "${isoString}"`);
  }
  return d;
}

/**
 * Extract `HH:mm` from an ISO string using local interpretation.
 * Used to populate `<input type="time">` fields.
 */
export function parseTimeFromISO(isoString: string): string {
  const d = parseLocalISO(isoString);
  const hours = String(d.getHours()).padStart(2, '0');
  const minutes = String(d.getMinutes()).padStart(2, '0');
  return `${hours}:${minutes}`;
}

/**
 * Combine a calendar Date and a `HH:mm` time string into an ISO string
 * using the project's local-time-with-Z convention.
 *
 * Uses string concatenation (not `.toISOString()`) so the local time is
 * preserved verbatim with a Z suffix — matching the convention that
 * `parseLocalISO` expects. This avoids real UTC conversion which would
 * shift the time by the local UTC offset.
 *
 * Replaces the per-modal `combineDateAndTime` / `buildDateTimeISO` helpers.
 */
const TIME_RE = /^(\d{2}):(\d{2})$/;

export function buildLocalISO(date: Date, time: string): string {
  // MED-037: refuse anything that isn't HH:mm so we don't quietly ship
  // garbage like `2026-05-27T:00.000Z` or `2026-05-27Tfoo:00.000Z` to the
  // backend (where parseLocalISO would then throw at read time).
  const m = TIME_RE.exec(time);
  if (!m) {
    throw new Error(`Ungültige Uhrzeit: "${time}" (erwartet HH:mm)`);
  }
  const hh = Number(m[1]);
  const mi = Number(m[2]);
  if (hh > 23 || mi > 59) {
    throw new Error(`Ungültige Uhrzeit: "${time}" (HH 0-23, mm 0-59)`);
  }
  const yyyy = date.getFullYear();
  const mm = String(date.getMonth() + 1).padStart(2, '0');
  const dd = String(date.getDate()).padStart(2, '0');
  return `${yyyy}-${mm}-${dd}T${time}:00.000Z`;
}
