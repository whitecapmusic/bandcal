import { describe, it, expect, afterEach, vi } from 'vitest';
import { act, renderHook } from '@testing-library/react';
import { searchEntries } from '@/lib/searchEntries';
import { clearJumpTarget, setJumpTarget, useJumpTarget } from '@/lib/jumpTarget';
import type { BandEvent, Blocker, Member } from '@/lib/api';

const NOW = new Date('2027-01-15T12:00:00');

function event(id: number, patch: Partial<BandEvent> = {}): BandEvent {
  return {
    id,
    uid: `uid-${id}`,
    title: `Termin ${id}`,
    start_at: '2027-02-14T20:00:00.000Z',
    end_at: '2027-02-14T23:00:00.000Z',
    location: null,
    description: null,
    manager_notes: null,
    all_day: 0,
    event_type: 'Gig',
    status: 'TENTATIVE',
    sequence: 0,
    created_at: '2027-01-01T00:00:00.000Z',
    updated_at: '2027-01-01T00:00:00.000Z',
    ...patch,
  };
}

function blocker(id: number, patch: Partial<Blocker> = {}): Blocker {
  return {
    id,
    member_id: 1,
    start_at: '2027-03-01T00:00:00.000Z',
    end_at: '2027-03-01T23:59:59.000Z',
    title: `Sperre ${id}`,
    note: null,
    manager_notes: null,
    all_day: 1,
    feed_uid: null,
    source: 'manual',
    recurrence_group_id: null,
    created_at: '2027-01-01T00:00:00.000Z',
    deletable: 1,
    ...patch,
  };
}

const anna: Member = {
  id: 1,
  name: 'Änne Öztürk',
  email: 'aenne@example.com',
  role: 'Musiker',
  instrument: null,
  tags: null,
  active: 1,
  created_at: '2027-01-01T00:00:00.000Z',
  updated_at: '2027-01-01T00:00:00.000Z',
};

function search(query: string, events: BandEvent[] = [], blockers: Blocker[] = []) {
  return searchEntries({ query, events, blockers, members: [anna], now: NOW });
}

const ids = (result: ReturnType<typeof search>) => result.hits.map((h) => `${h.kind}-${h.id}`);

