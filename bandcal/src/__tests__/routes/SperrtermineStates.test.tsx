import { describe, it, expect, vi, beforeAll, beforeEach, afterEach } from 'vitest';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { toast } from 'sonner';
import Sperrtermine from '@/routes/Sperrtermine';
import { api, type BandEvent, type Blocker, type Member } from '@/lib/api';
import { loadErrorId } from '@/lib/loadErrorId';
import {
  resetPendingDeletesForTests,
  scheduleEventDelete,
  undoEventDelete,
} from '@/lib/pendingDeletes';
import { resetSyncActivityForTests } from '@/lib/syncActivity';
import { mockEvent } from '@/__tests__/fixtures/fixtures';

// UX-10, UX-11, UX-16: Die Sperrtermine-Seite unterscheidet laden, leer, gefiltert und Fehler.

const NOW = '2026-06-15T12:00:00.000Z';

const backend = vi.hoisted(() => ({
  blockers: [] as Blocker[],
  events: [] as BandEvent[],
  isSyncing: false,
  /** Solange true, scheitert listBlockers. */
  fail: false,
}));

vi.mock('sonner', () => ({
  toast: Object.assign(vi.fn(), {
    dismiss: vi.fn(),
    success: vi.fn(),
    warning: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    custom: vi.fn(),
  }),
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
      listBlockers: vi.fn((memberId?: number, includePast?: boolean) => {
        if (backend.fail) {
          // So kommt ein Fehler aus invoke an: als Text.
          // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors
          return Promise.reject('Datenbank gesperrt');
        }
        return Promise.resolve(
          backend.blockers.filter(
            (b) =>
              (memberId === undefined || b.member_id === memberId) &&
              (includePast || b.end_at >= NOW),
          ),
        );
      }),
      listMembers: () => Promise.resolve([member(1, 'Anna'), member(2, 'Ben')]),
      listEvents: () => Promise.resolve(backend.events),
      deleteEvent: () => Promise.resolve(),
      getDbPath: () =>
        Promise.resolve({ path: 'C:/test/bandcal.sqlite', isNetwork: false, isCustom: false }),
    },
  };
});

vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({
    isSyncing: backend.isSyncing,
    triggerFullSync: vi.fn(() => Promise.resolve()),
  }),
}));

function blocker(id: number, memberId: number, day: string, title: string): Blocker {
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
  };
}

const ANNA = blocker(1, 1, '2026-06-20', 'Zahnarzt');
const BEN = blocker(2, 2, '2026-06-22', 'Urlaub');
const BEN_PAST = blocker(3, 2, '2026-06-03', 'Messe');

const FEST: BandEvent = {
  ...mockEvent,
  title: 'Sommerfest',
  start_at: '2026-06-25T18:00:00.000Z',
  end_at: '2026-06-25T22:00:00.000Z',
};

beforeAll(() => {
  // react-resizable-panels braucht ResizeObserver, den jsdom nicht liefert.
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
});

beforeEach(() => {
  // Nur Date einfrieren, Timer bleiben echt.
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-06-15T12:00:00'));
  backend.blockers = [];
  backend.events = [];
  backend.isSyncing = false;
  backend.fail = false;
  vi.mocked(api.listBlockers).mockClear();
  vi.mocked(toast.error).mockClear();
  resetPendingDeletesForTests();
  resetSyncActivityForTests({ idle: true });
});

afterEach(() => {
  resetPendingDeletesForTests();
  vi.useRealTimers();
});

/** Rendert die Seite; `sync` lässt einen Sync beginnen und enden, die Seite lädt neu. */
function renderPage() {
  const tree = () => (
    <MemoryRouter>
      <Sperrtermine />
    </MemoryRouter>
  );
  const view = render(tree());
  const setSyncing = (value: boolean) =>
    act(async () => {
      backend.isSyncing = value;
      view.rerender(tree());
      await Promise.resolve();
    });
  return {
    user: userEvent.setup(),
    sync: async () => {
      await setSyncing(true);
      await setSyncing(false);
    },
  };
}

const skeleton = () => screen.queryByRole('status', { name: 'Sperrtermine werden geladen' });
const emptyText = () => screen.queryByText(/Noch keine Sperrtermine/);
const filteredText = () => screen.queryByText('Keine Sperrtermine gefunden.');
const resetButton = () => screen.queryByRole('button', { name: 'Filter zurücksetzen' });
const memberSelect = () => screen.getByLabelText('Mitglied filtern');
const errorText = 'Sperrtermine konnten nicht geladen werden.';

