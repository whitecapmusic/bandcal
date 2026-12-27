/**
 * D-14 und D-22 an der ganzen Seite: Jeder Weg aus Matrix, Kalender und Liste fuehrt
 * per Tastatur wieder an eine sinnvolle Stelle zurueck.
 */
import { describe, it, expect, vi, beforeAll, beforeEach, afterEach } from 'vitest';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import Sperrtermine from '@/routes/Sperrtermine';
import { api, type Blocker, type Member } from '@/lib/api';

const NOW = '2026-06-15T12:00:00.000Z';

const backend = vi.hoisted(() => ({
  blockers: [] as Blocker[],
  isSyncing: false,
  /** Solange gesetzt, antwortet listBlockers erst, wenn das Versprechen erfuellt ist. */
  gate: null as Promise<void> | null,
}));

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  const member = (id: number, name: string): Member => ({
    id,
    name,
    email: `${name.toLowerCase()}@test.local`,
    role: 'Musiker',
    instrument: null,
    tags: '[]',
    active: 1,
    created_at: '2026-01-01T00:00:00.000Z',
    updated_at: '2026-01-01T00:00:00.000Z',
  });
  return {
    ...original,
    api: {
      ...original.api,
      // Filtert wie list_blockers im Backend: nach Mitglied und nach end_at.
      listBlockers: vi.fn(async (memberId?: number, includePast?: boolean) => {
        if (backend.gate) await backend.gate;
        return backend.blockers.filter(
          (b) =>
            (memberId === undefined || b.member_id === memberId) &&
            (includePast || b.end_at >= NOW),
        );
      }),
      listMembers: () => Promise.resolve([member(1, 'Anna'), member(2, 'Ben')]),
      listEvents: () => Promise.resolve([]),
      createBlocker: vi.fn(),
      updateBlocker: vi.fn(),
      deleteBlocker: vi.fn(),
      getBlockerSeriesScope: () =>
        Promise.resolve({ thisMemberCount: 3, totalCount: 3, memberCount: 1 }),
    },
  };
});

vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({
    isSyncing: backend.isSyncing,
    triggerFullSync: vi.fn(() => Promise.resolve()),
  }),
}));

function blocker(
  id: number,
  memberId: number,
  day: string,
  title: string,
  extra: Partial<Blocker> = {},
): Blocker {
  return {
    id,
    member_id: memberId,
    start_at: `${day}T00:00:00.000Z`,
    end_at: `${day}T23:59:59.000Z`,
    title,
    note: null,
    manager_notes: null,
    all_day: 1,
    feed_uid: null,
    source: 'manual',
    recurrence_group_id: null,
    created_at: '2026-01-01T00:00:00.000Z',
    deletable: 1,
    ...extra,
  };
}

const ZAHNARZT = blocker(1, 1, '2026-06-20', 'Zahnarzt');
const URLAUB = blocker(2, 2, '2026-06-22', 'Urlaub');
/** Zweite Sperre am Tag von ZAHNARZT. */
const PROBE = blocker(3, 1, '2026-06-20', 'Probe');

beforeAll(() => {
  // react-resizable-panels und Radix brauchen ResizeObserver, den jsdom nicht liefert.
  if (typeof globalThis.ResizeObserver === 'undefined') {
    globalThis.ResizeObserver = class {
      observe() {}
      unobserve() {}
      disconnect() {}
    };
  }
  // Ein Klick auf einen Kalendertag rollt die Liste dorthin.
  Element.prototype.scrollIntoView = () => {};
});

beforeEach(() => {
  // Nur Date einfrieren, Timer bleiben echt.
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-06-15T12:00:00'));
  backend.blockers = [ZAHNARZT, URLAUB];
  backend.gate = null;
  backend.isSyncing = false;
  vi.mocked(api.listBlockers).mockClear();
  vi.mocked(api.createBlocker).mockReset();
  vi.mocked(api.updateBlocker).mockReset();
  vi.mocked(api.deleteBlocker)
    .mockReset()
    .mockImplementation((id) => {
      backend.blockers = backend.blockers.filter((b) => b.id !== id);
      return Promise.resolve(null as never);
    });
});

afterEach(() => {
  vi.useRealTimers();
});

const user = () => userEvent.setup();

/** Matrixzelle ueber den Anfang ihres Labels: „Anna, 20. Juni 2026,“. */
function cell(name: string, day: number): HTMLElement {
  const el = document.querySelector<HTMLElement>(`[aria-label^="${name}, ${day}. Juni 2026,"]`);
  if (!el) throw new Error(`Keine Zelle fuer ${name}, ${day}. Juni`);
  return el;
}

/** Kalendertag ueber das Datum in seinem Label. */
function day(dayOfMonth: number): HTMLElement {
  const el = [...document.querySelectorAll<HTMLElement>('[role="gridcell"]')].find((c) =>
    c.getAttribute('aria-label')?.includes(`, ${dayOfMonth}. Juni 2026`),
  );
  if (!el) throw new Error(`Kein Kalendertag ${dayOfMonth}. Juni`);
  return el;
}

