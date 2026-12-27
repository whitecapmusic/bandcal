import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, fireEvent, within } from '@testing-library/react';
import { AvailabilityMatrix } from '@/components/blockers/AvailabilityMatrix';
import { parseLocalISO } from '@/lib/dates';
import type { Blocker, Member } from '@/lib/api';
import { mockBlocker, mockMember } from '@/__tests__/fixtures/fixtures';

// parseLocalISO zählen, ohne das Verhalten zu ändern (Original wird durchgereicht).
vi.mock('@/lib/dates', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/dates')>();
  return { ...original, parseLocalISO: vi.fn(original.parseLocalISO) };
});

const anna: Member = { ...mockMember, id: 1, name: 'Anna' };
const ben: Member = { ...mockMember, id: 2, name: 'Ben' };
const members = [anna, ben];

const JANUAR = new Date(2027, 0, 1);
const FEBRUAR = new Date(2027, 1, 1);

/** Sperre im Projektformat (Z = Ortszeit). from/to: 'yyyy-MM-ddTHH:mm'. */
function sperre(
  id: number,
  from: string,
  to: string,
  title: string,
  extra: Partial<Blocker> = {},
): Blocker {
  return {
    ...mockBlocker,
    id,
    member_id: 1,
    start_at: `${from}:00.000Z`,
    end_at: `${to}:00.000Z`,
    title,
    all_day: 1,
    ...extra,
  };
}

const urlaub = sperre(1, '2027-01-03T00:00', '2027-01-05T23:59', 'Urlaub');
const arzt = sperre(2, '2027-01-03T14:00', '2027-01-03T18:00', 'Arzt', { all_day: 0 });

type MatrixProps = Parameters<typeof AvailabilityMatrix>[0];

function renderMatrix(props: Partial<MatrixProps> = {}) {
  const onBlockerClick = vi.fn();
  const onDayClick = vi.fn();
  const all: MatrixProps = {
    members,
    blockers: [],
    currentMonth: JANUAR,
    onBlockerClick,
    onDayClick,
    ...props,
  };
  const view = render(<AvailabilityMatrix {...all} />);
  return {
    onBlockerClick,
    onDayClick,
    rerender: (next: Partial<MatrixProps>) =>
      view.rerender(<AvailabilityMatrix {...all} {...next} />),
  };
}

/** Tageszelle über den Anfang ihres Labels: „Anna, 3. Januar 2027,“. */
function cell(name: string, day: number, monthYear = 'Januar 2027'): HTMLElement {
  const el = document.querySelector<HTMLElement>(`[aria-label^="${name}, ${day}. ${monthYear},"]`);
  if (!el) throw new Error(`Keine Zelle für ${name}, ${day}. ${monthYear}`);
  return el;
}

function label(name: string, day: number): string | null {
  return cell(name, day).getAttribute('aria-label');
}

function bars(): HTMLElement[] {
  return [...document.querySelectorAll<HTMLElement>('[role="button"][aria-label^="Sperre für"]')];
}

beforeEach(() => {
  // Nur Date einfrieren: „heute“ liegt außerhalb der getesteten Monate.
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-12-27T12:00:00'));
  vi.mocked(parseLocalISO).mockClear();
});

afterEach(() => {
  vi.useRealTimers();
});