describe('Zustände der Sperrtermine-Seite', () => {
  it('erstes Laden offen: Skelett statt Leertext und Kalender, beim Filterwechsel keins', async () => {
    backend.blockers = [ANNA];
    let resolve!: (list: Blocker[]) => void;
    vi.mocked(api.listBlockers).mockImplementationOnce(
      () => new Promise<Blocker[]>((res) => (resolve = res)),
    );
    const { user } = renderPage();

    expect(skeleton()).toBeInTheDocument();
    expect(emptyText()).toBeNull();
    expect(screen.queryByRole('grid')).toBeNull();

    await act(async () => {
      resolve([ANNA]);
      await Promise.resolve();
    });
    expect(await screen.findByText('Zahnarzt')).toBeInTheDocument();
    expect(skeleton()).toBeNull();

    vi.mocked(api.listBlockers).mockImplementationOnce(() => new Promise(() => {}));
    await user.selectOptions(memberSelect(), '1');

    expect(skeleton()).toBeNull();
    expect(screen.getByRole('grid')).toBeInTheDocument();
  });

  it('leer geladen: bietet Synchen und Anlegen an, Anlegen öffnet den Dialog', async () => {
    const { user } = renderPage();
    expect(await screen.findByText(/Noch keine Sperrtermine/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Feeds synchen' })).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Sperrtermin anlegen' }));

    expect(await screen.findByRole('dialog', { name: 'Neuer Blocker' })).toBeInTheDocument();
  });

  it('Mitgliedsfilter ohne Treffer: „Filter zurücksetzen“ zeigt alle samt vergangenen', async () => {
    backend.blockers = [BEN, BEN_PAST];
    const { user } = renderPage();
    await screen.findByText('Urlaub');
    await user.selectOptions(memberSelect(), '1');
    await waitFor(() => expect(filteredText()).toBeInTheDocument());

    await user.click(screen.getByRole('button', { name: 'Filter zurücksetzen' }));

    expect(memberSelect()).toHaveValue('');
    expect(memberSelect()).toHaveDisplayValue('Alle Mitglieder');
    expect(document.activeElement).toBe(memberSelect());
    expect(screen.getByRole('button', { name: 'Vergangene aus' })).toBeInTheDocument();
    expect(await screen.findByText('Messe')).toBeInTheDocument();
    expect(screen.getByText('Urlaub')).toBeInTheDocument();
    expect(resetButton()).toBeNull();
  });

  it('nur vergangene Sperren: gefilterter Zustand, Zurücksetzen zeigt sie', async () => {
    backend.blockers = [BEN_PAST];
    const { user } = renderPage();
    await waitFor(() => expect(filteredText()).toBeInTheDocument());
    expect(emptyText()).toBeNull();
    expect(screen.queryByText('Messe')).toBeNull();

    await user.click(screen.getByRole('button', { name: 'Filter zurücksetzen' }));

    expect(await screen.findByText('Messe')).toBeInTheDocument();
    expect(filteredText()).toBeNull();
  });

  const headerButton = () => screen.getByRole('button', { name: 'Blocker hinzufügen' });
  const bars = (title: string) => screen.queryAllByTitle(title);

  /** Der Fehler steht an der Stelle der leeren Liste, Kalender und Filter bleiben. */
  async function expectListError(title: string) {
    expect(await screen.findByRole('alert')).toHaveTextContent(errorText);
    expect(screen.getByRole('grid')).toBeInTheDocument();
    expect(bars(title)).toHaveLength(1);
    expect(memberSelect()).toBeInTheDocument();
    expect(filteredText()).toBeNull();
    expect(resetButton()).toBeNull();
    // „0 Einträge“ wäre dieselbe Behauptung wie „nichts gefunden“.
    expect(screen.queryByText(/^0 Einträge/)).toBeNull();
  }

  /** Ein gelungenes Laden räumt den Fehler weg, der Fokus des Knopfs geht an den Kopf. */
  async function expectRecovery(user: ReturnType<typeof userEvent.setup>, row: string) {
    backend.fail = false;
    // Per Tastatur: In jsdom gilt jeder Mausklick im Panel als Griff an den Trenner.
    act(() => screen.getByRole('button', { name: 'Erneut versuchen' }).focus());
    await user.keyboard('{Enter}');

    expect(await screen.findByText(row)).toBeInTheDocument();
    expect(screen.queryByRole('alert')).toBeNull();
    await waitFor(() => expect(document.activeElement).toBe(headerButton()));
  }

  it('Filterwechsel mit Ladefehler bei leerer Liste: Fehler in der Liste, Balken bleiben', async () => {
    backend.blockers = [BEN];
    const { user } = renderPage();
    await screen.findByText('Urlaub');
    await user.selectOptions(memberSelect(), '1');
    await waitFor(() => expect(filteredText()).toBeInTheDocument());

    backend.fail = true;
    await user.selectOptions(memberSelect(), '2');

    await expectListError('Urlaub');
    await expectRecovery(user, 'Urlaub');
  });

  it('Zurücksetzen mit Ladefehler: Fehler in der Liste, danach gelingt das Laden', async () => {
    backend.blockers = [BEN_PAST];
    const { user } = renderPage();
    await waitFor(() => expect(filteredText()).toBeInTheDocument());

    backend.fail = true;
    await user.click(screen.getByRole('button', { name: 'Filter zurücksetzen' }));

    await expectListError('Messe');
    await expectRecovery(user, 'Messe');
  });

  it('gelingt das Laden ohne Treffer, weicht der Ladefehler dem gefilterten Zustand', async () => {
    backend.blockers = [BEN];
    const { user } = renderPage();
    await screen.findByText('Urlaub');
    await user.selectOptions(memberSelect(), '1');
    await waitFor(() => expect(filteredText()).toBeInTheDocument());

    backend.fail = true;
    await user.click(screen.getByRole('button', { name: 'Vergangene ein' }));
    await expectListError('Urlaub');

    backend.fail = false;
    await user.click(screen.getByRole('button', { name: 'Erneut versuchen' }));

    await waitFor(() => expect(filteredText()).toBeInTheDocument());
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('Neuladen mit offenem Popup scheitert: Popup und Balken bleiben', async () => {
    backend.blockers = [BEN_PAST];
    const { user, sync } = renderPage();
    await user.click(await screen.findByTitle('Messe'));
    expect(await screen.findByRole('dialog')).toBeInTheDocument();

    backend.fail = true;
    await sync();

    expect(await screen.findByRole('alert')).toHaveTextContent(errorText);
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    expect(screen.getByRole('grid', { hidden: true })).toBeInTheDocument();
    expect(bars('Messe')).toHaveLength(1);
  });

  it('die Matrix behält ihre Zeilen, der Kalender danach seine Balken', async () => {
    backend.blockers = [BEN];
    const { user, sync } = renderPage();
    await screen.findByText('Urlaub');
    await user.selectOptions(memberSelect(), '1');
    await waitFor(() => expect(filteredText()).toBeInTheDocument());
    await user.click(screen.getByRole('button', { name: 'Matrix' }));

    backend.fail = true;
    await sync();
    await waitFor(() => expect(toast.error).toHaveBeenCalled());

    expect(bars('Urlaub')).toHaveLength(1);
    expect(screen.queryByRole('alert')).toBeNull();

    await user.click(screen.getByRole('button', { name: 'Kalender' }));

    await expectListError('Urlaub');
  });

  it('Neuladen scheitert: nach leerem Stand der Ladefehler, nach gefülltem bleibt der Kalender', async () => {
    const { user, sync } = renderPage();
    await screen.findByText(/Noch keine Sperrtermine/);

    backend.fail = true;
    await sync();

    expect(await screen.findByRole('alert')).toHaveTextContent(errorText);
    expect(emptyText()).toBeNull();
    expect(skeleton()).toBeNull();
    // Ohne jeden Bestand füllt der Fehler die Seite.
    expect(screen.queryByRole('grid')).toBeNull();

    backend.fail = false;
    backend.blockers = [ANNA];
    await user.click(screen.getByRole('button', { name: 'Erneut versuchen' }));
    expect(await screen.findByText('Zahnarzt')).toBeInTheDocument();

    vi.mocked(toast.error).mockClear();
    backend.fail = true;
    await sync();
    await waitFor(() => expect(toast.error).toHaveBeenCalled());

    expect(screen.getByText('Zahnarzt')).toBeInTheDocument();
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('ausgeblendeter Termin fehlt im Sperrkalender, nach „Rückgängig“ ist er wieder da', async () => {
    backend.blockers = [ANNA];
    backend.events = [FEST];
    renderPage();
    const day = () => screen.queryByRole('gridcell', { name: /Termine: Sommerfest/ });
    await waitFor(() => expect(day()).toBeInTheDocument());

    await act(async () => {
      expect(await scheduleEventDelete(FEST)).toBe(true);
    });
    expect(day()).toBeNull();

    act(() => {
      expect(undoEventDelete(FEST.id)).toBe(true);
    });
    expect(day()).toBeInTheDocument();
  });

  it('zwei gescheiterte Ladeversuche mit demselben Text tragen dieselbe id', async () => {
    backend.fail = true;
    const { user } = renderPage();
    await screen.findByRole('alert');

    await user.click(screen.getByRole('button', { name: 'Erneut versuchen' }));
    await waitFor(() => expect(toast.error).toHaveBeenCalledTimes(2));

    const ids = vi.mocked(toast.error).mock.calls.map((call) => call[1]?.id);
    expect(ids).toEqual([loadErrorId('Datenbank gesperrt'), loadErrorId('Datenbank gesperrt')]);
  });
});
