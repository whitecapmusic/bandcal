/**
 * UX-13 Naht-Test: echter SyncProvider, echter useEventForm, echter Store für
 * ausstehende Löschungen. Gemockt wird nur invoke().
 */
import { describe, it, expect, vi, beforeEach } from 'vitest';
import React from 'react';
import { render, renderHook, screen, act, waitFor } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { SyncProvider, useSyncState } from '@/hooks/useSyncState';
import { useEventForm, type UseEventFormParams } from '@/hooks/useEventForm';
import { useEventsPage } from '@/hooks/useEventsPage';
import { SettingsProvider } from '@/hooks/useSettings';
import { EventModalDialogs } from '@/components/events/EventModalDialogs';
import { isEventHidden, resetPendingDeletesForTests } from '@/lib/pendingDeletes';
import { beginBackendWork, resetSyncActivityForTests } from '@/lib/syncActivity';
import { mockEvent, mockSettings } from '@/__tests__/fixtures/fixtures';
import type { EventSendStatus, FullSyncResult, SyncResult } from '@/lib/api';

const LS_KEY = 'bandcal-last-sync-at';
const DB_PATH = 'C:\\Band\\bandcal.sqlite';
const DB_INFO = { path: DB_PATH, isNetwork: false, isCustom: false };

/** Merker eines früheren Laufs für `mockEvent`. */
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

