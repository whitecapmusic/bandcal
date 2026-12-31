import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import Dashboard from '@/routes/Dashboard';
import { mockEvent } from '@/__tests__/fixtures/fixtures';
import { showApiError } from '@/lib/errors';
import { loadErrorId } from '@/lib/loadErrorId';
import {
  flushPendingDeletes,
  resetPendingDeletesForTests,
  scheduleEventDelete,
  undoEventDelete,
} from '@/lib/pendingDeletes';
import { resetSyncActivityForTests } from '@/lib/syncActivity';
import type { BandEvent, DashboardStats } from '@/lib/api';

// Ausgeblendete Termine zählen im Dashboard nirgends mit (D-07). Scheitert das Laden,
// bleibt es ehrlich (D-22) und meldet sich je Fehlertext nur einmal (D-23).

const sync = vi.hoisted(() => ({ on: false }));
vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing: sync.on }),
}));
vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
vi.mock('@/hooks/useTheme', () => ({
  useTheme: () => ({ theme: 'light', toggle: vi.fn() }),
}));
vi.mock('sonner', () => ({
  toast: Object.assign(vi.fn(), {
    dismiss: vi.fn(),
    success: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
  }),
}));

const mockGetDashboardStats = vi.fn();
const mockListEvents = vi.fn();
const mockGetConflictsForEvents = vi.fn();
const mockDeleteEvent = vi.fn();

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getDashboardStats: () => mockGetDashboardStats() as Promise<unknown>,
      listEvents: () => mockListEvents() as Promise<unknown>,
      getConflictsForEvents: (ids: number[]) => mockGetConflictsForEvents(ids) as Promise<unknown>,
      deleteEvent: (id: number) => mockDeleteEvent(id) as Promise<unknown>,
      getDbPath: () =>
        Promise.resolve({ path: 'C:/test/bandcal.sqlite', isNetwork: false, isCustom: false }),
    },
  };
});

function event(id: number, patch: Partial<BandEvent> = {}): BandEvent {
  const day = String(id).padStart(2, '0');
  return {
    ...mockEvent,
    id,
    uid: `uid-${id}`,
    title: `Gig ${id}`,
    status: 'TENTATIVE',
    start_at: `2099-03-${day}T19:00:00.000Z`,
    end_at: `2099-03-${day}T21:00:00.000Z`,
    ...patch,
  };
}

// Sechs kommende, dazu je ein abgesagter und ein vergangener Termin.
const E1 = event(1);
const E2 = event(2, { status: 'CONFIRMED' });
const ALL: BandEvent[] = [
  E1,
  E2,
  event(3, { status: 'NEGOTIATING' }),
  event(4),
  event(5),
  event(6, { status: 'CONFIRMED' }),
  event(7, { status: 'CANCELLED' }),
  event(8, {
    status: 'CONFIRMED',
    start_at: '2000-03-08T19:00:00.000Z',
    end_at: '2000-03-08T21:00:00.000Z',
  }),
];
const STATS: DashboardStats = {
  total: 8,
  options: 3,
  negotiating: 1,
  confirmed: 3,
  cancelled: 1,
};
const NO_STATS: DashboardStats = {
  total: 0,
  options: 0,
  negotiating: 0,
  confirmed: 0,
  cancelled: 0,
};

const WELCOME = 'Willkommen bei BandCal!';
const LOAD_ERROR = 'Termine konnten nicht geladen werden.';

function mount() {
  const user = userEvent.setup();
  const tree = () => (
    <MemoryRouter>
      <Dashboard />
    </MemoryRouter>
  );
  const { rerender } = render(tree());
  return {
    user,
    /** Ein beendeter Sync lädt das Dashboard neu. */
    async reload() {
      sync.on = true;
      rerender(tree());
      sync.on = false;
      rerender(tree());
      // Nicht in `act`: Dort käme der React-Commit erst nach den Frames der Fokusprüfung.
      const since = Date.now();
      await waitFor(() => expect(Date.now() - since).toBeGreaterThan(150));
    },
  };
}

