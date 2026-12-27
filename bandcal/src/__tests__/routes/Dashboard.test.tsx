import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, waitFor, act, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import Dashboard from '@/routes/Dashboard';
import { mockEvent } from '@/__tests__/fixtures/fixtures';
import { showApiError } from '@/lib/errors';
import { getStatusColor, STATUS_LABELS, type BandEvent, type DashboardStats } from '@/lib/api';

vi.mock('@/lib/errors', () => ({
  showApiError: vi.fn(),
}));

// useTheme zieht SettingsProvider nach sich; fuer den Ladepfad irrelevant.
vi.mock('@/hooks/useTheme', () => ({
  useTheme: () => ({ theme: 'light', toggle: vi.fn() }),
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
