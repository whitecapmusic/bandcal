/**
 * D-36 Naht-Test: Was tut der Sync, wenn eine ausstehende Löschung scheitert?
 * Echter SyncProvider und echter Store, gemockt wird nur invoke().
 */
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { renderHook, act, waitFor } from '@testing-library/react';
import { SyncProvider, useSyncState } from '@/hooks/useSyncState';
import { resetPendingDeletesForTests, scheduleEventDelete } from '@/lib/pendingDeletes';
import { resetSyncActivityForTests } from '@/lib/syncActivity';
import { mockEvent } from '@/__tests__/fixtures/fixtures';
import type { FullSyncResult, SyncResult } from '@/lib/api';

const DB_PATH = 'C:\\Band\\bandcal.sqlite';
const DB_INFO = { path: DB_PATH, isNetwork: false, isCustom: false };
const NOT_SENT =
  'Nicht synchronisiert: Ein gelöschter Termin konnte nicht entfernt werden. Es wurde keine E-Mail verschickt.';

const { ipc, mockToast } = vi.hoisted(() => ({
  ipc: {
    full_sync: vi.fn(),
    get_caldav_repush_pending: vi.fn(),
    sync_single_member_feed: vi.fn(),
    cancel_sync: vi.fn(),
    delete_event: vi.fn(),
    get_db_path: vi.fn(),
    list_events: vi.fn(),
  },
  mockToast: Object.assign(vi.fn(), {
    loading: vi.fn(),
    success: vi.fn(),
    warning: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    dismiss: vi.fn(),
    custom: vi.fn(),
  }),
}));

vi.mock('@tauri-apps/api/core', async (importOriginal) => {
  const original = await importOriginal<typeof import('@tauri-apps/api/core')>();
  return {
    ...original,
    invoke: (cmd: string, args?: unknown): Promise<unknown> => {
      const handler = (ipc as Record<string, ((a?: unknown) => unknown) | undefined>)[cmd];
      if (!handler) return Promise.reject(new Error(`unerwarteter invoke im Test: ${cmd}`));
      return handler(args) as Promise<unknown>;
    },
  };
});

vi.mock('sonner', () => ({ toast: mockToast }));

vi.mock('@tauri-apps/api/event', () => ({
  listen: () => Promise.resolve(() => {}),
}));

const FULL_SYNC_OK: FullSyncResult = {
  feedsSucceeded: 0,
  feedsFailed: [],
  feedsSkippedNoFeed: 0,
  feedWarnings: [],
  icloudSynced: 0,
  icloudDeleted: 0,
  eventsPushed: 0,
  blockersPushed: 0,
  eventsPushTotal: null,
  blockersPushTotal: null,
  blockersPulled: 0,
  icloudErrors: [],
  icloudSyncWarning: null,
  icloudWarnings: [],
  icloudAutoCancelled: [],
  icloudCancelSkipped: [],
  syncErrors: [],
  newEmailsSent: 0,
  updateEmailsSent: 0,
  cancelEmailsSent: 0,
  emailErrors: [],
  fatalError: null,
  cancelled: false,
  success: true,
};

const MEMBER_SYNC_OK: SyncResult = {
  succeeded: 1,
  failed: [],
  skippedNoFeed: 0,
  feedWarnings: [],
};

function seedMarker() {
  localStorage.setItem(
    'bandcal-pending-deletes',
    JSON.stringify([
      {
        dbPath: DB_PATH,
        id: mockEvent.id,
        uid: mockEvent.uid,
        title: mockEvent.title,
        sequence: mockEvent.sequence,
        updatedAt: mockEvent.updated_at,
      },
    ]),
  );
}

/** Rendert den Provider und wartet das Ende des Autostart-Syncs ab. */
async function renderSync() {
  const utils = renderHook(() => useSyncState(), { wrapper: SyncProvider });
  await waitFor(() => expect(ipc.full_sync).toHaveBeenCalledTimes(1));
  await waitFor(() => expect(utils.result.current.isSyncing).toBe(false));
  return utils;
}

/** Eine Löschung in der Frist, deren delete_event beim Flush abgelehnt wird. */
async function scheduleRejectedDelete() {
  await act(async () => {
    await expect(scheduleEventDelete(mockEvent)).resolves.toBe(true);
  });
  ipc.delete_event.mockRejectedValueOnce('nein');
}