/** Balken in Matrix oder Kalender ueber seinen Titel. */
function bar(title: string): HTMLElement {
  return screen.getByTitle(title);
}

const page = () => (
  <MemoryRouter>
    <Sperrtermine />
  </MemoryRouter>
);

let view: ReturnType<typeof render>;

async function renderPage() {
  view = render(page());
  await waitFor(() => expect(api.listBlockers).toHaveBeenCalled());
}

/** Seite in der Matrix-Ansicht, geladen. */
async function renderMatrix() {
  await renderPage();
  const u = user();
  await screen.findByRole('grid');
  await u.click(screen.getByRole('button', { name: 'Matrix' }));
  await waitFor(() => expect(cell('Anna', 1)).toBeInTheDocument());
  return u;
}

function headerButton(): HTMLElement {
  return screen.getByRole('button', { name: 'Blocker hinzufügen' });
}

async function pressOn(u: ReturnType<typeof user>, el: HTMLElement, keys = '{Enter}') {
  act(() => el.focus());
  await u.keyboard(keys);
}

const popup = (title: string) => screen.getByRole('dialog', { name: `Sperre: ${title}` });
const queryPopup = () => screen.queryByRole('dialog', { name: /^Sperre:/ });

async function expectFocusInside(title: string) {
  await waitFor(() => expect(popup(title)).toContainElement(document.activeElement as HTMLElement));
}

async function expectFocus(target: () => HTMLElement) {
  await waitFor(() => expect(document.activeElement).toBe(target()));
}

/** Laesst nachlaufende Fokus-Rueckgaben (setTimeout, zwei Frames) durchlaufen. */
async function settle() {
  await act(() => new Promise<void>((resolve) => setTimeout(resolve, 80)));
}

/** Ein Sync laeuft und endet, dabei aendert sich der Bestand. */
async function runSync(imported: Blocker[]) {
  const setSyncing = (value: boolean) =>
    act(async () => {
      backend.isSyncing = value;
      view.rerender(page());
      await Promise.resolve();
    });
  await setSyncing(true);
  backend.blockers = imported;
  await setSyncing(false);
  await settle();
}

/** Haelt alle folgenden listBlockers-Antworten zurueck, bis die Funktion gerufen wird. */
function holdBackend() {
  let release = () => {};
  backend.gate = new Promise<void>((resolve) => {
    release = () => {
      backend.gate = null;
      resolve();
    };
  });
  return () =>
    act(async () => {
      release();
      await Promise.resolve();
    });
}

