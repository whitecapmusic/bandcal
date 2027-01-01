import { format, isSameDay } from 'date-fns';
import { de } from 'date-fns/locale';
import type { BandEvent } from '@/lib/api';
import { parseLocalISO } from '@/lib/dates';

const day = (date: Date) => format(date, 'EEEE, d. MMMM yyyy', { locale: de });
const time = (date: Date) => format(date, 'HH:mm');

/**
 * Zeitangabe eines Termins mit Ende und „ganztägig“ (D-41). Das gespeicherte Ende eines
 * ganztägigen Termins ist inklusiv (23:59:59), sein Tag zählt also mit.
 */
export function formatEventWhen(event: Pick<BandEvent, 'start_at' | 'end_at' | 'all_day'>): string {
  let start: Date;
  let end: Date;
  try {
    start = parseLocalISO(event.start_at);
    end = parseLocalISO(event.end_at);
  } catch {
    return 'Datum ungültig';
  }
  const sameDay = isSameDay(start, end);
  if (event.all_day) {
    return sameDay ? `${day(start)}, ganztägig` : `${day(start)} bis ${day(end)}, ganztägig`;
  }
  if (start.getTime() === end.getTime()) return `${day(start)}, ${time(start)} Uhr`;
  if (sameDay) return `${day(start)}, ${time(start)} bis ${time(end)} Uhr`;
  return `${day(start)}, ${time(start)} Uhr bis ${day(end)}, ${time(end)} Uhr`;
}