async function hide(target: BandEvent) {
  await act(async () => {
    expect(await scheduleEventDelete(target)).toBe(true);
  });
}

function undo(target: BandEvent) {
  act(() => {
    expect(undoEventDelete(target.id)).toBe(true);
  });
}

async function execute() {
  await act(async () => {
    expect(await flushPendingDeletes()).toEqual({ failed: 0, unreadable: 0 });
  });
}

/** Zahl auf der Karte. „Vertrag“ und „Bestätigt“ stehen auch an den Terminzeilen. */
function card(label: string) {
  const title = screen.getByText(label, { selector: 'span.text-sm' });
  return Number(title.closest('div.rounded-lg')?.querySelector('p')?.textContent);
}

function numbers(): DashboardStats {
  return {
    total: card('Gesamt'),
    options: card('Optionen'),
    negotiating: card('Vertrag'),
    confirmed: card('Bestätigt'),
    cancelled: card('Abgesagt'),
  };
}

const row = (title: string) => screen.queryByRole('button', { name: new RegExp(title) });

beforeEach(() => {
  vi.clearAllMocks();
  sync.on = false;
  resetPendingDeletesForTests();
  resetSyncActivityForTests({ idle: true });
  mockGetDashboardStats.mockResolvedValue(STATS);
  mockListEvents.mockResolvedValue(ALL);
  mockGetConflictsForEvents.mockResolvedValue([]);
  mockDeleteEvent.mockResolvedValue(undefined);
});

afterEach(() => {
  resetPendingDeletesForTests();
});

describe('Dashboard: ausgeblendete Termine (D-07)', () => {
  it('der sechste Termin rückt nach', async () => {
    mount();
    await screen.findByText('Gig 1');
    expect(row('Gig 6')).toBeNull();

    await hide(E2);

    expect(row('Gig 2')).toBeNull();
    expect(row('Gig 6')).not.toBeNull();
  });

  it('die Zahlen sinken sofort, „Rückgängig“ bringt die alten zurück', async () => {
    mount();
    await screen.findByText('Gig 1');
    expect(numbers()).toEqual(STATS);

    await hide(E2);
    expect(numbers()).toEqual({ ...STATS, total: 7, confirmed: 2 });

    undo(E2);
    expect(numbers()).toEqual(STATS);
    expect(row('Gig 2')).not.toBeNull();
  });

  it('nach dem Ausführen und Neuladen mit neuer Statistik stehen dieselben Zahlen', async () => {
    const page = mount();
    await screen.findByText('Gig 1');
    await hide(E2);
    await execute();
    const after = { ...STATS, total: 7, confirmed: 2 };
    expect(numbers()).toEqual(after);

    mockListEvents.mockResolvedValue(ALL.filter((e) => e !== E2));
    mockGetDashboardStats.mockResolvedValue(after);
    await page.reload();

    expect(numbers()).toEqual(after);
  });

  it('alte Statistik neben neuer Liste: kein Sprung', async () => {
    const page = mount();
    await screen.findByText('Gig 1');
    await hide(E2);
    await execute();

    mockListEvents.mockResolvedValue(ALL.filter((e) => e !== E2));
    await page.reload();

    expect(numbers()).toEqual({ ...STATS, total: 7, confirmed: 2 });
  });

  it('die Konfliktliste nennt den ausgeblendeten Termin nicht', async () => {
    mockGetConflictsForEvents.mockResolvedValue(
      [E1, E2].map((e) => ({
        eventId: e.id,
        memberId: 1,
        memberName: 'Max Mustermann',
        blockerTitle: `Urlaub ${e.id}`,
      })),
    );
    mount();
    await screen.findByText('Konflikte');
    expect(screen.getByText('(Urlaub 2)')).toBeInTheDocument();

    await hide(E2);

    expect(screen.queryByText('(Urlaub 2)')).not.toBeInTheDocument();
    expect(screen.queryByText('Gig 2')).not.toBeInTheDocument();
    expect(screen.getByText('(Urlaub 1)')).toBeInTheDocument();
  });

  it('einziger Termin ausgeblendet: Willkommen, „Rückgängig“ bringt das Dashboard zurück', async () => {
    mockListEvents.mockResolvedValue([E1]);
    mockGetDashboardStats.mockResolvedValue({ ...NO_STATS, total: 1, options: 1 });
    mount();
    await screen.findByText('Gig 1');

    await hide(E1);
    expect(screen.getByText(WELCOME)).toBeInTheDocument();

    undo(E1);
    expect(screen.queryByText(WELCOME)).not.toBeInTheDocument();
    expect(row('Gig 1')).not.toBeNull();
    expect(card('Gesamt')).toBe(1);
  });

  it('Neuladen scheitert, während der einzige Termin ausgeblendet ist: Ladefehler', async () => {
    mockListEvents.mockResolvedValue([E1]);
    mockGetDashboardStats.mockResolvedValue({ ...NO_STATS, total: 1, options: 1 });
    const page = mount();
    await screen.findByText('Gig 1');
    await hide(E1);

    mockListEvents.mockRejectedValue('kaputt');
    await page.reload();
    expect(screen.queryByText(WELCOME)).not.toBeInTheDocument();
    expect(screen.getByRole('alert')).toHaveTextContent(LOAD_ERROR);

    undo(E1);
    expect(row('Gig 1')).not.toBeNull();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });
});

