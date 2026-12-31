import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, waitFor, act, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import Dashboard from '@/routes/Dashboard';
import { mockEvent } from '@/__tests__/fixtures/fixtures';
import { showApiError } from '@/lib/errors';
import { loadErrorId } from '@/lib/loadErrorId';
import { getStatusColor, STATUS_LABELS, type BandEvent, type DashboardStats } from '@/lib/api';

vi.mock('@/lib/errors', () => ({
  showApiError: vi.fn(),
}));

// useTheme zieht SettingsProvider nach sich; fuer den Ladepfad irrelevant.
vi.mock('@/hooks/useTheme', () => ({
  useTheme: () => ({ theme: 'light', toggle: vi.fn() }),
}));

const sync = vi.hoisted(() => ({ on: false }));
vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing: sync.on }),
}));

const mockGetDashboardStats = vi.fn();
const mockListEvents = vi.fn();
const mockGetConflictsForEvents = vi.fn();

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getDashboardStats: (...args: unknown[]) => mockGetDashboardStats(...args) as Promise<unknown>,
      listEvents: (...args: unknown[]) => mockListEvents(...args) as Promise<unknown>,
      getConflictsForEvents: (...args: unknown[]) =>
        mockGetConflictsForEvents(...args) as Promise<unknown>,
    },
  };
});

function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const stats: DashboardStats = { total: 1, options: 1, negotiating: 0, confirmed: 0, cancelled: 0 };
// Zukunftstermin, damit er unter "Naechste Termine" erscheint
const futureEvent: BandEvent = {
  ...mockEvent,
  title: 'Zukunftsgig',
  start_at: '2099-03-15T19:00:00.000Z',
  end_at: '2099-03-15T21:00:00.000Z',
};

function renderDashboard() {
  return render(
    <MemoryRouter>
      <Dashboard />
    </MemoryRouter>,
  );
}

describe('Dashboard', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockGetConflictsForEvents.mockResolvedValue([]);
  });

  it('starts stats and events together (PERF-02)', async () => {
    const statsD = deferred<DashboardStats>();
    const eventsD = deferred<BandEvent[]>();
    mockGetDashboardStats.mockReturnValue(statsD.promise);
    mockListEvents.mockReturnValue(eventsD.promise);

    renderDashboard();

    // Beide Calls sind raus, obwohl keiner aufgeloest ist (sequentiell wuerde listEvents fehlen)
    await waitFor(() => {
      expect(mockGetDashboardStats).toHaveBeenCalledTimes(1);
    });
    expect(mockListEvents).toHaveBeenCalledTimes(1);
    // Konflikte brauchen die Event-IDs -> erst nach listEvents
    expect(mockGetConflictsForEvents).not.toHaveBeenCalled();

    await act(async () => {
      statsD.resolve(stats);
      eventsD.resolve([futureEvent]);
      await Promise.resolve();
    });
    expect(await screen.findByText('Zukunftsgig')).toBeTruthy();
    expect(mockGetConflictsForEvents).toHaveBeenCalledWith([futureEvent.id]);
    expect(showApiError).not.toHaveBeenCalled();
  });

  it('stats failure does not block events', async () => {
    mockGetDashboardStats.mockRejectedValue(new Error('stats down'));
    mockListEvents.mockResolvedValue([futureEvent]);

    renderDashboard();

    expect(await screen.findByText('Zukunftsgig')).toBeTruthy();
    expect(showApiError).toHaveBeenCalledTimes(1);
    expect(showApiError).toHaveBeenCalledWith(
      expect.any(Error),
      'Dashboard-Statistiken konnten nicht geladen werden',
      { id: loadErrorId(new Error('stats down')) },
    );
  });

  it('events failure keeps stats and its own error context', async () => {
    mockGetDashboardStats.mockResolvedValue(stats);
    mockListEvents.mockRejectedValue(new Error('events down'));

    renderDashboard();

    expect(await screen.findByText('Gesamt')).toBeTruthy();
    expect(showApiError).toHaveBeenCalledWith(
      expect.any(Error),
      'Termine konnten nicht geladen werden',
      { id: loadErrorId(new Error('events down')) },
    );
    expect(mockGetConflictsForEvents).not.toHaveBeenCalled();
  });

  it('zeigt Status und Ort eines kommenden Termins in lesbarer Schrift (D-11, D-24)', async () => {
    mockGetDashboardStats.mockResolvedValue(stats);
    mockListEvents.mockResolvedValue([futureEvent]);

    renderDashboard();

    // Nur die Terminzeile: die Statusnamen stehen auch auf den Zählkarten.
    const row = await screen.findByRole('button', { name: /Zukunftsgig/ });
    const badge = within(row).getByText(STATUS_LABELS[futureEvent.status]);
    const expected = document.createElement('span');
    expected.style.backgroundColor = `${getStatusColor(futureEvent.status, false)}20`;

    expect(expected.style.backgroundColor).not.toBe('');
    expect(badge.style.backgroundColor).toBe(expected.style.backgroundColor);
    expect(badge.style.color).toBe('');
    expect(badge).toHaveClass('text-foreground');

    const location = within(row).getByText(new RegExp(futureEvent.location!));
    expect(location.className).not.toMatch(/text-muted-foreground\//);
  });
});