describe('AvailabilityMatrix Ansagen (D-13)', () => {
  it('nennt ganztägige Sperren an jedem Tag, davor und danach frei', () => {
    renderMatrix({ blockers: [urlaub] });
    expect(label('Anna', 2)).toBe('Anna, 2. Januar 2027, frei');
    for (const day of [3, 4, 5]) {
      expect(label('Anna', day)).toBe(`Anna, ${day}. Januar 2027, belegt: Urlaub`);
    }
    expect(label('Anna', 6)).toBe('Anna, 6. Januar 2027, frei');
    expect(label('Ben', 3)).toBe('Ben, 3. Januar 2027, frei');
  });

  it('nennt bei Teilzeit am selben Tag die Spanne', () => {
    renderMatrix({ blockers: [arzt] });
    expect(label('Anna', 3)).toBe('Anna, 3. Januar 2027, belegt: Arzt, 14:00 bis 18:00 Uhr');
  });

  it('nennt bei Teilzeit über Tage „ab“ am Starttag und „bis“ am Endtag', () => {
    const tour = sperre(3, '2027-01-10T14:00', '2027-01-12T18:00', 'Tour', { all_day: 0 });
    renderMatrix({ blockers: [tour] });
    expect(label('Anna', 10)).toBe('Anna, 10. Januar 2027, belegt: Tour, ab 14:00 Uhr');
    expect(label('Anna', 11)).toBe('Anna, 11. Januar 2027, belegt: Tour');
    expect(label('Anna', 12)).toBe('Anna, 12. Januar 2027, belegt: Tour, bis 18:00 Uhr');
  });

  it('zählt mehrere Sperren an einem Tag auf', () => {
    renderMatrix({ blockers: [urlaub, arzt] });
    expect(label('Anna', 3)).toBe(
      'Anna, 3. Januar 2027, belegt, 2 Sperren: Urlaub; Arzt, 14:00 bis 18:00 Uhr',
    );
    expect(label('Anna', 4)).toBe('Anna, 4. Januar 2027, belegt: Urlaub');
  });

  it('sagt ohne Titel nur „belegt“, mit Uhrzeit bei Teilzeit', () => {
    renderMatrix({
      blockers: [
        sperre(4, '2027-01-07T00:00', '2027-01-07T23:59', ''),
        sperre(5, '2027-01-08T09:00', '2027-01-08T10:30', '', { all_day: 0 }),
        sperre(6, '2027-01-09T00:00', '2027-01-09T23:59', ''),
        sperre(7, '2027-01-09T00:00', '2027-01-09T23:59', 'Messe'),
      ],
    });
    expect(label('Anna', 7)).toBe('Anna, 7. Januar 2027, belegt');
    expect(label('Anna', 8)).toBe('Anna, 8. Januar 2027, belegt, 09:00 bis 10:30 Uhr');
    expect(label('Anna', 9)).toBe('Anna, 9. Januar 2027, belegt, 2 Sperren: ohne Titel; Messe');
  });

  it('gibt Umlaute, Anführungszeichen und spitze Klammern unverändert wieder', () => {
    const title = 'Übung "laut" <b>Gäste</b>';
    renderMatrix({ blockers: [sperre(8, '2027-01-20T00:00', '2027-01-20T23:59', title)] });
    expect(label('Anna', 20)).toBe(`Anna, 20. Januar 2027, belegt: ${title}`);
    expect(document.querySelector('b')).toBeNull();
  });

  it('nennt Sperren aus dem Vormonat bis zu ihrem Ende', () => {
    renderMatrix({ blockers: [sperre(9, '2026-12-28T00:00', '2027-01-02T23:59', 'Ferien')] });
    expect(label('Anna', 1)).toBe('Anna, 1. Januar 2027, belegt: Ferien');
    expect(label('Anna', 2)).toBe('Anna, 2. Januar 2027, belegt: Ferien');
    expect(label('Anna', 3)).toBe('Anna, 3. Januar 2027, frei');
  });

  it('leitet „ab“ und „bis“ nicht aus dem gekappten Monatsanfang ab', () => {
    const nacht = sperre(10, '2026-12-31T14:00', '2027-01-02T18:00', 'Reise', { all_day: 0 });
    renderMatrix({ blockers: [nacht] });
    expect(label('Anna', 1)).toBe('Anna, 1. Januar 2027, belegt: Reise');
    expect(label('Anna', 2)).toBe('Anna, 2. Januar 2027, belegt: Reise, bis 18:00 Uhr');
  });
});

