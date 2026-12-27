import { describe, it, expect, vi, beforeEach } from 'vitest';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { addMonths, format } from 'date-fns';
import { ImportTab } from '@/components/icloud/ImportTab';
import { mockEvent, mockSettings } from '@/__tests__/fixtures/fixtures';
import type { ICloudEvent } from '@/lib/api';

// Ein Sync importiert iCloud-Termine. Der Import-Reiter lädt danach still neu: ohne
// Skelett, Ansicht, Monat und Auswahl bleiben.

const sync = vi.hoisted(() => ({ on: false }));
const mockListIcloud = vi.fn();
const mockChanges = vi.fn();
const mockListEvents = vi.fn();

vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing: sync.on, caldavSyncError: null }),
}));
vi.mock('sonner', () => ({ toast: { info: vi.fn(), error: vi.fn() } }));
vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getSettings: () => Promise.resolve({ ...mockSettings, caldav_connected: 1 }),
      listIcloudEvents: () => mockListIcloud() as Promise<unknown>,
      checkIcloudChanges: () => mockChanges() as Promise<unknown>,
      listEvents: () => mockListEvents() as Promise<unknown>,
      listBlockers: () => Promise.resolve([]),
      listMembers: () => Promise.resolve([]),
    },
  };
});

function icloud(id: number, title: string, patch: Partial<ICloudEvent> = {}): ICloudEvent {
  const day = format(new Date(), 'yyyy-MM');
  return {
    id,
    uid: `uid-${id}`,
    etag: null,
    href: null,
    title,
    startAt: `${day}-15T18:00:00.000Z`,
    endAt: `${day}-15T20:00:00.000Z`,
    location: null,
    description: null,
    allDay: 0,
    rawIcs: null,
    lastSyncedAt: '2026-01-01T00:00:00.000Z',
    createdAt: '2026-01-01T00:00:00.000Z',
    forwardedEventId: null,
    ...patch,
  };
}

const fallback = { current: null as HTMLButtonElement | null };

function tree() {
  return (
    <>
      <button
        type="button"
        ref={(el) => {
          fallback.current = el;
        }}
      >
        Fester Platz
      </button>
      <ImportTab
        onForwardSingle={vi.fn()}
        onForwardBatch={vi.fn()}
        getFocusFallback={() => fallback.current}
      />
    </>
  );
}

function mount() {
  const user = userEvent.setup();
  const { rerender, container } = render(tree());
  return {
    user,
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

const row = (title: string) => screen.getByText(title).closest('button')!;

beforeEach(() => {
  vi.clearAllMocks();
  sync.on = false;
  mockListIcloud.mockResolvedValue([icloud(1, 'Alpha'), icloud(2, 'Beta'), icloud(3, 'Gamma')]);
  mockChanges.mockResolvedValue([]);
  mockListEvents.mockResolvedValue([]);
});

describe('iCloud-Import: Neuladen nach Sync', () => {
  it('lädt still neu: kein Skelett, neue Termine erscheinen', async () => {
    const page = mount();
    await screen.findByText('Alpha');

    let answer!: (list: ICloudEvent[]) => void;
    mockListIcloud.mockReturnValue(new Promise((r) => (answer = r)));
    page.startSync();
    await page.endSync();
    expect(page.container.querySelector('.animate-pulse')).toBeNull();
    expect(screen.getByText('Alpha')).toBeInTheDocument();

    await act(async () => {
      answer([icloud(1, 'Alpha'), icloud(4, 'Delta')]);
      await Promise.resolve();
    });
    expect(await screen.findByText('Delta')).toBeInTheDocument();
    expect(screen.queryByText('Beta')).not.toBeInTheDocument();
  });

  it('die Auswahl bleibt, ohne verschwundene und weitergeleitete Termine', async () => {
    const page = mount();
    await screen.findByText('Alpha');
    await page.user.click(screen.getByRole('button', { name: 'Alle auswählen' }));
    expect(screen.getByText('3 Termine ausgewählt')).toBeInTheDocument();

    mockListIcloud.mockResolvedValue([
      icloud(1, 'Alpha'),
      icloud(2, 'Beta', { forwardedEventId: 9 }),
      icloud(4, 'Delta'),
    ]);
    page.startSync();
    await page.endSync();

    expect(screen.getByText('1 Termine ausgewählt')).toBeInTheDocument();
  });

  it('Kalenderansicht, Monat und Schalter bleiben, das Overlay wird neu geladen', async () => {
    const page = mount();
    await screen.findByText('Alpha');
    await page.user.click(screen.getByRole('button', { name: 'Kalender' }));
    await page.user.click(screen.getByRole('button', { name: 'Blocker' }));
    await page.user.click(screen.getByRole('button', { name: 'Vor' }));
    expect(mockListEvents).toHaveBeenCalledTimes(1);

    const next = format(addMonths(new Date(), 1), 'yyyy-MM');
    mockListEvents.mockResolvedValue([
      {
        ...mockEvent,
        title: 'Neu vom Sync',
        start_at: `${next}-15T18:00:00.000Z`,
        end_at: `${next}-15T20:00:00.000Z`,
      },
    ]);
    page.startSync();
    await page.endSync();

    expect(screen.getByTitle('BandCal: Neu vom Sync')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Blocker' })).toHaveAttribute(
      'aria-pressed',
      'false',
    );
    expect(mockListEvents).toHaveBeenCalledTimes(2);
  });

  it('entfällt die fokussierte Zeile, geht der Fokus an den festen Platz', async () => {
    const page = mount();
    await screen.findByText('Alpha');
    row('Beta').focus();

    mockListIcloud.mockResolvedValue([icloud(1, 'Alpha')]);
    page.startSync();
    await page.endSync();

    expect(fallback.current).toHaveFocus();
  });

  it('ein gescheitertes Neuladen lässt Liste, Änderungshinweis und Auswahl stehen', async () => {
    mockChanges.mockResolvedValue([
      { icloudEventId: 1, bandcalEventId: 5, changeType: 'modified', changedFields: [] },
    ]);
    const page = mount();
    await screen.findByText('Änderung erkannt');

    mockChanges.mockRejectedValue('kaputt');
    page.startSync();
    await page.endSync();
    expect(screen.getByText('Änderung erkannt')).toBeInTheDocument();

    mockListIcloud.mockRejectedValue('kaputt');
    page.startSync();
    await page.endSync();
    expect(screen.getByText('Alpha')).toBeInTheDocument();
    expect(screen.getByText('Änderung erkannt')).toBeInTheDocument();
  });

  it('eine vom Sync überholte erste Antwort wird verworfen, das Skelett endet', async () => {
    let first!: (list: ICloudEvent[]) => void;
    mockListIcloud.mockReturnValueOnce(new Promise((r) => (first = r)));
    sync.on = true;
    const page = mount();
    await waitFor(() => expect(mockListIcloud).toHaveBeenCalledTimes(1));

    await page.endSync();
    expect(screen.getByText('Alpha')).toBeInTheDocument();
    await act(async () => {
      first([icloud(9, 'Veraltet')]);
      await Promise.resolve();
    });

    expect(screen.queryByText('Veraltet')).not.toBeInTheDocument();
    expect(page.container.querySelector('.animate-pulse')).toBeNull();
  });
});
