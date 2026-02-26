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
  return new Date(normalized);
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
 * Combine a calendar Date and a `HH:mm` time string into an ISO string.
 * Builds a local Date object and returns `.toISOString()`.
 *
 * Replaces the per-modal `combineDateAndTime` / `buildDateTimeISO` helpers.
 */
export function buildLocalISO(date: Date, time: string): string {
  const [hours, minutes] = time.split(':').map(Number);
  const local = new Date(date.getFullYear(), date.getMonth(), date.getDate(), hours, minutes, 0, 0);
  return local.toISOString();
}
