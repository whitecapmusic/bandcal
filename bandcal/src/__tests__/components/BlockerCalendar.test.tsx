/**
 * Sperrkalender als Grid: Ansagen je Tag (D-16, D-21), Sperr-Streifen (D-17) und Tastatur.
 */
import { useState, type ComponentProps } from 'react';
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, fireEvent, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { addMonths, subMonths } from 'date-fns';
import { BlockerCalendar } from '@/components/blockers/BlockerCalendar';
import type { BandEvent, Blocker } from '@/lib/api';

const MEMBERS = [
  { id: 1, name: 'Anna' },
  { id: 2, name: 'Ben' },
  { id: 3, name: 'Cleo' },
  { id: 4, name: 'Dana' },
  { id: 5, name: 'Emil' },
  { id: 6, name: 'Finn' },
];

let nextId = 1;

function blocker(memberId: number, overrides: Partial<Blocker> = {}): Blocker {
  return {
    id: nextId++,
    member_id: memberId,
    start_at: '2026-06-15T10:00:00Z',
    end_at: '2026-06-15T12:00:00Z',
    title: 'Urlaub',
    note: null,
    manager_notes: null,
    all_day: 0,
    feed_uid: null,
    source: 'manual',
    recurrence_group_id: null,
    created_at: '2026-01-01T00:00:00Z',
    deletable: 1,
    ...overrides,
  };
}

function bandEvent(id: number, title: string): BandEvent {
  return {
    id,
    uid: `uid-${id}`,
    title,
    event_type: 'Gig',
    start_at: '2026-06-15T18:00:00Z',
    end_at: '2026-06-15T23:00:00Z',
  } as BandEvent;
}

function calendar(props: Partial<ComponentProps<typeof BlockerCalendar>> = {}) {
  return (
    <BlockerCalendar
      blockers={[]}
      bandEvents={[]}
      memberColorMap={{}}
      visibleMembers={new Set(MEMBERS.map((m) => m.id))}
      members={MEMBERS}
      currentMonth={new Date(2026, 5, 1)}
      onPrevMonth={() => {}}
      onNextMonth={() => {}}
      onToday={() => {}}
      onBlockerClick={() => {}}
      onDayClick={() => {}}
      {...props}
    />
  );
}

/** Zelle über den Datumsteil am Anfang ihres Labels. */
function cell(date: string): HTMLElement {
  const el = document.querySelector<HTMLElement>(`[role="gridcell"][aria-label^="${date}"]`);
  if (!el) throw new Error(`Keine Zelle für ${date}`);
  return el;
}

const JUNE_15 = 'Montag, 15. Juni 2026';
const label = () => cell(JUNE_15).getAttribute('aria-label');

beforeEach(() => {
  nextId = 1;
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-06-15T12:00:00'));
});

afterEach(() => {
  vi.useRealTimers();
});