const { ipc, mockToast } = vi.hoisted(() => ({
  ipc: {
    full_sync: vi.fn(),
    get_caldav_repush_pending: vi.fn(),
    sync_single_member_feed: vi.fn(),
    cancel_sync: vi.fn(),
    delete_event: vi.fn(),
    get_db_path: vi.fn(),
    get_event_send_status: vi.fn(),
    get_event_members: vi.fn(),
    update_event_status: vi.fn(),
    get_settings: vi.fn(),
    list_events: vi.fn(),
    list_members: vi.fn(),
    list_blockers: vi.fn(),
    check_conflicts: vi.fn(),
    get_event_members_batch: vi.fn(),
    get_conflicts_for_events: vi.fn(),
    get_send_statuses_batch: vi.fn(),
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

const NEVER_INVITED: EventSendStatus = {
  last_sent_at: null,
  has_pending_update: false,
  recipients: [],
  method: null,
  has_sent_request: false,
  has_current_recipient: false,
  has_pending_member: false,
};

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

function deferred<T>() {
  let resolve!: (v: T) => void;
  const promise = new Promise<T>((res) => {
    resolve = res;
  });
  return { promise, resolve };
}

const EVENT_IDS: number[] = [];
const FORM_PARAMS: UseEventFormParams = {
  open: true,
  onOpenChange: vi.fn(),
  onSaved: vi.fn(),
  event: mockEvent,
  eventMemberIds: EVENT_IDS,
  initialDate: undefined,
  prefill: null,
};

async function renderSeam({ autoSyncReturns = true } = {}) {
  const utils = renderHook(() => ({ sync: useSyncState(), form: useEventForm(FORM_PARAMS) }), {
    wrapper: SyncProvider,
  });
  await waitFor(() => expect(ipc.full_sync).toHaveBeenCalledTimes(1));
  if (autoSyncReturns) {
    await waitFor(() => expect(utils.result.current.sync.isSyncing).toBe(false));
  }
  await waitFor(() => expect(utils.result.current.form.deleteIsCancelAndDelete).toBe(false));
  return utils;
}

type Seam = Awaited<ReturnType<typeof renderSeam>>;

async function deleteEventInDialog({ result }: Seam) {
  await act(async () => {
    await result.current.form.handleDelete();
  });
}

/** Toasts „Termin gelöscht“ mit „Rückgängig“ (der einzige direkte toast()-Aufruf). */
const undoToasts = () => mockToast.mock.calls.length;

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
  ipc.get_event_send_status.mockResolvedValue(NEVER_INVITED);
  ipc.get_event_members.mockResolvedValue([]);
  ipc.update_event_status.mockResolvedValue(undefined);
  ipc.get_settings.mockResolvedValue(mockSettings);
  ipc.list_events.mockResolvedValue([mockEvent]);
  ipc.list_members.mockResolvedValue([]);
  ipc.list_blockers.mockResolvedValue([]);
  ipc.check_conflicts.mockResolvedValue([]);
  ipc.get_event_members_batch.mockResolvedValue({});
  ipc.get_conflicts_for_events.mockResolvedValue([]);
  ipc.get_send_statuses_batch.mockResolvedValue({});
});

describe('Rückgängig beim Löschen: Naht zwischen Dialog und Sync', () => {
  it('blendet aus, ohne zu löschen, und löscht vor dem nächsten full_sync', async () => {
    const seam = await renderSeam();
    await deleteEventInDialog(seam);

    expect(ipc.delete_event).not.toHaveBeenCalled();
    expect(isEventHidden(mockEvent)).toBe(true);
    expect(undoToasts()).toBe(1);
    expect(FORM_PARAMS.onSaved).toHaveBeenCalledTimes(1);

    await act(async () => {
      await seam.result.current.sync.triggerFullSync(true);
    });

    expect(ipc.delete_event).toHaveBeenCalledTimes(1);
    expect(ipc.full_sync).toHaveBeenCalledTimes(2);
    expect(ipc.delete_event.mock.invocationCallOrder[0]).toBeLessThan(
      ipc.full_sync.mock.invocationCallOrder[1],
    );
  });

  it('löscht vor sync_single_member_feed', async () => {
    const seam = await renderSeam();
    await deleteEventInDialog(seam);
    expect(ipc.delete_event).not.toHaveBeenCalled();

    await act(async () => {
      await seam.result.current.sync.triggerMemberSync(7);
    });

    expect(ipc.delete_event).toHaveBeenCalledTimes(1);
    expect(ipc.sync_single_member_feed).toHaveBeenCalledTimes(1);
    expect(ipc.delete_event.mock.invocationCallOrder[0]).toBeLessThan(
      ipc.sync_single_member_feed.mock.invocationCallOrder[0],
    );
  });

  it('wartet mit full_sync, bis delete_event geantwortet hat', async () => {
    const seam = await renderSeam();
    await deleteEventInDialog(seam);
    const running = deferred<void>();
    ipc.delete_event.mockReturnValueOnce(running.promise);

    let sync!: Promise<void>;
    act(() => {
      sync = seam.result.current.sync.triggerFullSync(true);
    });
    await act(async () => {
      await Promise.resolve();
    });
    expect(ipc.delete_event).toHaveBeenCalledTimes(1);
    expect(ipc.full_sync).toHaveBeenCalledTimes(1);

    await act(async () => {
      running.resolve();
      await sync;
    });
    expect(ipc.full_sync).toHaveBeenCalledTimes(2);
  });

  it('löscht sofort, solange der Autostart-Sync noch hängt', async () => {
    ipc.full_sync.mockReturnValue(deferred<FullSyncResult>().promise);
    const seam = await renderSeam({ autoSyncReturns: false });

    await deleteEventInDialog(seam);

    expect(ipc.delete_event).toHaveBeenCalledTimes(1);
    expect(undoToasts()).toBe(0);
    expect(mockToast.success).toHaveBeenCalledWith('Termin gelöscht');
  });

  it('löscht sofort nach abgelehntem Autostart und verzögert nach einem Voll-Sync wieder', async () => {
    ipc.full_sync.mockRejectedValueOnce('Es läuft bereits ein Sync — bitte warten oder abbrechen');
    const seam = await renderSeam();

    await deleteEventInDialog(seam);
    expect(ipc.delete_event).toHaveBeenCalledTimes(1);
    expect(undoToasts()).toBe(0);

    await act(async () => {
      await seam.result.current.sync.triggerFullSync(false);
    });
    await deleteEventInDialog(seam);

    expect(ipc.delete_event).toHaveBeenCalledTimes(1);
    expect(undoToasts()).toBe(1);
  });

  it('löscht sofort, wenn während der Versandstand-Abfrage ein Sync startet', async () => {
    const seam = await renderSeam();
    const status = deferred<EventSendStatus>();
    ipc.get_event_send_status.mockReturnValueOnce(status.promise);
    const syncRun = deferred<FullSyncResult>();
    ipc.full_sync.mockReturnValueOnce(syncRun.promise);

    let deletion!: Promise<void>;
    act(() => {
      deletion = seam.result.current.form.handleDelete();
    });
    let sync!: Promise<void>;
    act(() => {
      sync = seam.result.current.sync.triggerFullSync(false);
    });
    await act(async () => {
      status.resolve(NEVER_INVITED);
      await deletion;
    });

    expect(ipc.delete_event).toHaveBeenCalledTimes(1);
    expect(undoToasts()).toBe(0);

    await act(async () => {
      syncRun.resolve(FULL_SYNC_OK);
      await sync;
    });
  });
});

describe('Rückgängig beim Löschen: abgelehnter Voll-Sync', () => {
  it('löscht sofort, wenn nach einem erfolgreichen Sync der nächste abgelehnt wird', async () => {
    const seam = await renderSeam();
    ipc.full_sync.mockRejectedValueOnce('Es läuft bereits ein Sync — bitte warten oder abbrechen');
    await act(async () => {
      await seam.result.current.sync.triggerFullSync(false);
    });

    await deleteEventInDialog(seam);

    expect(ipc.delete_event).toHaveBeenCalledTimes(1);
    expect(undoToasts()).toBe(0);
  });
});

describe('Rückgängig beim Löschen: „Abbrechen“ während des Wartens', () => {
  type Trigger = (seam: Seam) => Promise<void>;
  const paths: { name: string; command: 'full_sync' | 'sync_single_member_feed'; run: Trigger }[] =
    [
      {
        name: 'full_sync mit E-Mail-Versand',
        command: 'full_sync',
        run: (seam) => seam.result.current.sync.triggerFullSync(true),
      },
      {
        name: 'sync_single_member_feed',
        command: 'sync_single_member_feed',
        run: (seam) => seam.result.current.sync.triggerMemberSync(7),
      },
    ];

  it.each(paths)('verhindert $name, während delete_event hängt', async ({ command, run }) => {
    const seam = await renderSeam();
    await deleteEventInDialog(seam);
    const running = deferred<void>();
    ipc.delete_event.mockReturnValueOnce(running.promise);
    localStorage.setItem(LS_KEY, '2026-01-01T00:00:00.000Z');
    const callsBefore = ipc[command].mock.calls.length;

    let sync!: Promise<void>;
    act(() => {
      sync = run(seam);
    });
    act(() => seam.result.current.sync.cancel());
    await act(async () => {
      running.resolve();
      await sync;
    });

    expect(ipc.cancel_sync).toHaveBeenCalledTimes(1);
    expect(ipc.delete_event).toHaveBeenCalledTimes(1);
    expect(ipc[command]).toHaveBeenCalledTimes(callsBefore);
    expect(lastSyncToast()).toEqual(['info', 'Sync abgebrochen']);
    expect(seam.result.current.sync.isSyncing).toBe(false);
    expect(localStorage.getItem(LS_KEY)).toBe('2026-01-01T00:00:00.000Z');

    await act(async () => {
      await run(seam);
    });
    expect(ipc[command]).toHaveBeenCalledTimes(callsBefore + 1);
  });

  it('behält „Abbrechen“, auch wenn währenddessen ein zweiter Sync ausgelöst wird', async () => {
    const seam = await renderSeam();
    await deleteEventInDialog(seam);
    const running = deferred<void>();
    ipc.delete_event.mockReturnValueOnce(running.promise);

    let sync!: Promise<void>;
    act(() => {
      sync = seam.result.current.sync.triggerFullSync(true);
    });
    act(() => seam.result.current.sync.cancel());
    await act(async () => {
      await seam.result.current.sync.triggerFullSync(true);
      running.resolve();
      await sync;
    });

    expect(ipc.full_sync).toHaveBeenCalledTimes(1);
  });

  it('verhindert full_sync, während get_caldav_repush_pending hängt', async () => {
    const seam = await renderSeam();
    const repush = deferred<boolean>();
    ipc.get_caldav_repush_pending.mockReturnValueOnce(repush.promise);

    let sync!: Promise<void>;
    act(() => {
      sync = seam.result.current.sync.triggerFullSync(true);
    });
    await waitFor(() => expect(ipc.get_caldav_repush_pending).toHaveBeenCalledTimes(2));
    act(() => seam.result.current.sync.cancel());
    await act(async () => {
      repush.resolve(false);
      await sync;
    });

    expect(ipc.full_sync).toHaveBeenCalledTimes(1);
    expect(lastSyncToast()).toEqual(['info', 'Sync abgebrochen']);
    expect(seam.result.current.sync.isSyncing).toBe(false);

    await act(async () => {
      await seam.result.current.sync.triggerFullSync(true);
    });
    expect(ipc.full_sync).toHaveBeenCalledTimes(2);
  });
});

describe('Merker eines früheren Laufs: Naht zum Autostart', () => {
  it('löscht vor full_sync, auch wenn get_db_path verspätet antwortet', async () => {
    seedMarker();
    const path = deferred<typeof DB_INFO>();
    ipc.get_db_path.mockReturnValueOnce(path.promise);
    renderHook(() => useSyncState(), { wrapper: SyncProvider });
    await act(async () => {
      await Promise.resolve();
    });
    expect(ipc.full_sync).not.toHaveBeenCalled();

    await act(async () => {
      path.resolve(DB_INFO);
      await Promise.resolve();
    });
    await waitFor(() => expect(ipc.full_sync).toHaveBeenCalledTimes(1));
    expect(ipc.delete_event).toHaveBeenCalledTimes(1);
    expect(ipc.delete_event.mock.invocationCallOrder[0]).toBeLessThan(
      ipc.full_sync.mock.invocationCallOrder[0],
    );
  });

  it('„Abbrechen“ während des Wartens auf den Pfad verhindert full_sync', async () => {
    seedMarker();
    const path = deferred<typeof DB_INFO>();
    ipc.get_db_path.mockReturnValueOnce(path.promise);
    const { result } = renderHook(() => useSyncState(), { wrapper: SyncProvider });
    await waitFor(() => expect(ipc.get_db_path).toHaveBeenCalledTimes(1));

    act(() => result.current.cancel());
    await act(async () => {
      path.resolve(DB_INFO);
      await Promise.resolve();
    });
    await waitFor(() => expect(result.current.isSyncing).toBe(false));

    expect(ipc.full_sync).not.toHaveBeenCalled();
    expect(ipc.delete_event).toHaveBeenCalledTimes(1);
    expect(lastSyncToast()).toEqual(['info', 'Sync abgebrochen']);
  });
});

describe('Rückgängig beim Löschen: Terminseite', () => {
  function wrapper({ children }: { children: React.ReactNode }) {
    return (
      <MemoryRouter>
        <SettingsProvider>
          <SyncProvider>{children}</SyncProvider>
        </SettingsProvider>
      </MemoryRouter>
    );
  }

  it('blendet den Termin in Liste und Popup aus, auch nach erneutem Laden', async () => {
    const { result } = renderHook(
      () => ({ page: useEventsPage({ defaultView: 'calendar' }), form: useEventForm(FORM_PARAMS) }),
      { wrapper },
    );
    await waitFor(() => expect(result.current.page.filteredEvents).toEqual([mockEvent]));
    await waitFor(() => expect(result.current.form.deleteIsCancelAndDelete).toBe(false));
    await waitFor(() => expect(ipc.full_sync).toHaveBeenCalledTimes(1));
    await act(async () => {
      await Promise.resolve();
    });
    act(() => result.current.page.handleCalendarEventClick(mockEvent, document.body));
    expect(result.current.page.popupEvent).toEqual(mockEvent);

    await act(async () => {
      await result.current.form.handleDelete();
    });
    expect(ipc.delete_event).not.toHaveBeenCalled();
    expect(result.current.page.filteredEvents).toEqual([]);
    expect(result.current.page.popupEvent).toBeNull();

    await act(async () => {
      await result.current.page.loadEvents();
    });
    expect(result.current.page.filteredEvents).toEqual([]);

    await act(async () => {
      await result.current.page.handleStatusChange(mockEvent.id, 'CANCELLED');
    });
    expect(result.current.page.cancelDialogEvent).toBeNull();
  });
});

describe('Rückgängig beim Löschen: Text der Löschrückfrage', () => {
  const UNDOABLE = 'Der Termin wird gelöscht. Du kannst das 10 Sekunden lang rückgängig machen.';
  const FINAL =
    'Der Termin wird dauerhaft gelöscht. Diese Aktion kann nicht rückgängig gemacht werden.';
  const CANCEL = /Allen Teilnehmern wird eine Absage-E-Mail/;

  function renderConfirm(hasBeenSent: boolean) {
    render(
      <EventModalDialogs
        isEdit={false}
        deleteConfirmOpen
        onDeleteConfirmOpenChange={vi.fn()}
        onDelete={vi.fn()}
        hasBeenSent={hasBeenSent}
        sendDialogOpen={false}
        onSendDialogOpenChange={vi.fn()}
        onSent={vi.fn()}
        cancelDialogOpen={false}
        onCancelDialogOpenChange={vi.fn()}
        onCancelled={vi.fn()}
      />,
    );
  }

  it('nennt die Frist, wenn nie eingeladen und nichts läuft', () => {
    resetSyncActivityForTests({ idle: true });
    renderConfirm(false);
    expect(screen.getByRole('alertdialog')).toHaveAccessibleDescription(UNDOABLE);
  });

  it('nennt die Endgültigkeit, solange das Backend beschäftigt ist', () => {
    renderConfirm(false);
    expect(screen.getByRole('alertdialog')).toHaveAccessibleDescription(FINAL);
  });

  it.each([true, false])('bleibt bei eingeladenen Terminen beim Absage-Text (idle %s)', (idle) => {
    resetSyncActivityForTests({ idle });
    renderConfirm(true);
    expect(screen.getByRole('alertdialog')).toHaveAccessibleDescription(CANCEL);
  });

  it('wechselt den Text bei offener Rückfrage mit dem Zustand', () => {
    resetSyncActivityForTests({ idle: true });
    renderConfirm(false);

    let release!: () => void;
    act(() => {
      release = beginBackendWork();
    });
    expect(screen.getByRole('alertdialog')).toHaveAccessibleDescription(FINAL);

    act(() => release());
    expect(screen.getByRole('alertdialog')).toHaveAccessibleDescription(UNDOABLE);
  });
});