describe('AvailabilityMatrix Grid (D-13, D-15, D-17)', () => {
  it('hat die Rollen eines Grids', () => {
    renderMatrix({ blockers: [urlaub] });
    const grid = screen.getByRole('grid', { name: 'Verfügbarkeit Januar 2027' });
    expect(within(grid).getAllByRole('row')).toHaveLength(3);
    expect(within(grid).getAllByRole('columnheader')).toHaveLength(32);
    expect(within(grid).getAllByRole('columnheader')[0].textContent).toBe('Mitglied');
    expect(
      within(grid)
        .getAllByRole('rowheader')
        .map((h) => h.textContent),
    ).toEqual(['Anna', 'Ben']);
    expect(within(grid).getAllByRole('gridcell')).toHaveLength(62);
    expect(grid.querySelector('[aria-selected]')).toBeNull();
  });

  it('gibt Name und Tagen auch in Zeilen mit Balken feste Grid-Plätze', () => {
    renderMatrix({ blockers: [urlaub, arzt] });
    for (const [name, header] of [
      ['Anna', screen.getByTitle('Anna')],
      ['Ben', screen.getByTitle('Ben')],
    ] as const) {
      expect(header.style.gridColumn).toBe('1');
      expect(header.style.gridRow).toBe('1');
      for (let day = 1; day <= 31; day++) {
        expect(cell(name, day).style.gridColumn).toBe(String(day + 1));
        expect(cell(name, day).style.gridRow).toBe('1');
      }
    }
  });

  it('legt den Balken in die Zelle seines Starttags, ohne Tab-Stopp', () => {
    renderMatrix({ blockers: [urlaub] });
    const [bar, ...rest] = bars();
    expect(rest).toHaveLength(0);
    expect(bar.parentElement).toBe(cell('Anna', 3));
    expect(bar.getAttribute('tabindex')).toBe('-1');
    expect(bar.getAttribute('aria-label')).toBe(
      'Sperre für Anna vom 3. Januar bis 5. Januar 2027: Urlaub',
    );
    // Ohne z-10 übermalen die Folgezellen den Balken (in jsdom nicht sichtbar).
    expect(bar.classList.contains('z-10')).toBe(true);
    expect(bar.style.width).toBe('calc(300% - 1px)');
    expect(bar.style.backgroundColor).toBe('rgb(220, 38, 38)');
    expect(bar.style.opacity).toBe('0.4');
    for (const row of screen.getAllByRole('row')) {
      for (const child of row.children) {
        expect(['rowheader', 'columnheader', 'gridcell']).toContain(child.getAttribute('role'));
      }
    }
  });

  it('meldet beim Klick auf den Balken nur die Sperre, ohne drittes Argument', () => {
    const { onBlockerClick, onDayClick } = renderMatrix({ blockers: [urlaub] });
    const [bar] = bars();
    fireEvent.click(bar);
    expect(onBlockerClick).toHaveBeenCalledTimes(1);
    expect(onBlockerClick.mock.calls[0]).toEqual([urlaub, bar]);
    expect(onDayClick).not.toHaveBeenCalled();
  });

  it('meldet beim Klick auf die Fläche einer belegten Zelle den Tag', () => {
    const { onBlockerClick, onDayClick } = renderMatrix({ blockers: [urlaub] });
    fireEvent.click(cell('Anna', 4));
    expect(onDayClick.mock.calls).toEqual([[new Date(2027, 0, 4), 1]]);
    expect(onBlockerClick).not.toHaveBeenCalled();
  });

  it('rendert ohne passende Mitglieder nur den Hinweis, kein Grid', () => {
    renderMatrix({ roleFilter: 'Niemand', blockers: [urlaub] });
    expect(screen.queryByRole('grid')).toBeNull();
    expect(screen.queryByRole('row')).toBeNull();
    expect(screen.getByText('Keine Mitglieder entsprechen dem Filter.')).toBeTruthy();
  });

  it('parst jede Sperre nur einmal, auch über einen Monatswechsel', () => {
    const blockers = [urlaub, sperre(11, '2027-02-10T00:00', '2027-02-11T23:59', 'Messe')];
    const { rerender } = renderMatrix({ blockers });
    const parse = vi.mocked(parseLocalISO);
    expect(parse.mock.calls.length).toBeGreaterThan(0);
    expect(parse.mock.calls.length).toBeLessThanOrEqual(2 * blockers.length);
    parse.mockClear();
    rerender({ currentMonth: FEBRUAR });
    expect(parse).not.toHaveBeenCalled();
    expect(bars()).toHaveLength(1);
    expect(cell('Anna', 10, 'Februar 2027').getAttribute('aria-label')).toBe(
      'Anna, 10. Februar 2027, belegt: Messe',
    );
  });

  it('lässt Sperren mit kaputtem Datum aus Balken und Ansage', () => {
    const kaputt = sperre(12, '2027-01-15T00:00', '2027-01-15T23:59', 'Kaputt', {
      end_at: 'unsinnZ',
    });
    renderMatrix({ blockers: [kaputt] });
    expect(label('Anna', 15)).toBe('Anna, 15. Januar 2027, frei');
    expect(bars()).toHaveLength(0);
  });
});
