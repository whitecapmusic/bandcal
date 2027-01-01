/**
 * Strg+F über Termine und Sperrtermine (UX-12, D-26). Reine Funktionen, `now`
 * kommt vom Aufrufer. Manager-Notizen werden nicht durchsucht.
 */
import { addDays, format, isSameDay } from 'date-fns';
import {
  EVENT_TYPE_LABELS,
  STATUS_LABELS,
  type BandEvent,
  type Blocker,
  type Member,
} from '@/lib/api';
import { parseLocalISO } from '@/lib/dates';

const MAX_HITS = 50;
/** Obergrenze für die durchsuchbaren Tage eines mehrtägigen Eintrags. */
const MAX_DAYS = 366;

export interface SearchHit {
  kind: 'event' | 'blocker';
  id: number;
  title: string;
  subtitle: string;
  isPast: boolean;
}

export interface SearchInput {
  query: string;
  events: BandEvent[];
  blockers: Blocker[];
  members: Member[];
  now: Date;
}

interface Candidate {
  hit: SearchHit;
  text: string;
  /** null: unlesbares Datum. */
  start: number | null;
}

// NFC: Feeds und iCloud liefern Umlaute auch zerlegt.
const fold = (value: string) => value.normalize('NFC').toLocaleLowerCase('de-DE');

const dayText = (date: Date) => format(date, 'dd.MM.yyyy');

/** Tag und Monat, mit oder ohne Jahr. */
const DATE_WORD = /^(\d{1,2})\.(\d{1,2})(?=\.\d{0,4}$|$)/;

/**
 * Ein Datumswort gilt auch ohne führende Nullen („1.7.2099“) und beginnt nie
 * mitten in einer Zahl, sonst fände „1.07.“ auch den 11.07. Ein zweistelliges
 * Jahr gilt zusätzlich als 20yy; als Anfang („24.12.20“ auf dem Weg zu
 * „24.12.2026“) zählt es weiter.
 */
function contains(text: string, word: string): boolean {
  if (!DATE_WORD.test(word)) return text.includes(word);
  const padded = word.replace(
    DATE_WORD,
    (_, day: string, month: string) => `${day.padStart(2, '0')}.${month.padStart(2, '0')}`,
  );
  const fullYear = padded.replace(/^(\d\d\.\d\d\.)(\d\d)$/, '$120$2');
  // Ein Datumswort besteht nur aus Ziffern und Punkten.
  return [word, padded, fullYear].some((w) =>
    new RegExp(`(?<!\\d)${w.split('.').join('\\.')}`).test(text),
  );
}

function readDate(iso: string): Date | null {
  try {
    return parseLocalISO(iso);
  } catch {
    return null;
  }
}

/** Anzeigetext, alle Tage für die Suche, Beginn und „vergangen“. */
function readRange(startIso: string, endIso: string, now: Date) {
  const start = readDate(startIso);
  if (!start) return { label: '', days: [], start: null, isPast: false };
  const end = readDate(endIso) ?? start;
  const days = [dayText(start)];
  for (let i = 1; i < MAX_DAYS; i++) {
    const day = addDays(start, i);
    if (day > end && !isSameDay(day, end)) break;
    days.push(dayText(day));
  }
  const label = isSameDay(start, end) ? days[0] : `${days[0]} – ${dayText(end)}`;
  return { label, days, start: start.getTime(), isPast: end < now };
}

function candidate(
  kind: SearchHit['kind'],
  id: number,
  title: string,
  range: ReturnType<typeof readRange>,
  details: string[],
  fields: (string | null | undefined)[],
): Candidate {
  return {
    hit: {
      kind,
      id,
      title,
      subtitle: [range.label, ...details].filter(Boolean).join(' · '),
      isPast: range.isPast,
    },
    // Zeilenumbruch: Ein Suchwort trifft nie über zwei Felder hinweg.
    text: fold([title, ...fields, ...range.days].filter(Boolean).join('\n')),
    start: range.start,
  };
}

/** Kommende zuerst aufsteigend, dann vergangene absteigend, unlesbare am Ende. */
function compare(a: Candidate, b: Candidate): number {
  if (a.start === null || b.start === null) {
    return Number(a.start === null) - Number(b.start === null);
  }
  if (a.hit.isPast !== b.hit.isPast) return a.hit.isPast ? 1 : -1;
  return a.hit.isPast ? b.start - a.start : a.start - b.start;
}

export function searchEntries({ query, events, blockers, members, now }: SearchInput): {
  hits: SearchHit[];
  total: number;
} {
  const words = fold(query).split(/\s+/).filter(Boolean);
  if (words.length === 0) return { hits: [], total: 0 };

  const names = new Map(members.map((m) => [m.id, m.name]));
  const candidates = [
    ...events.map((e) =>
      candidate(
        'event',
        e.id,
        e.title,
        readRange(e.start_at, e.end_at, now),
        ['Termin'],
        [e.location, e.description, EVENT_TYPE_LABELS[e.event_type], STATUS_LABELS[e.status]],
      ),
    ),
    ...blockers.map((b) => {
      const name = names.get(b.member_id) ?? 'Unbekannt';
      return candidate(
        'blocker',
        b.id,
        b.title,
        readRange(b.start_at, b.end_at, now),
        ['Sperrtermin', name],
        [b.note, name],
      );
    }),
  ];

  const matches = candidates
    .filter((c) => words.every((word) => contains(c.text, word)))
    .sort(compare);
  return { hits: matches.slice(0, MAX_HITS).map((c) => c.hit), total: matches.length };
}
