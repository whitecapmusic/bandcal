import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { format } from 'date-fns';
import { ImportTab } from '@/components/icloud/ImportTab';
import { mockEvent, mockSettings } from '@/__tests__/fixtures/fixtures';
import {
  flushPendingDeletes,
  resetPendingDeletesForTests,
  scheduleEventDelete,
  undoEventDelete,
} from '@/lib/pendingDeletes';
import { resetSyncActivityForTests } from '@/lib/syncActivity';
import type { BandEvent, ICloudEvent } from '@/lib/api';

// Ausgeblendete Termine (D-40) und ehrliche Zustände nach einem Ladefehler (D-22, D-23).
// Store, `showApiError` und `loadErrorId` sind echt, nur Backend und sonner sind ersetzt.

const sync = vi.hoisted(() => ({ on: false }));
const toastMock = vi.hoisted(() =>
  Object.assign(vi.fn(), {
    dismiss: vi.fn(),
    success: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    custom: vi.fn(),
  }),
);
const mockSettingsCall = vi.fn();
const mockListIcloud = vi.fn();
const mockChanges = vi.fn();
const mockListEvents = vi.fn();
const mockDeleteEvent = vi.fn();

vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing: sync.on, caldavSyncError: null }),
}));
vi.mock('sonner', () => ({ toast: toastMock }));
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getSettings: () => mockSettingsCall() as Promise<unknown>,
      listIcloudEvents: () => mockListIcloud() as Promise<unknown>,
      checkIcloudChanges: () => mockChanges() as Promise<unknown>,
      listEvents: () => mockListEvents() as Promise<unknown>,
      listBlockers: () => Promise.resolve([]),
      listMembers: () => Promise.resolve([]),
      getDbPath: () =>
        Promise.resolve({ path: 'C:/test/bandcal.sqlite', isNetwork: false, isCustom: false }),
      deleteEvent: (id: number) => mockDeleteEvent(id) as Promise<unknown>,
    },
  };
});

const day = `${format(new Date(), 'yyyy-MM')}-15`;
const connected = { ...mockSettings, caldav_connected: 1 };