describe('BlockerCalendar Tageslabel', () => {
  it('nennt einen Tag ohne Sperre frei', () => {
    render(calendar({ members: [MEMBERS[0]], visibleMembers: new Set([1]) }));
    expect(label()).toBe(`${JUNE_15}, frei`);
  });

  it('nennt jedes gesperrte Mitglied genau einmal', () => {
    render(calendar({ blockers: [blocker(1), blocker(1), blocker(2)] }));
    expect(label()).toBe(`${JUNE_15}, belegt: Anna, Ben`);
  });

  it('nennt auch die Mitglieder hinter „+N“', () => {
    render(calendar({ blockers: MEMBERS.map((m) => blocker(m.id)) }));
    expect(label()).toBe(`${JUNE_15}, belegt: Anna, Ben, Cleo, Dana, Emil, Finn`);
    expect(within(cell(JUNE_15)).getAllByTitle('Urlaub')).toHaveLength(4);
    expect(within(cell(JUNE_15)).getByText('+2')).toBeInTheDocument();
  });

  it('nennt ein ausgeblendetes, gesperrtes Mitglied und sagt nicht frei', () => {
    render(calendar({ blockers: [blocker(2)], visibleMembers: new Set([1]) }));
    expect(label()).toBe(`${JUNE_15}, keine sichtbare Sperre; ausgeblendet und gesperrt: Ben`);
    expect(label()).not.toContain('frei');
    expect(screen.queryByTitle('Urlaub')).toBeNull();
  });

  it('nennt sichtbar und ausgeblendet Gesperrte getrennt', () => {
    render(calendar({ blockers: [blocker(1), blocker(2)], visibleMembers: new Set([1]) }));
    expect(label()).toBe(`${JUNE_15}, belegt: Anna; ausgeblendet und gesperrt: Ben`);
  });

  it('nennt den Tag frei, wenn das ausgeblendete Mitglied nicht gesperrt ist', () => {
    render(calendar({ blockers: [], visibleMembers: new Set([1]) }));
    expect(label()).toBe(`${JUNE_15}, frei`);
  });

  it('sagt nicht frei, wenn alle ausgeblendet sind und einer gesperrt ist', () => {
    render(calendar({ blockers: [blocker(3)], visibleMembers: new Set<number>() }));
    expect(label()).toBe(`${JUNE_15}, keine sichtbare Sperre; ausgeblendet und gesperrt: Cleo`);
  });

  it('nennt ein ausgeblendetes Mitglied an jedem Tag seiner Sperre', () => {
    render(
      calendar({
        blockers: [blocker(2, { end_at: '2026-06-16T12:00:00Z' })],
        visibleMembers: new Set([1]),
      }),
    );
    for (const day of [JUNE_15, 'Dienstag, 16. Juni 2026']) {
      expect(cell(day).getAttribute('aria-label')).toContain('ausgeblendet und gesperrt: Ben');
    }
    expect(cell('Mittwoch, 17. Juni 2026').getAttribute('aria-label')).toMatch(/, frei$/);
  });

  it('zählt Sperren von Mitgliedern außerhalb beider Mengen nicht', () => {
    render(calendar({ blockers: [blocker(99)] }));
    expect(label()).toBe(`${JUNE_15}, frei`);
  });

  it('hängt alle Terminnamen des Tages an', () => {
    render(
      calendar({
        bandEvents: [bandEvent(1, 'Gig in Köln'), bandEvent(2, 'Probe'), bandEvent(3, 'Foto')],
      }),
    );
    expect(label()).toBe(`${JUNE_15}, frei; Termine: Gig in Köln, Probe, Foto`);
  });

  it('nennt ohne bekannte Mitglieder nur Datum und Termine, keinen Zustand', () => {
    render(calendar({ blockers: [blocker(1)], members: [] }));
    expect(label()).toBe(JUNE_15);
  });
});

