/**
 * D-21 an der Seite: Die Filter der Liste rechts machen in Matrix und Kalender
 * niemanden scheinbar frei. Die Balken werden ueber `title` gesucht, die Listenzeilen
 * ueber ihren Text (die Balken haben keinen Textinhalt).
 */
import { describe, it, expect, vi, beforeAll, beforeEach, afterEach } from 'vitest';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import Sperrtermine from '@/routes/Sperrtermine';
import { api, type Blocker, type Member } from '@/lib/api';

const NOW = '2026-06-15T12:00:00.000Z';

const backend = vi.hoisted(() => ({
  blockers: [] as Blocker[],
  isSyncing: false,
  /** Solange true, scheitert listBlockers. */
  fail: false,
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
      listEvents: () => Promise.resolve([]),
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

beforeEach(() => {
  // Nur Date einfrieren, Timer bleiben echt.
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-06-15T12:00:00'));
  backend.isSyncing = false;
  backend.fail = false;
  vi.mocked(api.listBlockers).mockClear();
});

afterEach(() => {
  vi.useRealTimers();
});

/** Rendert die Seite; `setSyncing` spielt den Zustand des Sync-Providers ein. */
function renderPage() {
  const tree = () => (
    <MemoryRouter>
      <Sperrtermine />
    </MemoryRouter>
  );
  const view = render(tree());
  return {
    setSyncing: async (value: boolean) => {
      backend.isSyncing = value;
      await act(async () => {
        view.rerender(tree());
        await Promise.resolve();
      });
    },
  };
}

/** Ein Ladevorgang holt zwei Listen: die gefilterte und die vollstaendige. */
const loads = () => vi.mocked(api.listBlockers).mock.calls.length / 2;

/** Laedt Anna und Ben und filtert die Liste rechts auf Anna. */
async function renderFilteredToAnna() {
  backend.blockers = [ANNA, BEN];
  const user = userEvent.setup();
  renderPage();
  await screen.findByText('Urlaub');
  await user.selectOptions(screen.getByLabelText('Mitglied filtern'), '1');
  await waitFor(() => expect(screen.queryByText('Urlaub')).toBeNull());
  expect(screen.getByText('Zahnarzt')).toBeInTheDocument();
  return user;
}

describe('Sperrtermine: Filter der Liste und Ansichten (D-21)', () => {
  it('calendar keeps the blockers of members filtered out of the list', async () => {
    await renderFilteredToAnna();

    expect(screen.getAllByTitle('Urlaub')).toHaveLength(1);
    expect(screen.getAllByTitle('Zahnarzt')).toHaveLength(1);
  });

  it('matrix keeps the blockers of members filtered out of the list', async () => {
    const user = await renderFilteredToAnna();

    await user.click(screen.getByRole('button', { name: 'Matrix' }));

    expect(screen.getAllByTitle('Urlaub')).toHaveLength(1);
    expect(screen.getAllByTitle('Zahnarzt')).toHaveLength(1);
  });

  it('shows past blockers in the calendar instead of the empty state', async () => {
    backend.blockers = [BEN_PAST];
    renderPage();

    expect(await screen.findAllByTitle('Messe')).toHaveLength(1);
    expect(screen.queryByText(/Noch keine Sperrtermine/)).toBeNull();
    expect(screen.getByText('Keine Sperrtermine gefunden.')).toBeInTheDocument();
    expect(screen.queryByText('Messe')).toBeNull();
  });

  it('shows the empty state without any blocker', async () => {
    backend.blockers = [];
    renderPage();

    expect(await screen.findByText(/Noch keine Sperrtermine/)).toBeInTheDocument();
  });
});

describe('Sperrtermine: nach einem Sync neu laden', () => {
  it('loads once on mount and not again while nothing syncs', async () => {
    backend.blockers = [ANNA];
    const { setSyncing } = renderPage();
    await screen.findByText('Zahnarzt');

    await setSyncing(false);

    expect(loads()).toBe(1);
  });

  it('shows newly imported blockers as soon as the sync ends', async () => {
    backend.blockers = [ANNA];
    const { setSyncing } = renderPage();
    await screen.findByText('Zahnarzt');

    await setSyncing(true);
    expect(loads()).toBe(1);
    backend.blockers = [ANNA, BEN];
    await setSyncing(false);

    // Kalender und Liste, ohne Seitenwechsel
    expect(await screen.findByText('Urlaub')).toBeInTheDocument();
    expect(screen.getAllByTitle('Urlaub')).toHaveLength(1);
    expect(loads()).toBe(2);
  });

  it('reloads once when a sync that ran before mount ends', async () => {
    backend.blockers = [ANNA];
    backend.isSyncing = true;
    const { setSyncing } = renderPage();
    await screen.findByText('Zahnarzt');
    expect(loads()).toBe(1);

    backend.blockers = [ANNA, BEN];
    await setSyncing(false);

    expect(await screen.findByText('Urlaub')).toBeInTheDocument();
    expect(loads()).toBe(2);
  });

  it('keeps every member hidden in the legend hidden', async () => {
    backend.blockers = [ANNA];
    const { setSyncing } = renderPage();
    await screen.findByText('Zahnarzt');
    await userEvent.setup().click(screen.getByRole('button', { name: 'Keine' }));
    expect(screen.queryByTitle('Zahnarzt')).toBeNull();

    await setSyncing(true);
    backend.blockers = [ANNA, BEN];
    await setSyncing(false);
    await screen.findByText('Urlaub');

    expect(screen.queryByTitle('Zahnarzt')).toBeNull();
    expect(screen.queryByTitle('Urlaub')).toBeNull();
  });

  it('keeps the list filter for the reload', async () => {
    backend.blockers = [ANNA];
    const { setSyncing } = renderPage();
    await screen.findByText('Zahnarzt');
    await userEvent.setup().selectOptions(screen.getByLabelText('Mitglied filtern'), '1');

    await setSyncing(true);
    vi.mocked(api.listBlockers).mockClear();
    await setSyncing(false);

    expect(api.listBlockers).toHaveBeenCalledWith(1, false);
    expect(loads()).toBe(1);
  });
});

describe('Sperrtermine: erstes Laden scheitert', () => {
  const errorHint = () => screen.queryByRole('alert');
  const retryButton = () => screen.getByRole('button', { name: 'Erneut versuchen' });
  const emptyState = () => screen.queryByText(/Noch keine Sperrtermine/);

  async function renderFailed() {
    backend.blockers = [ANNA];
    backend.fail = true;
    const page = renderPage();
    await screen.findByRole('alert');
    return page;
  }

  it('shows an error instead of the empty state', async () => {
    await renderFailed();

    expect(errorHint()).toHaveTextContent('Sperrtermine konnten nicht geladen werden.');
    expect(retryButton()).toBeInTheDocument();
    expect(emptyState()).toBeNull();
    expect(screen.queryByRole('grid')).toBeNull();
  });

  it('loads on „Erneut versuchen“ and focuses the header button', async () => {
    await renderFailed();
    const u = userEvent.setup();

    backend.fail = false;
    act(() => retryButton().focus());
    await u.keyboard('{Enter}');

    expect(await screen.findByText('Zahnarzt')).toBeInTheDocument();
    expect(errorHint()).toBeNull();
    await waitFor(() =>
      expect(document.activeElement).toBe(
        screen.getByRole('button', { name: 'Blocker hinzufügen' }),
      ),
    );
  });

  it('keeps the error and the focus when the retry fails again', async () => {
    await renderFailed();
    const u = userEvent.setup();

    act(() => retryButton().focus());
    await u.keyboard('{Enter}');
    await waitFor(() => expect(loads()).toBe(2));

    expect(errorHint()).toBeInTheDocument();
    expect(emptyState()).toBeNull();
    expect(document.activeElement).toBe(retryButton());
  });

  it('keeps the error while the retry is still running', async () => {
    await renderFailed();
    backend.fail = false;
    vi.mocked(api.listBlockers).mockImplementationOnce(() => new Promise(() => {}));

    await userEvent.setup().click(retryButton());

    expect(errorHint()).toBeInTheDocument();
    expect(emptyState()).toBeNull();
  });

  it('clears the error when a sync ends and the reload succeeds', async () => {
    const { setSyncing } = await renderFailed();

    backend.fail = false;
    await setSyncing(true);
    await setSyncing(false);

    expect(await screen.findByText('Zahnarzt')).toBeInTheDocument();
    expect(errorHint()).toBeNull();
  });

  it('keeps the loaded data when a later reload fails', async () => {
    backend.blockers = [ANNA];
    const { setSyncing } = renderPage();
    await screen.findByText('Zahnarzt');

    backend.fail = true;
    await setSyncing(true);
    await setSyncing(false);
    await waitFor(() => expect(loads()).toBe(2));

    expect(screen.getByText('Zahnarzt')).toBeInTheDocument();
    expect(errorHint()).toBeNull();
    expect(emptyState()).toBeNull();
  });
});