describe('Sperrtermine: Fokus aus der Matrix (D-14, D-22)', () => {
  it('Enter on an occupied cell moves focus into the popup, Esc back to the cell', async () => {
    const u = await renderMatrix();

    await pressOn(u, cell('Anna', 20));
    await expectFocusInside('Zahnarzt');

    await u.keyboard('{Escape}');
    await expectFocus(() => cell('Anna', 20));
    expect(queryPopup()).toBeNull();
  });

  it('Space on an occupied cell leaves the popup open', async () => {
    const u = await renderMatrix();

    await pressOn(u, cell('Anna', 20), ' ');
    await expectFocusInside('Zahnarzt');
    await settle();

    expect(popup('Zahnarzt')).toBeInTheDocument();
  });

  it('a mouse click on a bar opens the popup without taking the focus', async () => {
    const u = await renderMatrix();
    await pressOn(u, cell('Anna', 20));
    await expectFocusInside('Zahnarzt');
    await u.keyboard('{Escape}');
    await expectFocus(() => cell('Anna', 20));

    await u.click(bar('Urlaub'));
    await settle();
    expect(popup('Urlaub')).not.toContainElement(document.activeElement as HTMLElement);

    await u.keyboard('{Escape}');
    await settle();
    expect(queryPopup()).toBeNull();
    expect(document.activeElement).not.toBe(cell('Anna', 20));
  });

  it('closing a mouse-opened popup does not jump to an earlier keyboard target', async () => {
    const u = await renderMatrix();
    await pressOn(u, cell('Anna', 20));
    await expectFocusInside('Zahnarzt');
    await u.keyboard('{Escape}');
    await expectFocus(() => cell('Anna', 20));

    await u.click(bar('Urlaub'));
    await u.click(within(popup('Urlaub')).getByRole('button', { name: 'Schließen' }));
    await settle();

    expect(queryPopup()).toBeNull();
    expect(document.activeElement).toBe(document.body);
  });

  it('returns to the cell after popup, „Bearbeiten“ and Esc in the dialog', async () => {
    const u = await renderMatrix();
    await pressOn(u, cell('Anna', 20));
    await expectFocusInside('Zahnarzt');

    await pressOn(u, within(popup('Zahnarzt')).getByRole('button', { name: 'Bearbeiten' }));
    await screen.findByRole('dialog', { name: 'Blocker bearbeiten' });
    await u.keyboard('{Escape}');

    await expectFocus(() => cell('Anna', 20));
  });

  it('returns to the cell after „Abbrechen“ in the series delete dialog', async () => {
    backend.blockers = [blocker(1, 1, '2026-06-20', 'Zahnarzt', { recurrence_group_id: 'r1' })];
    const u = await renderMatrix();
    await pressOn(u, cell('Anna', 20));
    await expectFocusInside('Zahnarzt');

    await pressOn(u, within(popup('Zahnarzt')).getByRole('button', { name: 'Löschen' }));
    const confirm = await screen.findByRole('alertdialog');
    await pressOn(u, within(confirm).getByRole('button', { name: 'Abbrechen' }));

    await expectFocus(() => cell('Anna', 20));
    expect(api.deleteBlocker).not.toHaveBeenCalled();
  });

  it('pages through two blockers of one day with „Nächste Sperre“', async () => {
    backend.blockers = [ZAHNARZT, PROBE];
    const u = await renderMatrix();
    await pressOn(u, cell('Anna', 20));
    await expectFocusInside('Zahnarzt');
    expect(screen.getByRole('status')).toHaveTextContent('Sperre 1 von 2');

    await pressOn(u, screen.getByRole('button', { name: 'Nächste Sperre' }));
    expect(popup('Probe')).toBeInTheDocument();
    expect(screen.getByRole('status')).toHaveTextContent('Sperre 2 von 2');
    expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Nächste Sperre' }));

    await u.keyboard('{Enter}');
    expect(popup('Zahnarzt')).toBeInTheDocument();
    expect(screen.getByRole('status')).toHaveTextContent('Sperre 1 von 2');

    await u.keyboard('{Escape}');
    await expectFocus(() => cell('Anna', 20));
  });

  it('deletes the shown blocker after „Nächste Sperre“, then returns to the cell', async () => {
    backend.blockers = [ZAHNARZT, PROBE];
    const u = await renderMatrix();
    await pressOn(u, cell('Anna', 20));
    await expectFocusInside('Zahnarzt');
    await pressOn(u, screen.getByRole('button', { name: 'Nächste Sperre' }));

    await pressOn(u, within(popup('Probe')).getByRole('button', { name: 'Löschen' }));
    await waitFor(() => expect(screen.queryByTitle('Probe')).toBeNull());
    await settle();

    expect(api.deleteBlocker).toHaveBeenCalledWith(PROBE.id, false, false);
    expect(document.activeElement).toBe(cell('Anna', 20));
  });

  it('focuses „Blocker hinzufügen“ after deleting the last blocker', async () => {
    backend.blockers = [ZAHNARZT];
    const u = await renderMatrix();
    await pressOn(u, cell('Anna', 20));
    await expectFocusInside('Zahnarzt');

    await pressOn(u, within(popup('Zahnarzt')).getByRole('button', { name: 'Löschen' }));
    await screen.findByText(/Noch keine Sperrtermine/);

    await expectFocus(headerButton);
  });

  it('moves no focus after deleting the last blocker by mouse', async () => {
    backend.blockers = [ZAHNARZT];
    const u = await renderMatrix();

    await u.click(bar('Zahnarzt'));
    await u.click(within(popup('Zahnarzt')).getByRole('button', { name: 'Löschen' }));
    await screen.findByText(/Noch keine Sperrtermine/);
    await settle();

    expect(document.activeElement).toBe(document.body);
  });

  it('returns to the free cell after closing the new blocker dialog', async () => {
    const u = await renderMatrix();

    await pressOn(u, cell('Ben', 10));
    await screen.findByRole('dialog', { name: 'Neuer Blocker' });
    await u.keyboard('{Escape}');

    await expectFocus(() => cell('Ben', 10));
  });
});

describe('Sperrtermine: Fokus aus Kopf und Liste (D-22)', () => {
  it('keeps the focus on „Blocker hinzufügen“ after saving the very first blocker', async () => {
    backend.blockers = [];
    vi.mocked(api.createBlocker).mockImplementation(() => {
      backend.blockers = [ZAHNARZT];
      return Promise.resolve({ truncated: false } as never);
    });
    await renderPage();
    const u = user();
    await screen.findByText(/Noch keine Sperrtermine/);

    await pressOn(u, headerButton());
    const dialog = await screen.findByRole('dialog', { name: 'Neuer Blocker' });
    await u.type(within(dialog).getByPlaceholderText('z.B. Urlaub, Krankheit...'), 'Zahnarzt');
    await pressOn(u, within(dialog).getByRole('checkbox', { name: 'Anna' }), ' ');
    await pressOn(u, within(dialog).getByRole('button', { name: 'Speichern' }));

    await waitFor(() => expect(screen.queryByText(/Noch keine Sperrtermine/)).toBeNull());
    await settle();
    expect(document.activeElement).toBe(headerButton());
  });

  /** Kalender-Ansicht: Listenzeile aufklappen und ihr „Bearbeiten“ per Enter druecken. */
  async function editFromList(u: ReturnType<typeof user>) {
    await pressOn(u, await screen.findByRole('button', { name: /Zahnarzt.*20\.06\.2026/ }));
    const edit = screen.getByRole('button', { name: 'Bearbeiten' });
    await pressOn(u, edit);
    await screen.findByRole('dialog', { name: 'Blocker bearbeiten' });
    return edit;
  }

  it('focuses „Blocker hinzufügen“ when saving removes the list row', async () => {
    vi.mocked(api.updateBlocker).mockImplementation(() => {
      backend.blockers = [URLAUB];
      return Promise.resolve(null as never);
    });
    await renderPage();
    const u = user();
    const edit = await editFromList(u);
    // Das Neuladen antwortet erst, wenn der Dialog laengst zu ist (wie ueber IPC).
    const release = holdBackend();

    await pressOn(u, screen.getByRole('button', { name: 'Speichern' }));
    await expectFocus(() => edit);
    await release();

    await waitFor(() => expect(edit).not.toBeInTheDocument());
    await expectFocus(headerButton);
  });

  it('returns to the list button after closing the dialog with Esc', async () => {
    await renderPage();
    const u = user();
    const edit = await editFromList(u);

    await u.keyboard('{Escape}');

    await expectFocus(() => edit);
  });
});