describe('Dashboard: ehrlich bei Fehlern (D-22, D-23)', () => {
  it('leeres Dashboard, dann Ausfall: Ladefehler statt Willkommen, danach wieder leer', async () => {
    mockListEvents.mockResolvedValue([]);
    mockGetDashboardStats.mockResolvedValue(NO_STATS);
    const page = mount();
    await screen.findByText(WELCOME);

    mockListEvents.mockRejectedValue('kaputt');
    mockGetDashboardStats.mockRejectedValue('kaputt');
    await page.reload();
    expect(screen.queryByText(WELCOME)).not.toBeInTheDocument();
    expect(screen.getByRole('alert')).toHaveTextContent(LOAD_ERROR);

    mockListEvents.mockResolvedValue([]);
    mockGetDashboardStats.mockResolvedValue(NO_STATS);
    await page.user.click(screen.getByRole('button', { name: 'Erneut versuchen' }));
    expect(await screen.findByText(WELCOME)).toBeInTheDocument();
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Neuer Termin erstellen' })).toHaveFocus(),
    );
  });

  it('Statistik scheitert, Liste ist leer geladen: Willkommen', async () => {
    mockListEvents.mockResolvedValue([]);
    mockGetDashboardStats.mockRejectedValue('kaputt');
    mount();
    expect(await screen.findByText(WELCOME)).toBeInTheDocument();
  });

  it('Statistik meldet 0, Liste scheitert: Ladefehler', async () => {
    mockListEvents.mockRejectedValue('kaputt');
    mockGetDashboardStats.mockResolvedValue(NO_STATS);
    mount();
    expect(await screen.findByRole('alert')).toHaveTextContent(LOAD_ERROR);
    expect(screen.queryByText(WELCOME)).not.toBeInTheDocument();
  });

  it('beide Abfragen scheitern mit demselben Text: eine Toast-id', async () => {
    mockListEvents.mockRejectedValue('kaputt');
    mockGetDashboardStats.mockRejectedValue('kaputt');
    mount();
    await screen.findByRole('alert');

    const ids = vi.mocked(showApiError).mock.calls.map((call) => call[2]?.id);
    expect(ids).toEqual([loadErrorId('kaputt'), loadErrorId('kaputt')]);
  });

  it('auch die Konfliktabfrage meldet sich mit der Toast-id', async () => {
    mockGetConflictsForEvents.mockRejectedValue('kaputt');
    mount();
    await screen.findByText('Gig 1');

    await waitFor(() =>
      expect(showApiError).toHaveBeenCalledWith(
        'kaputt',
        'Konflikte konnten nicht geladen werden',
        {
          id: loadErrorId('kaputt'),
        },
      ),
    );
  });
});
