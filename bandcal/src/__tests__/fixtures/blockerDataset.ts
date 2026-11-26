import type { Blocker, Member } from '@/lib/api';

/**
 * Deterministischer Datensatz in der Form der realen Phase-3-Messung (D-03):
 * 1471 Blocker = 1364 manuelle in 6 Serien (730/260/200/90/50/34) + 107 Feed-Blocker,
 * verteilt ueber mindestens zwei Jahre. Kein Math.random, Anker ist ein fester
 * Kalendertag (2026-01-01), nie "jetzt" -- sonst messen Vorher-/Nachher-Laeufe
 * unterschiedliche Daten.
 */

/** mulberry32: kleiner, seedbarer PRNG (reicht fuer Testdaten). */
function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const ANCHOR_MS = Date.UTC(2026, 0, 1);
const DAY_MS = 24 * 60 * 60 * 1000;

/** App-Format: Z-Suffix steht fuer lokale Wandzeit (CLAUDE.md, lib/dates.ts). */
function iso(dayOffset: number, hour: number, minute: number, second = 0): string {
  const d = new Date(ANCHOR_MS + dayOffset * DAY_MS);
  const y = d.getUTCFullYear();
  const mo = String(d.getUTCMonth() + 1).padStart(2, '0');
  const da = String(d.getUTCDate()).padStart(2, '0');
  const hh = String(hour).padStart(2, '0');
  const mm = String(minute).padStart(2, '0');
  const ss = String(second).padStart(2, '0');
  return `${y}-${mo}-${da}T${hh}:${mm}:${ss}.000Z`;
}

const SERIES: { size: number; stepDays: number; allDay: boolean }[] = [
  { size: 730, stepDays: 1, allDay: true },
  { size: 260, stepDays: 7, allDay: false },
  { size: 200, stepDays: 7, allDay: false },
  { size: 90, stepDays: 7, allDay: false },
  { size: 50, stepDays: 7, allDay: false },
  { size: 34, stepDays: 7, allDay: false },
];

const FEED_COUNT = 107;
const MEMBER_COUNT = 5;

export function makeBlockerDataset(seed = 1471): { blockers: Blocker[]; members: Member[] } {
  const rand = mulberry32(seed);

  const names = ['Anna Adler', 'Ben Brandt', 'Clara Conrad', 'David Dorn', 'Eva Engel'];
  const members: Member[] = names.slice(0, MEMBER_COUNT).map((name, i) => ({
    id: i + 1,
    name,
    email: `member${i + 1}@testband.de`,
    role: i === 0 ? 'Musiker' : i === 4 ? 'Crew' : 'Musiker',
    instrument: null,
    tags: null,
    active: 1,
    created_at: '2026-01-01T10:00:00.000Z',
    updated_at: '2026-01-01T10:00:00.000Z',
  }));

  const blockers: Blocker[] = [];
  let nextId = 1;

  SERIES.forEach((series, seriesIdx) => {
    const memberId = (seriesIdx % MEMBER_COUNT) + 1;
    const groupId = `rg-perf-${seriesIdx + 1}`;
    for (let i = 0; i < series.size; i++) {
      const day = i * series.stepDays;
      const startHour = 8 + Math.floor(rand() * 10);
      blockers.push({
        id: nextId++,
        member_id: memberId,
        start_at: series.allDay ? iso(day, 0, 0, 0) : iso(day, startHour, 0),
        end_at: series.allDay ? iso(day, 23, 59, 59) : iso(day, startHour + 2, 0),
        title: `Serie ${seriesIdx + 1}`,
        note: null,
        manager_notes: null,
        all_day: series.allDay ? 1 : 0,
        feed_uid: null,
        source: 'manual',
        recurrence_group_id: groupId,
        created_at: '2026-01-01T10:00:00.000Z',
        deletable: 1,
      });
    }
  });

  // Feed-Blocker ueber zwei Jahre (730 Tage), reproduzierbar gestreut.
  for (let i = 0; i < FEED_COUNT; i++) {
    const day = Math.floor((i * 730) / FEED_COUNT + rand() * 5);
    const startHour = 7 + Math.floor(rand() * 12);
    const allDay = i % 4 === 0;
    blockers.push({
      id: nextId++,
      member_id: (i % MEMBER_COUNT) + 1,
      start_at: allDay ? iso(day, 0, 0, 0) : iso(day, startHour, 30),
      end_at: allDay ? iso(day, 23, 59, 59) : iso(day, startHour + 1, 30),
      title: `Feed-Termin ${i + 1}`,
      note: null,
      manager_notes: null,
      all_day: allDay ? 1 : 0,
      feed_uid: `feed-uid-perf-${i + 1}`,
      source: 'feed',
      recurrence_group_id: null,
      created_at: '2026-01-01T10:00:00.000Z',
      deletable: 0,
    });
  }

  return { blockers, members };
}