function icloud(id: number, title: string, patch: Partial<ICloudEvent> = {}): ICloudEvent {
  return {
    id,
    uid: `uid-${id}`,
    etag: null,
    href: null,
    title,
    startAt: `${day}T18:00:00.000Z`,
    endAt: `${day}T20:00:00.000Z`,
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

function bandEvent(id: number, title: string): BandEvent {
  return {
    ...mockEvent,
    id,
    uid: `band-${id}`,
    title,
    start_at: `${day}T18:00:00.000Z`,
    end_at: `${day}T20:00:00.000Z`,
  };
}

// id 2 wie die unverknüpfte Quelle „Beta“: Gefiltert wird über die Verknüpfung, nicht die id.
const gig = bandEvent(2, 'Gig');
const other = bandEvent(3, 'Bleibt');

const linked = icloud(1, 'Alpha', { forwardedEventId: gig.id });
const sources = [linked, icloud(2, 'Beta'), icloud(3, 'Gamma'), icloud(4, 'Delta')];

const fallback = { current: null as HTMLButtonElement | null };

function tree(onForwardBatch: (events: ICloudEvent[]) => void) {
  return (
    <MemoryRouter>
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
        onForwardBatch={onForwardBatch}
        getFocusFallback={() => fallback.current}
      />
    </MemoryRouter>
  );
}

function mount() {
  const user = userEvent.setup();
  const onForwardBatch = vi.fn<(events: ICloudEvent[]) => void>();
  const { rerender } = render(tree(onForwardBatch));
  return {
    user,
    onForwardBatch,
    async syncReload() {
      sync.on = true;
      rerender(tree(onForwardBatch));
      sync.on = false;
      rerender(tree(onForwardBatch));
      const since = Date.now();
      await waitFor(() => expect(Date.now() - since).toBeGreaterThan(150));
    },
  };
}

async function hide(event: BandEvent) {
  await act(async () => {
    expect(await scheduleEventDelete(event)).toBe(true);
  });
}

function undo(event: BandEvent) {
  act(() => {
    expect(undoEventDelete(event.id)).toBe(true);
  });
}

const toastIds = () =>
  [...toastMock.error.mock.calls, ...toastMock.custom.mock.calls].map(
    (call) => (call[1] as { id?: string }).id,
  );

const LOAD_ERROR = 'iCloud-Termine konnten nicht geladen werden.';
const EMPTY = /Keine Termine im verbundenen Kalender/;

beforeEach(() => {
  vi.clearAllMocks();
  resetPendingDeletesForTests();
  resetSyncActivityForTests({ idle: true });
  sync.on = false;
  mockSettingsCall.mockResolvedValue(connected);
  mockListIcloud.mockResolvedValue(sources);
  mockChanges.mockResolvedValue([]);
  mockListEvents.mockResolvedValue([gig, other]);
  mockDeleteEvent.mockResolvedValue(undefined);
});

afterEach(() => {
  resetPendingDeletesForTests();
});

describe('iCloud-Import: ausgeblendete Termine', () => {
  it('die verknüpfte Quelle fehlt in der Liste und kommt mit „Rückgängig“ zurück', async () => {
    const page = mount();
    await screen.findByText('Alpha');

    await hide(gig);
    expect(screen.queryByText('Alpha')).not.toBeInTheDocument();
    expect(screen.queryByText('Weitergeleitet')).not.toBeInTheDocument();
    // Unverknüpfte Quellen bleiben, auch die mit derselben id wie der Termin.
    for (const title of ['Beta', 'Gamma', 'Delta']) {
      expect(screen.getByText(title)).toBeInTheDocument();
    }

    await page.user.click(screen.getByRole('button', { name: 'Alle auswählen' }));
    expect(screen.getByText('3 Termine ausgewählt')).toBeInTheDocument();
    await page.user.click(screen.getAllByRole('button', { name: 'Weiterleiten' })[0]);
    expect(page.onForwardBatch.mock.calls[0][0].map((e) => e.title)).toEqual([
      'Beta',
      'Gamma',
      'Delta',
    ]);

    undo(gig);
    expect(screen.getByText('Alpha')).toBeInTheDocument();
    expect(screen.getByText('Weitergeleitet')).toBeInTheDocument();
  });

  it('im Importkalender fehlen Quelle und BandCal-Termin, die Zähler stimmen', async () => {
    const page = mount();
    await screen.findByText('Alpha');
    await page.user.click(screen.getByRole('button', { name: 'Kalender' }));
    await screen.findByTitle('BandCal: Gig');
    expect(screen.getByText('+1 weitere')).toBeInTheDocument();

    await hide(gig);
    expect(screen.queryByTitle('BandCal: Gig')).not.toBeInTheDocument();
    expect(screen.getByTitle('BandCal: Bleibt')).toBeInTheDocument();
    expect(screen.queryByText('Alpha')).not.toBeInTheDocument();
    expect(screen.getByText('Delta')).toBeInTheDocument();
    expect(screen.queryByText('+1 weitere')).not.toBeInTheDocument();

    undo(gig);
    expect(screen.getByTitle('BandCal: Gig')).toBeInTheDocument();
    expect(screen.getByText('Alpha')).toBeInTheDocument();
    expect(screen.getByText('+1 weitere')).toBeInTheDocument();
  });

  it('die einzige Quelle ausgeblendet: Leertext, danach wieder da', async () => {
    mockListIcloud.mockResolvedValue([linked]);
    mount();
    await screen.findByText('Alpha');

    await hide(gig);
    expect(screen.getByText(EMPTY)).toBeInTheDocument();

    undo(gig);
    expect(screen.getByText('Alpha')).toBeInTheDocument();
  });
});

describe('iCloud-Import: Ladefehler', () => {
  it('verbunden und leer geladen, stilles Neuladen scheitert: Ladefehler statt Leertext', async () => {
    mockListIcloud.mockResolvedValue([]);
    const page = mount();
    await screen.findByText(EMPTY);

    mockListIcloud.mockRejectedValue('kaputt');
    await page.syncReload();

    expect(screen.getByText(LOAD_ERROR)).toBeInTheDocument();
    expect(screen.queryByText(EMPTY)).not.toBeInTheDocument();
  });

  it('nicht verbunden, stilles Neuladen scheitert: der Hinweis bleibt', async () => {
    mockSettingsCall.mockResolvedValue(mockSettings);
    const page = mount();
    await screen.findByText('Kein Kalender verbunden');

    mockSettingsCall.mockRejectedValue('kaputt');
    await page.syncReload();

    expect(toastMock.error).toHaveBeenCalledTimes(1);
    expect(screen.getByText('Kein Kalender verbunden')).toBeInTheDocument();
    expect(screen.queryByText(LOAD_ERROR)).not.toBeInTheDocument();
  });

  it('einzige Quelle ausgeblendet, Neuladen scheitert: Ladefehler, „Rückgängig“ zeigt sie', async () => {
    mockListIcloud.mockResolvedValue([linked]);
    const page = mount();
    await screen.findByText('Alpha');
    await hide(gig);

    mockListIcloud.mockRejectedValue('kaputt');
    await page.syncReload();
    expect(screen.getByText(LOAD_ERROR)).toBeInTheDocument();
    expect(screen.queryByText(EMPTY)).not.toBeInTheDocument();

    undo(gig);
    expect(screen.getByText('Alpha')).toBeInTheDocument();
    expect(screen.queryByText(LOAD_ERROR)).not.toBeInTheDocument();
  });

  it('Löschen scheitert, Quelle erscheint wieder', async () => {
    mockListIcloud.mockResolvedValue([linked]);
    const page = mount();
    await screen.findByText('Alpha');
    await hide(gig);
    mockListIcloud.mockRejectedValue('kaputt');
    await page.syncReload();
    expect(screen.getByText(LOAD_ERROR)).toBeInTheDocument();

    mockDeleteEvent.mockRejectedValue('abgelehnt');
    await act(async () => {
      expect(await flushPendingDeletes()).toEqual({ failed: 1, unreadable: 0 });
    });

    expect(screen.getByText('Alpha')).toBeInTheDocument();
    expect(screen.queryByText(LOAD_ERROR)).not.toBeInTheDocument();
  });

  it('nach gelungenem Laden ist das Scheitern vergessen', async () => {
    mockListIcloud.mockResolvedValue([linked]);
    const page = mount();
    await screen.findByText('Alpha');
    mockListIcloud.mockRejectedValue('kaputt');
    await page.syncReload();
    expect(screen.getByText('Alpha')).toBeInTheDocument();

    mockListIcloud.mockResolvedValue([linked]);
    await page.syncReload();
    await hide(gig);

    expect(screen.getByText(EMPTY)).toBeInTheDocument();
    expect(screen.queryByText(LOAD_ERROR)).not.toBeInTheDocument();
  });

  it.each([
    ['gleiche Fehler von Liste und Überblick: eine id', 'kaputt', 'kaputt', 1],
    ['verschiedene Fehler von Liste und Überblick: zwei ids', 'kaputt', 'anders', 2],
  ])('%s', async (_name, listError, overlayError, ids) => {
    const page = mount();
    await screen.findByText('Alpha');
    await page.user.click(screen.getByRole('button', { name: 'Kalender' }));
    await screen.findByTitle('BandCal: Gig');

    mockListIcloud.mockRejectedValue(listError);
    mockListEvents.mockRejectedValue(overlayError);
    await page.syncReload();

    expect(toastIds()).toHaveLength(2);
    expect(toastIds()).not.toContain(undefined);
    expect(new Set(toastIds()).size).toBe(ids);
  });

  it('die Änderungsprüfung meldet unter derselben id', async () => {
    mockChanges.mockRejectedValue('kaputt');
    mount();
    await screen.findByText('Alpha');

    expect(toastIds()).toEqual(['load:kaputt']);
  });
});
