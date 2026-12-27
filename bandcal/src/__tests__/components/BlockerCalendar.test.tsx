/**
 * Sperrkalender als Grid: Ansagen je Tag (D-16, D-21) und Sperr-Streifen (D-17).
 */
import type { ComponentProps } from 'react';
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, fireEvent, within } from '@testing-library/react';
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