describe('Sperrtermine: Kalender mit voller Liste und Namen (D-16, D-21)', () => {
  const dayState = (dayOfMonth: number) => day(dayOfMonth).getAttribute('aria-label') ?? '';

  async function renderCalendar() {
    await renderPage();
    await waitFor(() => expect(screen.getAllByRole('gridcell').length).toBeGreaterThan(0));
    await screen.findByText('Alle Mitglieder');
    return user();
  }

  it('names the blocked member, even when the list is filtered to someone else', async () => {
    const u = await renderCalendar();
    await waitFor(() => expect(dayState(20)).toContain('belegt: Anna'));

    await u.selectOptions(screen.getByLabelText('Mitglied filtern'), '2');
    await waitFor(() => expect(screen.queryByText('Zahnarzt')).toBeNull());

    expect(dayState(20)).toContain('belegt: Anna');
    expect(bar('Zahnarzt')).toBeInTheDocument();
  });

  it('says „belegt“ for a past blocker that the list hides', async () => {
    backend.blockers = [blocker(1, 1, '2026-06-03', 'Messe'), URLAUB];
    const u = await renderCalendar();
    await waitFor(() => expect(dayState(3)).toContain('belegt: Anna'));
    expect(screen.queryByText('Messe')).toBeNull();

    await u.click(screen.getByRole('button', { name: 'Matrix' }));
    await waitFor(() =>
      expect(cell('Anna', 3).getAttribute('aria-label')).toContain('belegt: Messe'),
    );
  });

  it('never calls a day free while a hidden member is blocked', async () => {
    const u = await renderCalendar();
    await waitFor(() => expect(dayState(20)).toContain('belegt: Anna'));

    await u.click(screen.getByRole('button', { name: 'Anna' }));

    expect(dayState(20)).toContain('keine sichtbare Sperre; ausgeblendet und gesperrt: Anna');
    expect(dayState(20)).not.toContain('frei');
    expect(screen.queryByTitle('Zahnarzt')).toBeNull();
    expect(screen.getByTitle('Urlaub')).toBeInTheDocument();
  });

  const NAVIGATION = ['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End'];

  it.each(['altKey', 'ctrlKey', 'metaKey'])(
    'lets arrows, Home and End with %s pass through',
    async (modifier) => {
      await renderCalendar();
      // Mittwoch in der Monatsmitte: jede Taste haette ein anderes Ziel.
      act(() => day(17).focus());

      for (const key of NAVIGATION) {
        // fireEvent liefert false, wenn der Handler preventDefault gerufen hat.
        expect(fireEvent.keyDown(day(17), { key, [modifier]: true }), key).toBe(true);
        expect(document.activeElement, key).toBe(day(17));
      }
    },
  );

  it.each(['Enter', ' '])('still opens the dialog with %j and a modifier', async (key) => {
    await renderCalendar();
    act(() => day(17).focus());

    fireEvent.keyDown(day(17), { key, ctrlKey: true, altKey: true });

    expect(await screen.findByRole('dialog', { name: 'Neuer Blocker' })).toBeInTheDocument();
  });

  it('returns to the day after closing the new blocker dialog', async () => {
    const u = await renderCalendar();

    await pressOn(u, day(20));
    await screen.findByRole('dialog', { name: 'Neuer Blocker' });
    await u.keyboard('{Escape}');

    await expectFocus(() => day(20));
  });
});