describe('BlockerCalendar Sperr-Streifen', () => {
  it('hat ein Label mit Name und Titel, ist kein Tab-Stopp und behält den title', () => {
    render(calendar({ blockers: [blocker(1)] }));
    const strip = screen.getByRole('button', { name: 'Sperre für Anna: Urlaub' });
    expect(strip).toHaveAttribute('tabindex', '-1');
    expect(strip).toHaveAttribute('title', 'Urlaub');
  });

  it('nennt ohne Titel nur das Mitglied, unbekannte Mitglieder als „Unbekannt“', () => {
    render(
      calendar({
        blockers: [blocker(1, { title: '' }), blocker(99, { title: 'Arzt' })],
        visibleMembers: new Set([1, 99]),
      }),
    );
    expect(screen.getByRole('button', { name: 'Sperre für Anna' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Sperre für Unbekannt: Arzt' })).toBeInTheDocument();
  });

  it('meldet beim Klick nur die Sperre, nicht den Tag', () => {
    const onBlockerClick = vi.fn();
    const onDayClick = vi.fn();
    render(calendar({ blockers: [blocker(1)], onBlockerClick, onDayClick }));
    fireEvent.click(screen.getByTitle('Urlaub'));
    expect(onBlockerClick).toHaveBeenCalledTimes(1);
    expect(onDayClick).toHaveBeenCalledTimes(0);
  });
});

describe('BlockerCalendar Rollen', () => {
  it('ist ein Grid mit Wochentagskopf, einer Zeile je Woche und einer Zelle je Tag', () => {
    render(calendar());
    const grid = screen.getByRole('grid', { name: 'Sperrkalender Juni 2026' });
    expect(within(grid).getAllByRole('columnheader')).toHaveLength(7);
    // Kopfzeile + fünf Wochen
    const rows = within(grid).getAllByRole('row');
    expect(rows).toHaveLength(6);
    expect(within(grid).getAllByRole('gridcell')).toHaveLength(35);
    for (const row of rows) {
      expect(row.children).toHaveLength(7);
      for (const child of row.children) {
        expect(['columnheader', 'gridcell']).toContain(child.getAttribute('role'));
      }
    }
    // Kette grid -> row | rowgroup -> row
    for (const child of grid.children) {
      expect(['row', 'rowgroup']).toContain(child.getAttribute('role'));
    }
    // Die Monatsnavigation liegt außerhalb
    expect(within(grid).queryByRole('button', { name: 'Nächster Monat' })).toBeNull();
  });
});

/** Alle Zellen, die in der Tab-Reihenfolge stehen. */
function tabStops(): HTMLElement[] {
  return [...document.querySelectorAll<HTMLElement>('[role="gridcell"][tabindex="0"]')];
}

function expectTabStop(date: string) {
  expect(tabStops()).toEqual([cell(date)]);
}

/** Kalender mit echtem Monatswechsel, davor und danach je ein fokussierbarer Nachbar. */
function Host(props: Partial<ComponentProps<typeof BlockerCalendar>>) {
  const [month, setMonth] = useState(new Date(2026, 5, 1));
  return (
    <>
      {calendar({
        currentMonth: month,
        onPrevMonth: () => setMonth((m) => subMonths(m, 1)),
        onNextMonth: () => setMonth((m) => addMonths(m, 1)),
        onToday: () => setMonth(new Date()),
        ...props,
      })}
      <button type="button">danach</button>
    </>
  );
}

describe('BlockerCalendar Tab-Stopp', () => {
  it('liegt auf heute, wenn heute im angezeigten Monat ist', () => {
    render(calendar());
    expectTabStop(JUNE_15);
  });

  it('liegt sonst auf dem Ersten, auch wenn heute als Nachbartag sichtbar wäre', () => {
    vi.setSystemTime(new Date('2026-06-30T12:00:00'));
    render(calendar({ currentMonth: new Date(2026, 6, 1) }));
    expectTabStop('Mittwoch, 1. Juli 2026');
  });

  it('wandert mit dem Klick auf einen Tag, nicht mit dem Klick auf einen Streifen', async () => {
    const user = userEvent.setup();
    render(calendar({ blockers: [blocker(1)] }));
    await user.click(cell('Donnerstag, 18. Juni 2026'));
    expectTabStop('Donnerstag, 18. Juni 2026');
    await user.click(screen.getByTitle('Urlaub'));
    expectTabStop('Donnerstag, 18. Juni 2026');
  });

  it('bleibt nach dem Monatswechsel genau einmal, der Fokus bleibt auf dem Knopf', async () => {
    const user = userEvent.setup();
    render(<Host />);
    // Der 30. Juni ist im Juli noch als Nachbartag sichtbar.
    await user.click(cell('Dienstag, 30. Juni 2026'));
    const next = screen.getByRole('button', { name: 'Nächster Monat' });
    await user.click(next);
    expect(next).toHaveFocus();
    expectTabStop('Mittwoch, 1. Juli 2026');
    await user.click(screen.getByRole('button', { name: 'Vorheriger Monat' }));
    await user.click(screen.getByRole('button', { name: 'Vorheriger Monat' }));
    expectTabStop('Freitag, 1. Mai 2026');
  });
});

describe('BlockerCalendar Tasten', () => {
  it('geht mit den Pfeilen tage- und wochenweise, mit Pos1 und Ende an die Wochenränder', async () => {
    const user = userEvent.setup();
    render(calendar());
    cell(JUNE_15).focus();
    const steps: [string, string][] = [
      ['{ArrowRight}', 'Dienstag, 16. Juni 2026'],
      ['{ArrowDown}', 'Dienstag, 23. Juni 2026'],
      ['{ArrowLeft}', 'Montag, 22. Juni 2026'],
      ['{ArrowUp}', JUNE_15],
      ['{ArrowRight}{ArrowRight}', 'Mittwoch, 17. Juni 2026'],
      ['{Home}', JUNE_15],
      ['{End}', 'Sonntag, 21. Juni 2026'],
    ];
    for (const [keys, date] of steps) {
      await user.keyboard(keys);
      expect(cell(date)).toHaveFocus();
      expectTabStop(date);
    }
  });

  it('tut am ersten und letzten sichtbaren Tag nichts und wechselt den Monat nicht', async () => {
    const user = userEvent.setup();
    const onPrevMonth = vi.fn();
    const onNextMonth = vi.fn();
    render(calendar({ onPrevMonth, onNextMonth }));
    const first = 'Montag, 1. Juni 2026';
    const last = 'Sonntag, 5. Juli 2026';

    cell(first).focus();
    for (const key of ['{ArrowLeft}', '{ArrowUp}']) {
      await user.keyboard(key);
      expect(cell(first)).toHaveFocus();
    }
    cell(last).focus();
    for (const key of ['{ArrowRight}', '{ArrowDown}']) {
      await user.keyboard(key);
      expect(cell(last)).toHaveFocus();
    }
    expect(onPrevMonth).toHaveBeenCalledTimes(0);
    expect(onNextMonth).toHaveBeenCalledTimes(0);
  });

  it('erreicht die Tage des Nachbarmonats', async () => {
    const user = userEvent.setup();
    render(calendar());
    cell('Dienstag, 30. Juni 2026').focus();
    await user.keyboard('{ArrowRight}');
    expect(cell('Mittwoch, 1. Juli 2026')).toHaveFocus();
    expectTabStop('Mittwoch, 1. Juli 2026');
  });

  it('verhindert das Scrollen bei behandelten Tasten, lässt andere durch', () => {
    render(calendar());
    const day = cell(JUNE_15);
    day.focus();
    for (const key of ['ArrowDown', 'ArrowUp', 'Home', 'End', 'Enter', ' ']) {
      // false heißt: preventDefault wurde gerufen
      expect(fireEvent.keyDown(day, { key })).toBe(false);
    }
    expect(fireEvent.keyDown(day, { key: 'a' })).toBe(true);
  });

  it.each([
    ['freiem', 'Dienstag, 16. Juni 2026', 16],
    ['belegtem', JUNE_15, 15],
  ])('meldet mit Enter und Leertaste auf %s Tag den Tag', async (_name, date, dayOfMonth) => {
    const user = userEvent.setup();
    const onDayClick = vi.fn();
    const onBlockerClick = vi.fn();
    render(calendar({ blockers: [blocker(1)], onDayClick, onBlockerClick }));
    cell(date).focus();
    for (const key of ['{Enter}', ' ']) {
      onDayClick.mockClear();
      await user.keyboard(key);
      expect(onDayClick).toHaveBeenCalledTimes(1);
      expect(onDayClick).toHaveBeenCalledWith(new Date(2026, 5, dayOfMonth));
    }
    expect(onBlockerClick).toHaveBeenCalledTimes(0);
  });

  it('lässt Tasten auf einem Streifen beim Streifen', () => {
    const onDayClick = vi.fn();
    const onBlockerClick = vi.fn();
    render(calendar({ blockers: [blocker(1)], onDayClick, onBlockerClick }));
    const strip = screen.getByTitle('Urlaub');
    strip.focus();
    fireEvent.keyDown(strip, { key: 'ArrowRight' });
    expect(strip).toHaveFocus();
    fireEvent.keyDown(strip, { key: 'Enter' });
    expect(onBlockerClick).toHaveBeenCalledTimes(1);
    expect(onDayClick).toHaveBeenCalledTimes(0);
  });

  it('führt mit Tab aus dem Grid heraus, nicht auf einen Streifen', async () => {
    const user = userEvent.setup();
    render(<Host blockers={[blocker(1)]} />);
    cell(JUNE_15).focus();
    await user.tab();
    expect(screen.getByRole('button', { name: 'danach' })).toHaveFocus();
    await user.tab({ shift: true });
    expect(cell(JUNE_15)).toHaveFocus();
  });
});