describe('searchEntries', () => {
  it('verlangt jedes Wort, egal in welcher Reihenfolge und Schreibung, auch bei Umlauten', () => {
    const events = [
      event(1, { title: 'Ärztefest', location: 'Köln Südstadt' }),
      event(2, { title: 'Ärztefest', location: 'Bonn' }),
    ];
    expect(ids(search('SÜDSTADT ärzte', events))).toEqual(['event-1']);
    expect(ids(search('  köln   ÄRZTE  ', events))).toEqual(['event-1']);
  });

  it('findet Umlaute auch in zerlegter Schreibweise aus fremden Feeds', () => {
    const events = [event(1, { title: 'Ärztefest'.normalize('NFD') })];
    expect(ids(search('ärzte', events))).toEqual(['event-1']);
  });

  it('durchsucht beim Termin Titel, Ort, Beschreibung, Typ und Status', () => {
    const events = [
      event(1, {
        title: 'Sommerfest',
        location: 'Marktplatz',
        description: 'Aufbau ab Mittag',
        event_type: 'Meeting',
        status: 'CONFIRMED',
      }),
    ];
    for (const query of ['sommer', 'marktplatz', 'aufbau', 'meeting', 'bestätigt']) {
      expect(ids(search(query, events)), query).toEqual(['event-1']);
    }
  });

  it('durchsucht beim Sperrtermin Titel, Notiz und Mitgliedsname', () => {
    const blockers = [blocker(7, { title: 'Urlaub', note: 'Kreta' })];
    for (const query of ['urlaub', 'kreta', 'öztürk']) {
      expect(ids(search(query, [], blockers)), query).toEqual(['blocker-7']);
    }
  });

  it('durchsucht Manager-Notizen nicht', () => {
    const events = [event(1, { manager_notes: 'Gagengeheimnis' })];
    const blockers = [blocker(2, { manager_notes: 'Gagengeheimnis' })];
    expect(search('gagengeheimnis', events, blockers)).toEqual({ hits: [], total: 0 });
    expect(search('termin', events, blockers).total).toBe(1);
  });

  it('findet den Tag mit und ohne Jahr', () => {
    const events = [event(1), event(2, { start_at: '2027-02-15T20:00:00.000Z' })];
    const blockers = [blocker(3, { start_at: '2027-02-14T00:00:00.000Z' })];
    expect(ids(search('14.02', events, blockers))).toContain('event-1');
    expect(ids(search('14.02.2027', events, blockers))).toContain('blocker-3');
    expect(ids(search('14.02.2027', events))).toEqual(['event-1']);
  });

  it('findet den Tag auch ohne führende Nullen', () => {
    const on = (day: string) => ({
      start_at: `${day}T20:00:00.000Z`,
      end_at: `${day}T23:00:00.000Z`,
    });
    const events = [event(1, on('2099-07-01')), event(2, on('2099-07-11'))];
    for (const query of ['1.7.2099', '1.07.2099', '01.7.2099', '1.7.']) {
      expect(ids(search(query, events)), query).toEqual(['event-1']);
    }
    const version = [event(3, { title: 'Fassung 1.7' })];
    expect(ids(search('1.7', version))).toEqual(['event-3']);
  });

  it('findet den Tag auch mit zweistelligem Jahr', () => {
    const on = (day: string) => ({
      start_at: `${day}T20:00:00.000Z`,
      end_at: `${day}T23:00:00.000Z`,
    });
    const events = [event(1, on('2026-12-24')), event(2, on('2025-12-24'))];
    expect(ids(search('24.12.26', events))).toEqual(['event-1']);
    const july = [event(3, on('2026-07-01'))];
    expect(ids(search('1.7.26', july))).toEqual(['event-3']);
    // Beim Tippen des vollen Jahres wird die Liste nie leer.
    for (const query of ['24.12.', '24.12.2', '24.12.20', '24.12.202', '24.12.2026']) {
      expect(ids(search(query, events)), query).toContain('event-1');
    }
  });

  it('findet einen mehrtägigen Eintrag auch über einen Tag in der Mitte', () => {
    const blockers = [
      blocker(3, { start_at: '2027-02-10T00:00:00.000Z', end_at: '2027-02-20T23:59:59.000Z' }),
    ];
    const result = search('14.02.2027', [], blockers);
    expect(ids(result)).toEqual(['blocker-3']);
    expect(result.hits[0].subtitle).toContain('10.02.2027 – 20.02.2027');
    expect(search('21.02.2027', [], blockers).total).toBe(0);
  });

  it('nennt Datum, Art und Name im Untertitel', () => {
    expect(search('termin', [event(1)]).hits[0]).toMatchObject({
      title: 'Termin 1',
      subtitle: '14.02.2027 · Termin',
      isPast: false,
    });
    expect(search('sperre', [], [blocker(2)]).hits[0].subtitle).toBe(
      '01.03.2027 · Sperrtermin · Änne Öztürk',
    );
  });

  it('sortiert kommende aufsteigend, danach vergangene absteigend', () => {
    const at = (day: string) => ({
      start_at: `${day}T10:00:00.000Z`,
      end_at: `${day}T11:00:00.000Z`,
    });
    const events = [
      event(1, at('2026-11-01')),
      event(2, at('2027-05-01')),
      event(3, at('2026-12-01')),
      event(4, at('2027-02-01')),
    ];
    const blockers = [blocker(5, at('2027-03-01'))];
    const result = search('e', events, blockers);
    expect(ids(result)).toEqual(['event-4', 'blocker-5', 'event-2', 'event-3', 'event-1']);
    expect(result.hits.map((h) => h.isPast)).toEqual([false, false, false, true, true]);
  });

  it('zählt einen laufenden Eintrag nicht als vergangen', () => {
    const blockers = [
      blocker(1, { start_at: '2027-01-10T00:00:00.000Z', end_at: '2027-01-20T23:59:59.000Z' }),
    ];
    expect(search('sperre', [], blockers).hits[0].isPast).toBe(false);
  });

  it('liefert höchstens 50 Treffer und die Gesamtzahl', () => {
    const events = Array.from({ length: 73 }, (_, i) => event(i + 1));
    const result = search('termin', events);
    expect(result.hits).toHaveLength(50);
    expect(result.total).toBe(73);
  });

  it('liefert bei leerer Eingabe nichts', () => {
    expect(search('termin', [event(1)]).total).toBe(1);
    expect(search('', [event(1)])).toEqual({ hits: [], total: 0 });
    expect(search('   ', [event(1)])).toEqual({ hits: [], total: 0 });
  });

  it('findet einen Eintrag mit unlesbarem Datum über den Titel und stellt ihn ans Ende', () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const events = [
      event(1, { title: 'Termin kaputt', start_at: 'quatsch', end_at: 'quatsch' }),
      event(2),
      event(3, { start_at: '2026-01-01T10:00:00.000Z', end_at: '2026-01-01T11:00:00.000Z' }),
    ];
    const result = search('termin', events);
    expect(ids(result)).toEqual(['event-2', 'event-3', 'event-1']);
    expect(result.hits[2]).toMatchObject({ subtitle: 'Termin', isPast: false });
    warn.mockRestore();
  });

  it('nennt ein unbekanntes Mitglied „Unbekannt“', () => {
    const result = search('unbekannt', [], [blocker(1, { member_id: 99 })]);
    expect(result.hits[0].subtitle).toContain('Unbekannt');
  });
});

describe('Sprungziel', () => {
  afterEach(() => act(() => clearJumpTarget()));

  it('meldet dasselbe Ziel beim zweiten Setzen erneut', () => {
    const { result } = renderHook(() => useJumpTarget('event'));
    expect(result.current).toBeNull();

    const target = { kind: 'event' as const, id: 3 };
    act(() => setJumpTarget(target));
    const first = result.current;
    expect(first).toEqual(target);

    act(() => setJumpTarget(target));
    expect(result.current).toEqual(target);
    expect(result.current).not.toBe(first);
  });

  it('zeigt jeder Seite nur ihre Art und lässt sich löschen', () => {
    const events = renderHook(() => useJumpTarget('event'));
    const blockers = renderHook(() => useJumpTarget('blocker'));

    act(() => setJumpTarget({ kind: 'event', id: 3 }));
    expect(events.result.current).toEqual({ kind: 'event', id: 3 });
    expect(blockers.result.current).toBeNull();

    act(() => clearJumpTarget());
    expect(events.result.current).toBeNull();
  });
});