function lastSyncToast(): unknown[] | undefined {
  const calls: { args: unknown[]; order: number }[] = [];
  for (const name of ['loading', 'success', 'warning', 'error', 'info'] as const) {
    mockToast[name].mock.calls.forEach((args: unknown[], i: number) => {
      if ((args[1] as { id?: string } | undefined)?.id !== 'sync') return;
      calls.push({ args: [name, args[0]], order: mockToast[name].mock.invocationCallOrder[i] });
    });
  }
  calls.sort((a, b) => a.order - b.order);
  return calls[calls.length - 1]?.args;
}

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.clear();
  for (const fn of Object.values(ipc)) fn.mockReset();
  resetPendingDeletesForTests();
  resetSyncActivityForTests();
  ipc.full_sync.mockResolvedValue(FULL_SYNC_OK);
  ipc.get_caldav_repush_pending.mockResolvedValue(false);
  ipc.sync_single_member_feed.mockResolvedValue(MEMBER_SYNC_OK);
  ipc.cancel_sync.mockResolvedValue(undefined);
  ipc.delete_event.mockResolvedValue(undefined);
  ipc.get_db_path.mockResolvedValue(DB_INFO);
  ipc.list_events.mockResolvedValue([mockEvent]);
});

describe('Gescheiterte Löschung: Sync mit E-Mail-Versand', () => {
  it('bricht ab, wenn delete_event ablehnt, und lässt den nächsten Versuch zu', async () => {
    const { result } = await renderSync();
    await scheduleRejectedDelete();

    await act(async () => {
      await result.current.triggerFullSync(true);
    });

    expect(ipc.full_sync).toHaveBeenCalledTimes(1);
    expect(lastSyncToast()).toEqual(['error', NOT_SENT]);
    expect(result.current.isSyncing).toBe(false);

    await act(async () => {
      await result.current.triggerFullSync(true);
    });
    expect(ipc.full_sync).toHaveBeenCalledTimes(2);
    expect(ipc.full_sync).toHaveBeenLastCalledWith({ notify: true });
  });

  it('bricht ab, solange sich ein Merker nicht prüfen lässt', async () => {
    seedMarker();
    ipc.get_db_path.mockRejectedValue('kaputt');
    const { result } = await renderSync();

    await act(async () => {
      await result.current.triggerFullSync(true);
    });

    expect(ipc.full_sync).toHaveBeenCalledTimes(1);
    expect(lastSyncToast()).toEqual(['error', NOT_SENT]);
    expect(result.current.isSyncing).toBe(false);

    ipc.get_db_path.mockResolvedValue(DB_INFO);
    await act(async () => {
      await result.current.triggerFullSync(true);
    });
    expect(ipc.delete_event).toHaveBeenCalledTimes(1);
    expect(ipc.full_sync).toHaveBeenCalledTimes(2);
  });

  it('meldet „Sync abgebrochen“, wenn währenddessen abgebrochen wurde', async () => {
    const { result } = await renderSync();
    await act(async () => {
      await scheduleEventDelete(mockEvent);
    });
    let reject!: (err: unknown) => void;
    ipc.delete_event.mockReturnValueOnce(
      new Promise((_resolve, rej) => {
        reject = rej;
      }),
    );

    let sync!: Promise<void>;
    act(() => {
      sync = result.current.triggerFullSync(true);
    });
    act(() => result.current.cancel());
    await act(async () => {
      reject('nein');
      await sync;
    });

    expect(ipc.full_sync).toHaveBeenCalledTimes(1);
    expect(lastSyncToast()).toEqual(['info', 'Sync abgebrochen']);
    expect(mockToast.error.mock.calls.map((c: unknown[]) => c[0])).toEqual([
      'Termin konnte nicht gelöscht werden: nein',
    ]);
  });
});

describe('Gescheiterte Löschung: Wege ohne Versand laufen weiter', () => {
  it('„Nur synchronisieren“', async () => {
    const { result } = await renderSync();
    await scheduleRejectedDelete();

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(ipc.delete_event).toHaveBeenCalledTimes(1);
    expect(ipc.full_sync).toHaveBeenCalledTimes(2);
  });

  it('Einzel-Feed-Sync', async () => {
    const { result } = await renderSync();
    await scheduleRejectedDelete();

    await act(async () => {
      await result.current.triggerMemberSync(7);
    });

    expect(ipc.delete_event).toHaveBeenCalledTimes(1);
    expect(ipc.sync_single_member_feed).toHaveBeenCalledTimes(1);
  });

  it.each([
    ['abgelehnter Löschung', () => ipc.delete_event.mockRejectedValue('nein')],
    ['nicht prüfbarem Merker', () => ipc.get_db_path.mockRejectedValue('kaputt')],
  ])('Autostart bei %s', async (_name, arrange) => {
    seedMarker();
    arrange();
    await renderSync();
    expect(ipc.full_sync).toHaveBeenCalledWith({ notify: false });
  });
});
