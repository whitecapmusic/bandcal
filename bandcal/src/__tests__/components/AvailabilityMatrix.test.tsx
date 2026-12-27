import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, fireEvent, within, act } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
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
  // Knöpfe davor und danach: für Tab-Reihenfolge und „Fokus bleibt außerhalb“.
  const tree = (current: MatrixProps) => (
    <>
      <button type="button">vorher</button>
      <AvailabilityMatrix {...current} />
      <button type="button">nachher</button>
    </>
  );
  const view = render(tree(all));
  return {
    onBlockerClick,
    onDayClick,
    rerender: (next: Partial<MatrixProps>) => view.rerender(tree({ ...all, ...next })),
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

  it('kappt eine Sperre, die nach dem angezeigten Monat endet, am Monatsletzten', () => {
    const tour = sperre(3, '2027-01-30T00:00', '2027-02-03T23:59', 'Tour');
    renderMatrix({ blockers: [tour] });

    expect(label('Anna', 29)).toBe('Anna, 29. Januar 2027, frei');
    expect(label('Anna', 30)).toBe('Anna, 30. Januar 2027, belegt: Tour');
    expect(label('Anna', 31)).toBe('Anna, 31. Januar 2027, belegt: Tour');
    const [bar] = bars();
    expect(bars()).toHaveLength(1);
    expect(cell('Anna', 30)).toContainElement(bar);
    // Zwei Tage breit: der 30. und der 31.
    expect(bar.style.width).toBe('calc(200% - 2px)');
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

/** Alle Zellen, die per Tab erreichbar sind. */
function tabStops(): HTMLElement[] {
  return screen.getAllByRole('gridcell').filter((c) => c.getAttribute('tabindex') === '0');
}

function focusCell(name: string, day: number): HTMLElement {
  const el = cell(name, day);
  act(() => el.focus());
  return el;
}

/** Die Zelle hat den Fokus und ist der einzige Tab-Stopp. */
function expectActive(name: string, day: number): void {
  expect(document.activeElement).toBe(cell(name, day));
  expect(tabStops()).toEqual([cell(name, day)]);
}

describe('AvailabilityMatrix Tastatur (D-13, D-14)', () => {
  it('hat genau einen Tab-Stopp, das nächste Tab verlässt das Grid', async () => {
    const user = userEvent.setup();
    renderMatrix({ blockers: [urlaub] });
    expect(tabStops()).toEqual([cell('Anna', 1)]);
    await user.tab();
    expect(document.activeElement).toBe(screen.getByRole('button', { name: 'vorher' }));
    await user.tab();
    expectActive('Anna', 1);
    await user.tab();
    expect(document.activeElement).toBe(screen.getByRole('button', { name: 'nachher' }));
  });

  it('startet auf heute, wenn heute im Monat liegt', () => {
    vi.setSystemTime(new Date('2027-01-14T12:00:00'));
    renderMatrix();
    expect(tabStops()).toEqual([cell('Anna', 14)]);
  });

  it('bewegt Fokus und Tab-Stopp mit den Pfeiltasten um eine Zelle', async () => {
    const user = userEvent.setup();
    renderMatrix({ blockers: [urlaub] });
    focusCell('Anna', 1);
    await user.keyboard('{ArrowRight}');
    expectActive('Anna', 2);
    await user.keyboard('{ArrowRight}');
    expectActive('Anna', 3);
    await user.keyboard('{ArrowLeft}');
    expectActive('Anna', 2);
    await user.keyboard('{ArrowDown}');
    expectActive('Ben', 2);
    await user.keyboard('{ArrowUp}');
    expectActive('Anna', 2);
  });

  it('bleibt am Rand stehen und verhindert trotzdem das Scrollen', () => {
    renderMatrix();
    const first = focusCell('Anna', 1);
    for (const key of ['ArrowLeft', 'ArrowUp']) {
      expect(fireEvent.keyDown(first, { key })).toBe(false);
      expectActive('Anna', 1);
    }
    const last = focusCell('Ben', 31);
    for (const key of ['ArrowRight', 'ArrowDown']) {
      expect(fireEvent.keyDown(last, { key })).toBe(false);
      expectActive('Ben', 31);
    }
  });

  it('lässt Tasten mit Alt und unbekannte Tasten durch', () => {
    renderMatrix();
    const start = focusCell('Anna', 5);
    expect(fireEvent.keyDown(start, { key: 'ArrowLeft', altKey: true })).toBe(true);
    expect(fireEvent.keyDown(start, { key: 'a' })).toBe(true);
    expectActive('Anna', 5);
  });

  it('springt mit Pos1 und Ende, mit Strg in die erste und letzte Zelle', async () => {
    const user = userEvent.setup();
    renderMatrix();
    focusCell('Anna', 10);
    await user.keyboard('{End}');
    expectActive('Anna', 31);
    await user.keyboard('{Home}');
    expectActive('Anna', 1);
    await user.keyboard('{Control>}{End}{/Control}');
    expectActive('Ben', 31);
    await user.keyboard('{Control>}{Home}{/Control}');
    expectActive('Anna', 1);
  });

  it('parst beim Bewegen kein Datum neu', async () => {
    const user = userEvent.setup();
    renderMatrix({ blockers: [urlaub, arzt] });
    focusCell('Anna', 1);
    vi.mocked(parseLocalISO).mockClear();
    await user.keyboard('{ArrowRight}{ArrowDown}{ArrowLeft}{ArrowUp}{End}{Home}');
    expectActive('Anna', 1);
    expect(parseLocalISO).not.toHaveBeenCalled();
  });

  it.each([
    ['Enter', '{Enter}'],
    ['Leertaste', ' '],
  ])('legt mit %s auf einem freien Tag eine neue Sperre an', async (_name, keys) => {
    const user = userEvent.setup();
    const { onBlockerClick, onDayClick } = renderMatrix({ blockers: [urlaub] });
    focusCell('Ben', 7);
    await user.keyboard(keys);
    expect(onDayClick.mock.calls).toEqual([[new Date(2027, 0, 7), 2]]);
    expect(onBlockerClick).not.toHaveBeenCalled();
  });

  it.each([
    ['Enter', '{Enter}'],
    ['Leertaste', ' '],
  ])('zeigt mit %s auf einem belegten Tag die Sperre', async (_name, keys) => {
    const user = userEvent.setup();
    const { onBlockerClick, onDayClick } = renderMatrix({ blockers: [urlaub, arzt] });
    const target = focusCell('Anna', 3);
    await user.keyboard(keys);
    expect(onBlockerClick).toHaveBeenCalledTimes(1);
    expect(onBlockerClick.mock.calls[0]).toEqual([
      urlaub,
      target,
      { keyboard: true, siblings: [urlaub, arzt] },
    ]);
    expect(onBlockerClick.mock.calls[0][1]).toBe(target);
    expect(onDayClick).not.toHaveBeenCalled();
  });

  it('findet die Sperre auch an einem Folgetag, an dem kein Balken beginnt', async () => {
    const user = userEvent.setup();
    const { onBlockerClick } = renderMatrix({ blockers: [urlaub] });
    const target = focusCell('Anna', 5);
    await user.keyboard('{Enter}');
    expect(onBlockerClick.mock.calls).toEqual([
      [urlaub, target, { keyboard: true, siblings: [urlaub] }],
    ]);
  });

  it('überlässt Tasten auf dem Balken dem Balken', () => {
    const { onBlockerClick, onDayClick } = renderMatrix({ blockers: [urlaub] });
    const [bar] = bars();
    act(() => bar.focus());
    fireEvent.keyDown(bar, { key: 'Enter' });
    expect(onBlockerClick.mock.calls).toEqual([
      [urlaub, bar, { keyboard: true, siblings: [urlaub] }],
    ]);
    expect(onDayClick).not.toHaveBeenCalled();
    fireEvent.keyDown(bar, { key: 'ArrowRight' });
    expect(document.activeElement).toBe(bar);
    expect(tabStops()).toEqual([cell('Anna', 1)]);
  });

  it('kappt den Tab-Stopp im kürzeren Monat und lässt den Fokus, wo er ist', async () => {
    const user = userEvent.setup();
    const { rerender } = renderMatrix();
    focusCell('Anna', 1);
    await user.keyboard('{End}');
    expectActive('Anna', 31);
    const outside = screen.getByRole('button', { name: 'nachher' });
    act(() => outside.focus());
    rerender({ currentMonth: FEBRUAR });
    expect(tabStops()).toEqual([cell('Anna', 28, 'Februar 2027')]);
    expect(document.activeElement).toBe(outside);
  });

  it('setzt den Tab-Stopp auf das erste sichtbare Mitglied, ohne den Fokus zu bewegen', async () => {
    const user = userEvent.setup();
    const { rerender } = renderMatrix();
    focusCell('Anna', 4);
    await user.keyboard('{ArrowDown}');
    expectActive('Ben', 4);
    const outside = screen.getByRole('button', { name: 'vorher' });
    act(() => outside.focus());
    rerender({ members: [anna] });
    expect(tabStops()).toEqual([cell('Anna', 4)]);
    expect(document.activeElement).toBe(outside);
  });

  it('macht eine angeklickte Zelle zum Tab-Stopp', async () => {
    const user = userEvent.setup();
    renderMatrix();
    await user.click(cell('Ben', 5));
    expectActive('Ben', 5);
  });
});
