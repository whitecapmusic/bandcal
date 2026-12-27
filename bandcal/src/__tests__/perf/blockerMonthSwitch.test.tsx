/**
 * Messharness fuer den Monatswechsel auf der Sperrtermine-Seite (D-03).
 *
 * Warum so und nicht mit einem Zeit-Assert: In jsdom sind Zeiten nur relativ und
 * schwanken je Maschine und Lauf, die WebView-Zeit laesst sich hier gar nicht messen.
 * Deterministisch ist dagegen die Anzahl der parseLocalISO-Aufrufe pro Monatswechsel;
 * sie dient als Stellvertreter fuer die eigentliche Arbeit und traegt die strikte
 * Annahme (<= 200). Die < 100 ms-Pruefung laeuft nur mit PERF=1 und bleibt ein
 * Richtwert. Verbindlich ist die manuelle Pruefung in der echten App (siehe 05-12).
 *
 * Die strikte Annahme (<= 200 Parse-Aufrufe) ist seit 05-12 ein normaler Test; sie schlaegt
 * fehl, sobald memo(BlockerList/-Row) oder das Vorparsen im Kalender zurueckgenommen wird.
 */
import { Profiler, act, useState } from 'react';
import { describe, it, expect, vi, beforeAll, beforeEach, afterEach } from 'vitest';
import { render, screen, fireEvent, waitFor, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { format } from 'date-fns';
import { de } from 'date-fns/locale';
import { makeBlockerDataset } from '@/__tests__/fixtures/blockerDataset';
import { parseLocalISO } from '@/lib/dates';
import Sperrtermine from '@/routes/Sperrtermine';
import { BlockerList } from '@/components/blockers/BlockerList';
import { BlockerCalendar } from '@/components/blockers/BlockerCalendar';
import type { Blocker } from '@/lib/api';

// parseLocalISO zaehlen, ohne das Verhalten zu aendern (Original wird durchgereicht).
vi.mock('@/lib/dates', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/dates')>();
  return { ...original, parseLocalISO: vi.fn(original.parseLocalISO) };
});

const dataset = makeBlockerDataset();

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      listBlockers: () => Promise.resolve(dataset.blockers),
      listMembers: () => Promise.resolve(dataset.members),
      listEvents: () => Promise.resolve([]),
      getBlockerSeriesScope: () => Promise.resolve(null),
      deleteBlocker: () => Promise.resolve(null),
    },
  };
});

// Kein SyncProvider noetig: Sperrtermine nutzt nur triggerFullSync.
vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ triggerFullSync: vi.fn(() => Promise.resolve()) }),
}));

const WARMUP_SWITCHES = 2;
const MEASURED_SWITCHES = 7;

/** Letzter DOM-Zustand der Messung: schuetzt davor, dass ein leeres Rendering 0 Aufrufe 'besteht'. */
let lastDom = { listGroups: 0, dayCells: 0, bars: 0 };

interface SwitchSample {
  parseCalls: number;
  actualDuration: number;
  wallMs: number;
}

function median(values: number[]): number {
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 1 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}

/** Rendert die echte Route und misst MEASURED_SWITCHES Monatswechsel nach einem Warm-up. */
async function measureMonthSwitches(): Promise<SwitchSample[]> {
  let profilerSum = 0;
  const onRender = (_id: string, _phase: string, actualDuration: number) => {
    profilerSum += actualDuration;
  };

  render(
    <MemoryRouter>
      <Profiler id="sperrtermine" onRender={onRender}>
        <Sperrtermine />
      </Profiler>
    </MemoryRouter>,
  );

  // Warten, bis Daten geladen und die Liste Zeilen zeigt.
  // Billiger DOM-Check statt Text-Query: bei ~1500 Zeilen waere findAllByText selbst der Engpass.
  await waitFor(() => expect(document.querySelector('[data-date]')).not.toBeNull(), {
    timeout: 15000,
  });
  // getByLabelText statt getByRole: die Rollen-Query berechnet den Accessibility-Tree des
  // gesamten DOMs und brauchte bei ~1500 Zeilen ~50 s (der Button hat aria-label 'Nächster Monat').
  const nextButton = screen.getByLabelText('Nächster Monat');

  const parseMock = vi.mocked(parseLocalISO);
  const samples: SwitchSample[] = [];

  for (let i = 0; i < WARMUP_SWITCHES + MEASURED_SWITCHES; i++) {
    const callsBefore = parseMock.mock.calls.length;
    profilerSum = 0;
    const t0 = performance.now();
    act(() => {
      fireEvent.click(nextButton);
    });
    const wallMs = performance.now() - t0;
    if (i >= WARMUP_SWITCHES) {
      samples.push({
        parseCalls: parseMock.mock.calls.length - callsBefore,
        actualDuration: profilerSum,
        wallMs,
      });
    }
  }
  lastDom = {
    listGroups: document.querySelectorAll('[data-date]').length,
    dayCells: document.querySelectorAll('[role="gridcell"][aria-label]').length,
    bars: document.querySelectorAll('[role="gridcell"] [role="button"][title]').length,
  };
  return samples;
}