// Ein Sync kann Termine absagen oder verschieben und Konflikte ändern. Das Dashboard wartet
// dafür nicht auf den nächsten 30-Sekunden-Takt.
describe('Dashboard: Neuladen nach Sync', () => {
  const tree = () => (
    <MemoryRouter>
      <Dashboard />
    </MemoryRouter>
  );

  function mount() {
    const { rerender, container } = render(tree());
    return {
      container,
      startSync() {
        sync.on = true;
        rerender(tree());
      },
      async endSync() {
        sync.on = false;
        rerender(tree());
        // Nicht in `act`: Dort käme der React-Commit erst nach den Frames der Fokusprüfung.
        const since = Date.now();
        await waitFor(() => expect(Date.now() - since).toBeGreaterThan(150));
      },
    };
  }

  const conflict = {
    eventId: futureEvent.id,
    memberId: 1,
    memberName: 'Max Mustermann',
    blockerTitle: 'Urlaub',
  };
  const newer: BandEvent = { ...futureEvent, id: 7, title: 'Neuer Gig' };

  beforeEach(() => {
    vi.clearAllMocks();
    sync.on = false;
    mockGetDashboardStats.mockResolvedValue(stats);
    mockListEvents.mockResolvedValue([futureEvent]);
    mockGetConflictsForEvents.mockResolvedValue([]);
  });

  it('lädt nach dem Sync-Ende sofort neu, ohne Skelett', async () => {
    const page = mount();
    await screen.findByText('Zukunftsgig');
    expect(mockListEvents).toHaveBeenCalledTimes(1);

    const eventsD = deferred<BandEvent[]>();
    mockListEvents.mockReturnValue(eventsD.promise);
    page.startSync();
    await page.endSync();
    expect(mockListEvents).toHaveBeenCalledTimes(2);
    expect(page.container.querySelector('.animate-pulse')).toBeNull();
    expect(screen.getByText('Zukunftsgig')).toBeTruthy();

    await act(async () => {
      eventsD.resolve([newer]);
      await Promise.resolve();
    });
    expect(await screen.findByText('Neuer Gig')).toBeTruthy();
  });

  it('ein noch laufendes Laden verschluckt das Neuladen nicht und überschreibt es nicht', async () => {
    const first = deferred<BandEvent[]>();
    mockListEvents.mockReturnValueOnce(first.promise).mockResolvedValue([newer]);
    sync.on = true;
    const page = mount();

    await page.endSync();
    expect(await screen.findByText('Neuer Gig')).toBeTruthy();
    await act(async () => {
      first.resolve([futureEvent]);
      await Promise.resolve();
    });

    expect(screen.queryByText('Zukunftsgig')).toBeNull();
    expect(screen.getByText('Neuer Gig')).toBeTruthy();
  });

  it('eine veraltete Antwort schreibt keine alten Statistiken', async () => {
    const oldStats = deferred<DashboardStats>();
    mockGetDashboardStats
      .mockReturnValueOnce(oldStats.promise)
      .mockResolvedValue({ ...stats, total: 22 });
    mockListEvents.mockResolvedValueOnce([futureEvent]).mockResolvedValue([newer]);
    sync.on = true;
    const page = mount();

    await page.endSync();
    expect(await screen.findByText('22')).toBeTruthy();
    await act(async () => {
      oldStats.resolve({ ...stats, total: 11 });
      await Promise.resolve();
    });

    expect(screen.queryByText('11')).toBeNull();
    expect(screen.getByText('22')).toBeTruthy();
  });

  it('späte Konflikte eines alten Ladens bringen keine alten Termine zurück', async () => {
    const oldConflicts = deferred<unknown[]>();
    mockListEvents.mockResolvedValueOnce([futureEvent]).mockResolvedValue([newer]);
    mockGetConflictsForEvents.mockReturnValueOnce(oldConflicts.promise).mockResolvedValue([]);
    sync.on = true;
    const page = mount();
    await waitFor(() => expect(mockGetConflictsForEvents).toHaveBeenCalledTimes(1));

    await page.endSync();
    expect(await screen.findByText('Neuer Gig')).toBeTruthy();
    await act(async () => {
      oldConflicts.resolve([]);
      await Promise.resolve();
    });

    expect(screen.queryByText('Zukunftsgig')).toBeNull();
    expect(screen.getByText('Neuer Gig')).toBeTruthy();
  });

  it('ein gescheitertes Neuladen lässt Zahlen, Termine und Konflikte stehen', async () => {
    mockGetConflictsForEvents.mockResolvedValue([conflict]);
    const page = mount();
    await screen.findByText('Konflikte');

    mockGetConflictsForEvents.mockRejectedValue(new Error('kaputt'));
    page.startSync();
    await page.endSync();
    expect(screen.getByText('Konflikte')).toBeTruthy();

    mockGetDashboardStats.mockRejectedValue(new Error('kaputt'));
    mockListEvents.mockRejectedValue(new Error('kaputt'));
    page.startSync();
    await page.endSync();
    expect(screen.getByText('Gesamt')).toBeTruthy();
    expect(screen.getByText('Konflikte')).toBeTruthy();
    expect(screen.getByRole('button', { name: /Zukunftsgig/ })).toBeTruthy();
  });

  const NONE = 'Keine bevorstehenden Termine.';
  const LOAD_ERROR = 'Termine konnten nicht geladen werden.';

  /** Erst ganz ohne Termine (Willkommen), dann meldet die Statistik einen. */
  async function mountEmpty() {
    mockGetDashboardStats.mockResolvedValueOnce({ ...stats, total: 0, options: 0 });
    mockListEvents.mockResolvedValueOnce([]);
    const page = mount();
    await screen.findByText('Willkommen bei BandCal!');
    return page;
  }

  it('aus dem leeren Zustand: kein Leersatz, solange die Konfliktabfrage läuft', async () => {
    const page = await mountEmpty();
    const conflicts = deferred<unknown[]>();
    mockGetConflictsForEvents.mockReturnValue(conflicts.promise);

    page.startSync();
    await page.endSync();
    expect(mockGetConflictsForEvents).toHaveBeenCalledTimes(1);
    expect(screen.queryByText(NONE)).toBeNull();
    expect(screen.getByText('Gesamt')).toBeTruthy();
    expect(screen.getByRole('button', { name: /Zukunftsgig/ })).toBeTruthy();

    await act(async () => {
      conflicts.resolve([conflict]);
      await Promise.resolve();
    });
    expect(screen.getByText('Konflikte')).toBeTruthy();
    expect(screen.queryByText(NONE)).toBeNull();
  });

  it('aus dem leeren Zustand: scheitern die Termine, steht der Ladefehler statt des Leersatzes', async () => {
    const page = await mountEmpty();
    mockListEvents.mockRejectedValue(new Error('kaputt'));

    page.startSync();
    await page.endSync();

    expect(screen.getByText(LOAD_ERROR)).toBeTruthy();
    expect(screen.getByText('Gesamt')).toBeTruthy();
    expect(screen.queryByText(NONE)).toBeNull();
  });

  it('ohne kommende Termine steht der Leersatz, auch während das Neuladen läuft', async () => {
    const past = { ...futureEvent, start_at: '2000-03-15T19:00:00.000Z' };
    mockListEvents.mockResolvedValue([past]);
    const page = mount();
    expect(await screen.findByText(NONE)).toBeTruthy();

    mockGetConflictsForEvents.mockReturnValue(deferred<unknown[]>().promise);
    page.startSync();
    await page.endSync();

    expect(screen.getByText(NONE)).toBeTruthy();
    expect(screen.queryByText(LOAD_ERROR)).toBeNull();
  });

  it('entfällt die fokussierte Terminzeile, geht der Fokus an „Neuer Termin“', async () => {
    const page = mount();
    (await screen.findByRole('button', { name: /Zukunftsgig/ })).focus();

    mockListEvents.mockResolvedValue([newer]);
    page.startSync();
    await page.endSync();

    expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Neuer Termin' }));
  });
});