describe('Sperrtermine: per Maus offenes Popup, dann Enter auf dem Balken (D-14)', () => {
  it.each(['{Enter}', ' '])(
    'matrix: %j moves focus into the popup, Esc to the cell',
    async (key) => {
      const u = await renderMatrix();
      await u.click(bar('Zahnarzt'));
      await settle();
      expect(document.activeElement).toBe(bar('Zahnarzt'));

      await u.keyboard(key);

      await expectFocusInside('Zahnarzt');
      await settle();
      expect(popup('Zahnarzt')).toContainElement(document.activeElement as HTMLElement);
      await u.keyboard('{Escape}');
      await expectFocus(() => cell('Anna', 20));
    },
  );

  it('calendar: Enter moves focus into the popup, Esc to the day', async () => {
    await renderPage();
    const u = user();
    const strip = await screen.findByTitle('Zahnarzt');
    // Kein user.click: react-resizable-panels haelt in jsdom (alle Masse 0) jeden Zeigerdruck
    // fuer den Trenner und nimmt den Fokus. So wie im Browser: erst Fokus, dann Klick.
    act(() => strip.focus());
    fireEvent.click(strip);
    await settle();
    expect(document.activeElement).toBe(strip);
    expect(popup('Zahnarzt')).not.toContainElement(strip);

    await u.keyboard('{Enter}');

    await expectFocusInside('Zahnarzt');
    await u.keyboard('{Escape}');
    await expectFocus(() => day(20));
  });

  it('deleting from there leaves the focus on the cell, not on the header', async () => {
    backend.blockers = [ZAHNARZT, PROBE];
    const u = await renderMatrix();
    await u.click(bar('Probe'));
    await settle();
    await u.keyboard('{Enter}');
    await expectFocusInside('Probe');

    await pressOn(u, within(popup('Probe')).getByRole('button', { name: 'Löschen' }));
    await waitFor(() => expect(screen.queryByTitle('Probe')).toBeNull());
    await settle();

    expect(api.deleteBlocker).toHaveBeenCalledWith(PROBE.id, false, false);
    expect(document.activeElement).toBe(cell('Anna', 20));
  });
});

describe('Sperrtermine: das Neuladen nach einem Sync nimmt ein Element weg (D-22)', () => {
  const syncButton = () => screen.getByRole('button', { name: 'Feeds synchen' });

  it('focuses the header button when „Feeds synchen“ disappears', async () => {
    backend.blockers = [];
    await renderPage();
    const u = user();
    await screen.findByText(/Noch keine Sperrtermine/);
    await pressOn(u, syncButton());

    await runSync([ZAHNARZT]);

    expect(screen.queryByText(/Noch keine Sperrtermine/)).toBeNull();
    expect(document.activeElement).toBe(headerButton());
  });

  it('moves no focus after a sync when nothing was focused', async () => {
    backend.blockers = [];
    await renderPage();
    await screen.findByText(/Noch keine Sperrtermine/);
    expect(document.activeElement).toBe(document.body);

    await runSync([ZAHNARZT]);

    expect(screen.queryByText(/Noch keine Sperrtermine/)).toBeNull();
    expect(document.activeElement).toBe(document.body);
  });

  it('does the same for a focused list row that the sync removes', async () => {
    await renderPage();
    const row = await screen.findByRole('button', { name: /Zahnarzt.*20\.06\.2026/ });
    act(() => row.focus());

    await runSync([URLAUB]);

    expect(row).not.toBeInTheDocument();
    expect(document.activeElement).toBe(headerButton());
  });

  it('leaves the focus on an element that survives the sync', async () => {
    await renderMatrix();
    act(() => cell('Ben', 10).focus());

    await runSync([ZAHNARZT]);

    expect(document.activeElement).toBe(cell('Ben', 10));
  });
});

describe('Sperrtermine: reine Mausbedienung springt nirgendwohin (D-14)', () => {
  it.each(['Abbrechen', 'Speichern'])(
    'leaves the focus alone after popup, „Bearbeiten“ and „%s“ by mouse',
    async (button) => {
      const u = await renderMatrix();
      await u.click(bar('Zahnarzt'));
      await u.click(within(popup('Zahnarzt')).getByRole('button', { name: 'Bearbeiten' }));
      const dialog = await screen.findByRole('dialog', { name: 'Blocker bearbeiten' });

      await u.click(within(dialog).getByRole('button', { name: button }));
      await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
      await settle();

      expect(document.activeElement).toBe(document.body);
    },
  );

  it('does not disturb the next keyboard round', async () => {
    backend.blockers = [ZAHNARZT];
    const u = await renderMatrix();
    await u.click(bar('Zahnarzt'));
    await u.click(within(popup('Zahnarzt')).getByRole('button', { name: 'Bearbeiten' }));
    await u.click(await screen.findByRole('button', { name: 'Abbrechen' }));
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());

    await pressOn(u, cell('Anna', 20));
    await expectFocusInside('Zahnarzt');
    await pressOn(u, within(popup('Zahnarzt')).getByRole('button', { name: 'Löschen' }));
    await screen.findByText(/Noch keine Sperrtermine/);

    await expectFocus(headerButton);
  });
});