beforeAll(() => {
  // react-resizable-panels braucht ResizeObserver, den jsdom nicht liefert.
  if (typeof globalThis.ResizeObserver === 'undefined') {
    globalThis.ResizeObserver = class {
      observe() {}
      unobserve() {}
      disconnect() {}
    };
  }
});

let warnCalls = 0;

beforeEach(() => {
  // BlockerList parst den dateKey ohne Z und warnt dabei pro Gruppe (bestehendes Verhalten).
  // Der Aufruf bleibt echt, nur die Ausgabe wird unterdrueckt und mitgezaehlt.
  warnCalls = 0;
  vi.spyOn(console, 'warn').mockImplementation(() => {
    warnCalls++;
  });
  // Nur Date einfrieren: Timer, Promises und requestAnimationFrame bleiben echt,
  // damit React und findBy* normal laufen. Juni 2026 liegt im Datensatz (ab 2026-01-01).
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-06-15T12:00:00'));
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

// Die Messung dauert mehrere Sekunden: einmal ausfuehren, alle Tests lesen dasselbe Ergebnis.
let samplesPromise: Promise<SwitchSample[]> | null = null;
function getSamples(): Promise<SwitchSample[]> {
  samplesPromise ??= measureMonthSwitches();
  return samplesPromise;
}

describe('Sperrtermine Monatswechsel (D-03 Messung)', () => {
  it('dataset has the Phase-3 shape', () => {
    const { blockers, members } = makeBlockerDataset();
    const manual = blockers.filter((b) => b.source === 'manual');
    const feed = blockers.filter((b) => b.source === 'feed');
    const seriesSizes = new Map<string, number>();
    for (const b of manual) {
      const key = b.recurrence_group_id ?? '';
      seriesSizes.set(key, (seriesSizes.get(key) ?? 0) + 1);
    }
    expect(blockers).toHaveLength(1471);
    expect(manual).toHaveLength(1364);
    expect(feed).toHaveLength(107);
    expect(Math.max(...seriesSizes.values())).toBe(730);
    expect([...seriesSizes.values()].sort((a, b) => b - a)).toEqual([730, 260, 200, 90, 50, 34]);
    expect(members).toHaveLength(5);
    // deterministisch: zweimal erzeugt -> identisch
    expect(makeBlockerDataset()).toEqual(makeBlockerDataset());
  });

  it('measures the month switch', async () => {
    const samples = await getSamples();
    const parse = samples.map((s) => s.parseCalls);
    const duration = samples.map((s) => s.actualDuration);
    const wall = samples.map((s) => s.wallMs);
    const fmt = (v: number[]) =>
      `median ${median(v).toFixed(1)} / max ${Math.max(...v).toFixed(1)}`;
    console.log(
      [
        `[perf] Monatswechsel x${MEASURED_SWITCHES} (nach ${WARMUP_SWITCHES} Warm-up), ${dataset.blockers.length} Blocker`,
        `[perf] parseLocalISO per switch: ${fmt(parse)}`,
        `[perf] Profiler actualDuration ms: ${fmt(duration)}`,
        `[perf] wall ms: ${fmt(wall)}`,
        `[perf] console.warn calls (gesamt, inkl. Laden): ${warnCalls}`,
      ].join('\n'),
    );
    expect(samples).toHaveLength(MEASURED_SWITCHES);
  }, 60000);
  // PERF-03/04 Ziel: vorher ~10^5 Aufrufe pro Wechsel (42 Zellen x n x 2 plus ein Parse-Durchlauf
  // pro Listenzeile). Konkrete Zahl statt "irgendein Fehler": ein kaputtes Harness faellt durch.
  it('parses at most 200 dates per month switch (PERF-03/04 target)', async () => {
    const samples = await getSamples();
    expect(samples).toHaveLength(MEASURED_SWITCHES);
    expect(median(samples.map((s) => s.parseCalls))).toBeLessThanOrEqual(200);
    // Die Seite war wirklich gefuellt (Liste + Kalender), sonst waere 0 Aufrufe wertlos.
    expect(lastDom.listGroups).toBeGreaterThan(100);
    expect(lastDom.dayCells).toBeGreaterThanOrEqual(35);
    expect(lastDom.bars).toBeGreaterThan(0);
  }, 60000);

  // jsdom-Zeit ist relativ, daher nur auf Anforderung (PERF=1 npm run test).
  it.runIf(process.env.PERF === '1')(
    'month switch renders under 100 ms (D-03)',
    async () => {
      const samples = await getSamples();
      expect(median(samples.map((s) => s.actualDuration))).toBeLessThan(100);
    },
    60000,
  );
});

// PERF-04: Die Liste darf bei einem Monatswechsel (= unabhaengiger State im Elternteil,
// gleiche Props) gar nicht neu rendern. Ohne memo(BlockerList) parst jeder Wechsel alle
// Zeilen neu; das Ergebnis ist konkret 0 Aufrufe, nicht "irgendein Fehler".
describe('BlockerList Monatswechsel (PERF-04)', () => {
  const colorMap: Record<number, string> = {};
  dataset.members.forEach((m, i) => {
    colorMap[m.id] = `#00${i}0${i}0`;
  });
  const noop = () => {};
  const onEdit = (_b: Blocker) => {};

  function Host() {
    const [tick, setTick] = useState(0);
    return (
      <div>
        <button type="button" onClick={() => setTick((t) => t + 1)}>
          unrelated-{tick}
        </button>
        <BlockerList
          blockers={dataset.blockers}
          members={dataset.members}
          memberColorMap={colorMap}
          memberFilter={null}
          onMemberFilterChange={noop}
          includePast={false}
          onIncludePastChange={noop}
          onEdit={onEdit}
          onDeleted={noop}
        />
      </div>
    );
  }

  it('list does not re-parse on month switch (PERF-04)', () => {
    // Render-Sonde: der Listenrumpf ruft pro Ausfuehrung members.filter (activeMembers) auf.
    // Ein Profiler taugt nicht: er committet selbst, sobald das Elternteil neu rendert.
    const filterSpy = vi.spyOn(dataset.members, 'filter');
    render(<Host />);
    const rows = document.querySelectorAll('[data-date]').length;
    // Sicherheitsnetz gegen ein leeres/kaputtes Rendering und gegen eine tote Sonde.
    expect(rows).toBeGreaterThan(100);
    expect(filterSpy).toHaveBeenCalled();
    const parseMock = vi.mocked(parseLocalISO);
    parseMock.mockClear();
    filterSpy.mockClear();
    act(() => {
      fireEvent.click(screen.getByText(/^unrelated-0$/));
    });
    expect(screen.getByText('unrelated-1')).toBeTruthy();
    // Gruppierung und Zeilen memoisiert: kein Re-Parse.
    expect(parseMock).toHaveBeenCalledTimes(0);
    // memo(BlockerList): der Listenrumpf lief gar nicht erneut.
    expect(filterSpy).toHaveBeenCalledTimes(0);
  }, 60000);
});

describe('BlockerCalendar Randfaelle (PERF-03)', () => {
  const base: Blocker = {
    id: 1,
    member_id: 1,
    start_at: '2026-01-31T23:00:00Z',
    end_at: '2026-02-01T01:00:00Z',
    title: 'Nachtschicht',
    note: null,
    manager_notes: null,
    all_day: 0,
    feed_uid: null,
    source: 'manual',
    recurrence_group_id: null,
    created_at: '2026-01-01T00:00:00Z',
    deletable: 1,
  };

  function renderCalendar(blockers: Blocker[], month: Date) {
    return render(
      <BlockerCalendar
        blockers={blockers}
        bandEvents={[]}
        memberColorMap={{ 1: '#123456' }}
        visibleMembers={new Set([1])}
        members={[{ id: 1, name: 'Mitglied 1' }]}
        currentMonth={month}
        onPrevMonth={() => {}}
        onNextMonth={() => {}}
        onToday={() => {}}
        onBlockerClick={() => {}}
        onDayClick={() => {}}
      />,
    );
  }

  // Das Label geht nach dem Datum weiter (frei/belegt), deshalb nur der Zeilenanfang.
  const cellLabel = (d: Date) => new RegExp(`^${format(d, 'EEEE, d. MMMM yyyy', { locale: de })}`);

  it.each([
    ['Januar', new Date(2026, 0, 15)],
    ['Februar', new Date(2026, 1, 15)],
  ])('blocker across midnight shows on both day cells in %s view', (_name, month) => {
    renderCalendar([base], month);
    for (const day of [new Date(2026, 0, 31), new Date(2026, 1, 1)]) {
      const cell = screen.getByLabelText(cellLabel(day));
      expect(within(cell).getByTitle('Nachtschicht')).toBeTruthy();
    }
    // und nur dort
    expect(screen.getAllByTitle('Nachtschicht')).toHaveLength(2);
  });

  it('zero blockers renders all day cells without bars', () => {
    renderCalendar([], new Date(2026, 5, 15));
    // Juni 2026: Mo 1.6. bis So 5.7. = 35 Zellen
    expect(document.querySelectorAll('[role="gridcell"][aria-label]')).toHaveLength(35);
    expect(document.querySelectorAll('[role="gridcell"] [role="button"][title]')).toHaveLength(0);
  });

  it('multi-day blocker fills every day of its range exactly once, hidden members excluded', () => {
    const multi: Blocker = {
      ...base,
      id: 2,
      title: 'Urlaub',
      start_at: '2026-06-10T00:00:00Z',
      end_at: '2026-06-12T23:59:59Z',
    };
    const hidden: Blocker = { ...base, id: 3, member_id: 2, title: 'Unsichtbar' };
    renderCalendar([multi, hidden], new Date(2026, 5, 15));
    expect(screen.getAllByTitle('Urlaub')).toHaveLength(3);
    expect(screen.queryByTitle('Unsichtbar')).toBeNull();
  });
});

describe('BlockerList Reihenfolge (PERF-04)', () => {
  it('date groups and rows keep the pre-change order and labels', () => {
    // Jeder dritte Blocker, damit Serien-/Feed-Termine gemischt und nicht vorsortiert ankommen.
    const subset = dataset.blockers.filter((_, i) => i % 3 === 0);
    const colorMap: Record<number, string> = {};
    render(
      <BlockerList
        blockers={subset}
        members={dataset.members}
        memberColorMap={colorMap}
        memberFilter={null}
        onMemberFilterChange={() => {}}
        includePast={false}
        onIncludePastChange={() => {}}
        onEdit={() => {}}
      />,
    );

    // Erwartung unabhaengig berechnet: Gruppenschluessel aufsteigend, Zeilen in Eingabereihenfolge.
    const byKey = new Map<string, Blocker[]>();
    for (const b of subset) {
      const key = format(parseLocalISO(b.start_at), 'yyyy-MM-dd');
      byKey.set(key, [...(byKey.get(key) ?? []), b]);
    }
    const expectedKeys = [...byKey.keys()].sort();
    const expectedIds = expectedKeys.flatMap((k) => byKey.get(k)!.map((b) => b.id));

    const headers = [...document.querySelectorAll('[data-date]')];
    expect(headers.map((h) => h.getAttribute('data-date'))).toEqual(expectedKeys);
    expect(expectedKeys.length).toBeGreaterThan(50);

    const rowIds = [...document.querySelectorAll('button[aria-controls^="blocker-detail-"]')].map(
      (el) => Number(el.getAttribute('aria-controls')!.replace('blocker-detail-', '')),
    );
    expect(rowIds).toEqual(expectedIds);

    // Label des ersten Tages wie zuvor: Wochentag, dd.MM.yyyy (CSS-capitalize aendert nur die Darstellung).
    const firstDate = parseLocalISO(byKey.get(expectedKeys[0])![0].start_at);
    expect(headers[0].textContent).toBe(format(firstDate, 'EEEE, dd.MM.yyyy', { locale: de }));
  });
});