describe('Sperrtermine: offenes Popup beim Neuladen nach einem Sync (D-22)', () => {
  /** Popup per Tastatur auf Annas 20. Juni. */
  async function openByKeyboard() {
    const u = await renderMatrix();
    await pressOn(u, cell('Anna', 20));
    await expectFocusInside('Zahnarzt');
    return u;
  }

  it('closes it when the sync removed the blocker, focus on the cell', async () => {
    await openByKeyboard();

    await runSync([URLAUB]);

    expect(queryPopup()).toBeNull();
    expect(document.activeElement).toBe(cell('Anna', 20));
  });

  it('focuses the header button when the cell is gone as well', async () => {
    backend.blockers = [ZAHNARZT];
    await openByKeyboard();

    await runSync([]);

    expect(queryPopup()).toBeNull();
    expect(screen.getByText(/Noch keine Sperrtermine/)).toBeInTheDocument();
    expect(document.activeElement).toBe(headerButton());
  });

  it('shows the new data of a blocker that still exists and keeps the focus', async () => {
    const u = await openByKeyboard();

    await runSync([{ ...ZAHNARZT, title: 'Kieferorthopäde' }, URLAUB]);

    expect(popup('Kieferorthopäde')).toContainElement(document.activeElement as HTMLElement);
    await u.keyboard('{Escape}');
    await expectFocus(() => cell('Anna', 20));
  });

  it('drops a sibling that the sync removed', async () => {
    backend.blockers = [ZAHNARZT, PROBE];
    await openByKeyboard();
    expect(screen.getByRole('status')).toHaveTextContent('Sperre 1 von 2');

    await runSync([ZAHNARZT]);

    expect(popup('Zahnarzt')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Nächste Sperre' })).toBeNull();
  });

  it('keeps the popup open when the focused „Nächste Sperre“ disappears', async () => {
    backend.blockers = [ZAHNARZT, PROBE];
    const u = await openByKeyboard();
    act(() => screen.getByRole('button', { name: 'Nächste Sperre' }).focus());

    await runSync([ZAHNARZT]);

    expect(popup('Zahnarzt')).toContainElement(document.activeElement as HTMLElement);
    await u.keyboard('{Escape}');
    await expectFocus(() => cell('Anna', 20));
  });

  it('leaves an open edit dialog alone', async () => {
    const u = await openByKeyboard();
    await pressOn(u, within(popup('Zahnarzt')).getByRole('button', { name: 'Bearbeiten' }));
    await screen.findByRole('dialog', { name: 'Blocker bearbeiten' });

    await runSync([URLAUB]);

    expect(screen.getByRole('dialog', { name: 'Blocker bearbeiten' })).toBeInTheDocument();
  });
});

describe('Sperrtermine: Ziel nach dem Speichern (D-22)', () => {
  it('returns to the cell after popup, „Bearbeiten“ and saving', async () => {
    vi.mocked(api.updateBlocker).mockResolvedValue(null as never);
    const u = await renderMatrix();
    await pressOn(u, cell('Anna', 20));
    await expectFocusInside('Zahnarzt');
    await pressOn(u, within(popup('Zahnarzt')).getByRole('button', { name: 'Bearbeiten' }));
    const dialog = await screen.findByRole('dialog', { name: 'Blocker bearbeiten' });

    await pressOn(u, within(dialog).getByRole('button', { name: 'Speichern' }));
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    await settle();

    expect(api.updateBlocker).toHaveBeenCalledTimes(1);
    expect(document.activeElement).toBe(cell('Anna', 20));
  });

  it('keeps the focus on the free cell after saving a new blocker there', async () => {
    vi.mocked(api.createBlocker).mockResolvedValue({ truncated: false } as never);
    const u = await renderMatrix();
    await pressOn(u, cell('Ben', 10));
    const dialog = await screen.findByRole('dialog', { name: 'Neuer Blocker' });
    await u.type(within(dialog).getByPlaceholderText('z.B. Urlaub, Krankheit...'), 'Messe');

    await pressOn(u, within(dialog).getByRole('button', { name: 'Speichern' }));
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    await settle();

    expect(api.createBlocker).toHaveBeenCalledTimes(1);
    expect(document.activeElement).toBe(cell('Ben', 10));
  });

  it('forgets an earlier keyboard target when editing from the list', async () => {
    vi.mocked(api.updateBlocker).mockImplementation(() => {
      backend.blockers = [ZAHNARZT];
      return Promise.resolve(null as never);
    });
    await renderPage();
    const u = user();
    // Erst ein Tastaturweg im Kalender: Streifen, Enter, Esc. Gemerkt ist der 20. Juni.
    const strip = await screen.findByTitle('Zahnarzt');
    act(() => strip.focus());
    await u.keyboard('{Enter}');
    await expectFocusInside('Zahnarzt');
    await u.keyboard('{Escape}');
    await expectFocus(() => day(20));

    await pressOn(u, screen.getByRole('button', { name: /Urlaub.*22\.06\.2026/ }));
    const edit = screen.getByRole('button', { name: 'Bearbeiten' });
    await pressOn(u, edit);
    const dialog = await screen.findByRole('dialog', { name: 'Blocker bearbeiten' });
    await pressOn(u, within(dialog).getByRole('button', { name: 'Speichern' }));

    await waitFor(() => expect(edit).not.toBeInTheDocument());
    await expectFocus(headerButton);
  });

  it('keeps the header fallback for the list after a mouse-opened popup', async () => {
    vi.mocked(api.updateBlocker).mockImplementation(() => {
      backend.blockers = [ZAHNARZT];
      return Promise.resolve(null as never);
    });
    await renderPage();
    const u = user();
    // Maus-Popup wie im Browser (erst Fokus, dann Klick), dann wieder zu.
    const strip = await screen.findByTitle('Zahnarzt');
    act(() => strip.focus());
    fireEvent.click(strip);
    await u.click(within(popup('Zahnarzt')).getByRole('button', { name: 'Schließen' }));

    await pressOn(u, screen.getByRole('button', { name: /Urlaub.*22\.06\.2026/ }));
    const edit = screen.getByRole('button', { name: 'Bearbeiten' });
    await pressOn(u, edit);
    const dialog = await screen.findByRole('dialog', { name: 'Blocker bearbeiten' });
    await pressOn(u, within(dialog).getByRole('button', { name: 'Speichern' }));

    await waitFor(() => expect(edit).not.toBeInTheDocument());
    await expectFocus(headerButton);
  });
});

describe('Sperrtermine: per Maus offenes Popup, der Balken wird beim Sync neu eingehängt', () => {
  /** Zweite Sperre zuerst: ZAHNARZT rutscht in die zweite Stapelzeile. */
  const RESTACKED = [PROBE, ZAHNARZT, URLAUB];
  const MOVED = [
    { ...ZAHNARZT, start_at: '2026-06-25T00:00:00.000Z', end_at: '2026-06-25T23:59:59.000Z' },
    URLAUB,
  ];
  const NEXT_MONTH = [
    { ...ZAHNARZT, start_at: '2026-07-20T00:00:00.000Z', end_at: '2026-07-20T23:59:59.000Z' },
    URLAUB,
  ];

  /** Der unsichtbare Anker, an dem das Popup hängt. */
  const anchorSpan = () =>
    document.querySelector<HTMLElement>(
      'span[style*="position: fixed"]:not([data-radix-focus-guard])',
    )!;

  /** jsdom kennt keine Maße: Lage vorgeben und den Anker neu lesen lassen. */
  function placeAt(el: HTMLElement, left: number) {
    vi.spyOn(el, 'getBoundingClientRect').mockReturnValue({
      left,
      bottom: 40,
      width: 10,
    } as DOMRect);
    fireEvent(window, new Event('resize'));
  }

  function expectAnchoredAt(el: HTMLElement) {
    placeAt(el, 123);
    expect(anchorSpan().style.left).toBe('123px');
  }

  async function openByMouse(title: string) {
    const u = await renderMatrix();
    await u.click(bar(title));
    await settle();
    expect(document.activeElement).toBe(bar(title));
    return u;
  }

  it.each([
    ['in eine neue Stapelzeile rutscht', RESTACKED, '20.06.2026'],
    ['an einem anderen Tag beginnt', MOVED, '25.06.2026'],
  ])('bleibt offen, wenn der Balken %s', async (_fall, imported, date) => {
    await openByMouse('Zahnarzt');
    const oldBar = bar('Zahnarzt');

    await runSync(imported);

    expect(oldBar).not.toBeInTheDocument();
    expect(popup('Zahnarzt')).toHaveTextContent(date);
    expect(document.activeElement).toBe(document.body);
    expectAnchoredAt(bar('Zahnarzt'));
  });

  it('folgt dem Balken auch, wenn der Fokus im Popup liegt', async () => {
    const u = await openByMouse('Zahnarzt');
    await u.click(within(popup('Zahnarzt')).getByText('20.06.2026'));
    const inside = document.activeElement as HTMLElement;
    expect(popup('Zahnarzt')).toContainElement(inside);

    await runSync(RESTACKED);

    expect(document.activeElement).toBe(inside);
    expectAnchoredAt(bar('Zahnarzt'));
  });

  it('bleibt im Kalender offen, wenn die Sperre auf einen anderen Tag wandert', async () => {
    await renderPage();
    const strip = await screen.findByTitle('Zahnarzt');
    // Erst Fokus, dann Klick, siehe oben.
    act(() => strip.focus());
    fireEvent.click(strip);
    await settle();

    await runSync(MOVED);

    expect(strip).not.toBeInTheDocument();
    expect(popup('Zahnarzt')).toHaveTextContent('25.06.2026');
    expect(document.activeElement).toBe(document.body);
    expectAnchoredAt(bar('Zahnarzt'));
  });

  it('bleibt an alter Stelle, wenn es im Monat keinen Balken mehr gibt', async () => {
    await openByMouse('Zahnarzt');
    const oldBar = bar('Zahnarzt');
    placeAt(oldBar, 77);

    await runSync(NEXT_MONTH);
    // Ein ausgehängtes Element misst im Browser überall null.
    placeAt(oldBar, 0);

    expect(popup('Zahnarzt')).toHaveTextContent('20.07.2026');
    expect(anchorSpan().style.left).toBe('77px');
    expect(document.activeElement).toBe(document.body);
  });

  it('schließt wie bisher, wenn die Sperre weg ist', async () => {
    await openByMouse('Zahnarzt');

    await runSync([URLAUB]);

    expect(queryPopup()).toBeNull();
    expect(document.activeElement).toBe(headerButton());
  });
});

describe('Sperrtermine: das sichtbare Popup bleibt beim Neuladen am Balken', () => {
  /** Jede Zelle hat ihre eigene Höhe, jede Zeile oder Stelle darin ein Pixel mehr. */
  function barTop(el: Element): number {
    const inCell = el.closest('[role="gridcell"]')!;
    const cells = [...document.querySelectorAll('[role="gridcell"]')];
    const row = parseFloat((el as HTMLElement).style.top);
    const offset = Number.isNaN(row) ? [...el.parentElement!.children].indexOf(el) : (row - 7) / 18;
    return cells.indexOf(inCell) * 100 + offset;
  }

  /** Wo Radix das Popup hinzeichnet, nicht nur wo sein Platzhalter steht. */
  // 6 px `sideOffset`, ohne Platz in jsdom nach oben geklappt.
  async function expectPopupAt(el: Element) {
    await waitFor(() => {
      const wrapper = document.querySelector<HTMLElement>('[data-radix-popper-content-wrapper]')!;
      const y = parseFloat(wrapper.style.transform.split(',')[1] ?? '');
      expect(Math.abs(y - barTop(el))).toBe(6);
    });
  }

  beforeEach(() => {
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
      this: HTMLElement,
    ) {
      // Der Platzhalter misst, wo er steht. Balken messen nach Zelle und Zeile.
      let top = 0;
      if (this.style.height === '0px' && this.style.position === 'fixed') {
        top = parseFloat(this.style.top) || 0;
      } else if (this.hasAttribute('data-blocker-id')) top = barTop(this);
      return { top, bottom: top, left: 0, right: 0, width: 10, height: 0, x: 0, y: top } as DOMRect;
    });
  });
  afterEach(() => {
    vi.restoreAllMocks();
  });

  async function openInMatrix(by: 'mouse' | 'keyboard') {
    const u = await renderMatrix();
    if (by === 'mouse') await u.click(bar('Zahnarzt'));
    else await pressOn(u, bar('Zahnarzt'));
    await expectPopupAt(bar('Zahnarzt'));
  }

  async function openInCalendar(by: 'mouse' | 'keyboard') {
    await renderPage();
    const u = user();
    const strip = await screen.findByTitle('Zahnarzt');
    act(() => strip.focus());
    // Erst Fokus, dann Klick, siehe oben.
    if (by === 'mouse') fireEvent.click(strip);
    else await u.keyboard('{Enter}');
    await expectPopupAt(strip);
    return strip;
  }

  const moved = {
    ...ZAHNARZT,
    start_at: '2026-06-25T00:00:00.000Z',
    end_at: '2026-06-25T23:59:59.000Z',
  };

  it.each(['mouse', 'keyboard'] as const)('neue Stapelzeile (%s)', async (by) => {
    await openInMatrix(by);
    const oldBar = bar('Zahnarzt');

    await runSync([PROBE, ZAHNARZT, URLAUB]);

    expect(oldBar).not.toBeInTheDocument();
    await expectPopupAt(bar('Zahnarzt'));
  });

  it.each(['mouse', 'keyboard'] as const)('anderer Starttag (%s)', async (by) => {
    await openInMatrix(by);

    await runSync([moved, URLAUB]);

    await expectPopupAt(bar('Zahnarzt'));
  });

  it.each(['mouse', 'keyboard'] as const)(
    'Kalender (%s): der Streifen rutscht in seinem Tag nach unten',
    async (by) => {
      const strip = await openInCalendar(by);
      const before = barTop(strip);

      // Wie über IPC: nach jedem Laden neue Objekte.
      await runSync([blocker(4, 2, '2026-06-20', 'Messe'), { ...ZAHNARZT }, URLAUB]);

      expect(strip).toBeInTheDocument();
      expect(barTop(strip)).not.toBe(before);
      await expectPopupAt(strip);
    },
  );

  it('folgt weiter beim Scrollen', async () => {
    await openInMatrix('mouse');
    const target = bar('Zahnarzt');
    vi.spyOn(target, 'getBoundingClientRect').mockReturnValue({
      top: 500,
      bottom: 500,
      left: 0,
      right: 0,
      width: 10,
      height: 0,
    } as DOMRect);

    fireEvent.scroll(window);

    await waitFor(() => {
      const wrapper = document.querySelector<HTMLElement>('[data-radix-popper-content-wrapper]')!;
      expect(Math.abs(parseFloat(wrapper.style.transform.split(',')[1]) - 500)).toBe(6);
    });
  });
});
