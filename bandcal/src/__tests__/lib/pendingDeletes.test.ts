import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { renderHook, act } from '@testing-library/react';
import {
  UNDO_MS,
  scheduleEventDelete,
  undoEventDelete,
  flushPendingDeletes,
  isEventHidden,
  useEventHidden,
  useEventIdHidden,
  resetPendingDeletesForTests,
} from '@/lib/pendingDeletes';
import { beginBackendWork, resetSyncActivityForTests } from '@/lib/syncActivity';

const { mockDeleteEvent, mockShowApiError, mockToast } = vi.hoisted(() => ({
  mockDeleteEvent: vi.fn(),
  mockShowApiError: vi.fn(),
  mockToast: Object.assign(vi.fn(), {
    dismiss: vi.fn(),
    success: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
  }),
}));

vi.mock('sonner', () => ({ toast: mockToast }));
vi.mock('@/lib/errors', () => ({ showApiError: mockShowApiError }));
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      deleteEvent: (id: number) => mockDeleteEvent(id) as Promise<void>,
    },
  };
});

const EVENT = { id: 1, uid: 'uid-1', title: 'Sommerfest' };
const OTHER = { id: 2, uid: 'uid-2', title: 'Bandprobe' };

interface ToastOptions {
  id: string;
  duration: number;
  description: string;
  className: string;
  action: { label: string; onClick: () => void };
}

function undoToastOptions(): ToastOptions {
  return mockToast.mock.calls[0][1] as ToastOptions;
}

function deferred() {
  let resolve!: () => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<void>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe('pendingDeletes', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.clearAllMocks();
    mockDeleteEvent.mockReset();
    mockDeleteEvent.mockResolvedValue(undefined);
    resetPendingDeletesForTests();
    resetSyncActivityForTests({ idle: true });
  });

  afterEach(() => {
    resetPendingDeletesForTests();
    vi.useRealTimers();
  });

  it('löscht nach 9,9 s noch nicht und nach 10 s genau einmal', async () => {
    expect(UNDO_MS).toBe(10_000);
    expect(await scheduleEventDelete(EVENT)).toBe(true);
    expect(isEventHidden(EVENT)).toBe(true);

    await vi.advanceTimersByTimeAsync(9_900);
    expect(mockDeleteEvent).not.toHaveBeenCalled();

    await vi.advanceTimersByTimeAsync(100);
    expect(mockDeleteEvent.mock.calls).toEqual([[EVENT.id]]);
    expect(mockToast.dismiss).toHaveBeenCalledWith('undo-event-1');

    await vi.advanceTimersByTimeAsync(60_000);
    expect(mockDeleteEvent).toHaveBeenCalledTimes(1);
  });

  it('führt für zwei Termine getrennte Fristen', async () => {
    await scheduleEventDelete(EVENT);
    await vi.advanceTimersByTimeAsync(4_000);
    await scheduleEventDelete(OTHER);

    await vi.advanceTimersByTimeAsync(6_000);
    expect(mockDeleteEvent.mock.calls).toEqual([[EVENT.id]]);

    await vi.advanceTimersByTimeAsync(4_000);
    expect(mockDeleteEvent.mock.calls).toEqual([[EVENT.id], [OTHER.id]]);
  });

  it('startet für denselben Termin keine zweite Frist', async () => {
    expect(await scheduleEventDelete(EVENT)).toBe(true);
    expect(await scheduleEventDelete(EVENT)).toBe(true);
    await vi.advanceTimersByTimeAsync(UNDO_MS);

    expect(mockDeleteEvent).toHaveBeenCalledTimes(1);
    expect(mockToast).toHaveBeenCalledTimes(1);
  });

  it('zeigt den Toast mit Rückgängig-Aktion, die ohne Backend-Aufruf zurückholt', async () => {
    await scheduleEventDelete(EVENT);

    expect(mockToast.mock.calls[0][0]).toBe('Termin gelöscht');
    const options = undoToastOptions();
    expect(options.id).toBe('undo-event-1');
    expect(options.duration).toBe(Infinity);
    expect(options.className).toBe('pointer-events-auto');
    expect(options.description).toContain('Sommerfest');
    expect(options.description).toContain('Mit Alt+T erreichst du die Meldung per Tastatur.');
    expect(options.action.label).toBe('Rückgängig');

    options.action.onClick();
    await vi.advanceTimersByTimeAsync(UNDO_MS);
    expect(isEventHidden(EVENT)).toBe(false);
    expect(mockDeleteEvent).not.toHaveBeenCalled();
    expect(mockToast.info).not.toHaveBeenCalled();
  });

  it('meldet eine zu späte Rückgängig-Aktion', async () => {
    mockDeleteEvent.mockReturnValue(deferred().promise);
    await scheduleEventDelete(EVENT);
    const options = undoToastOptions();
    await vi.advanceTimersByTimeAsync(UNDO_MS);

    options.action.onClick();
    expect(mockToast.info).toHaveBeenCalledWith('Der Termin wird bereits gelöscht.');
    expect(isEventHidden(EVENT)).toBe(true);
  });

  it('undoEventDelete liefert vor Ablauf true, danach false', async () => {
    await scheduleEventDelete(EVENT);
    expect(undoEventDelete(EVENT.id)).toBe(true);
    expect(isEventHidden(EVENT)).toBe(false);
    expect(mockToast.dismiss).toHaveBeenCalledWith('undo-event-1');
    await vi.advanceTimersByTimeAsync(UNDO_MS);
    expect(mockDeleteEvent).not.toHaveBeenCalled();

    const running = deferred();
    mockDeleteEvent.mockReturnValue(running.promise);
    await scheduleEventDelete(EVENT);
    await vi.advanceTimersByTimeAsync(UNDO_MS);
    expect(undoEventDelete(EVENT.id)).toBe(false);
    running.resolve();
    await vi.advanceTimersByTimeAsync(0);
    expect(undoEventDelete(EVENT.id)).toBe(false);
    expect(isEventHidden(EVENT)).toBe(true);
  });

  it('liefert bei beschäftigtem Backend false, ohne etwas einzutragen', async () => {
    const release = beginBackendWork();
    expect(await scheduleEventDelete(EVENT)).toBe(false);
    release();

    expect(isEventHidden(EVENT)).toBe(false);
    expect(mockToast).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(UNDO_MS);
    expect(mockDeleteEvent).not.toHaveBeenCalled();
  });

  it('flush führt ausstehende Löschungen sofort aus', async () => {
    await scheduleEventDelete(EVENT);
    await scheduleEventDelete(OTHER);

    await expect(flushPendingDeletes()).resolves.toEqual({ failed: 0 });
    expect(mockDeleteEvent.mock.calls).toEqual([[EVENT.id], [OTHER.id]]);

    await vi.advanceTimersByTimeAsync(UNDO_MS);
    expect(mockDeleteEvent).toHaveBeenCalledTimes(2);
  });

  it('flush wartet auf einen laufenden Aufruf und ruft nicht doppelt auf', async () => {
    const running = deferred();
    mockDeleteEvent.mockReturnValue(running.promise);
    await scheduleEventDelete(EVENT);
    await vi.advanceTimersByTimeAsync(UNDO_MS);

    let done: { failed: number } | null = null;
    const flush = flushPendingDeletes().then((r) => {
      done = r;
    });
    await vi.advanceTimersByTimeAsync(0);
    expect(done).toBeNull();

    running.resolve();
    await flush;
    expect(done).toEqual({ failed: 0 });
    expect(mockDeleteEvent).toHaveBeenCalledTimes(1);
  });

  it('flush ohne Einträge löst keinen IPC-Aufruf aus', async () => {
    await expect(flushPendingDeletes()).resolves.toEqual({ failed: 0 });
    expect(mockDeleteEvent).not.toHaveBeenCalled();
  });

  it('macht den Termin nach Ablehnung wieder sichtbar und zählt den Fehlschlag', async () => {
    mockDeleteEvent.mockRejectedValueOnce('Einladung wurde schon gesendet');
    await scheduleEventDelete(EVENT);

    await expect(flushPendingDeletes()).resolves.toEqual({ failed: 1 });
    expect(isEventHidden(EVENT)).toBe(false);
    expect(mockShowApiError).toHaveBeenCalledWith(
      'Einladung wurde schon gesendet',
      'Termin konnte nicht gelöscht werden',
    );

    await expect(flushPendingDeletes()).resolves.toEqual({ failed: 0 });
    expect(mockDeleteEvent).toHaveBeenCalledTimes(1);
  });

  it('zählt auch die Ablehnung eines schon laufenden Aufrufs', async () => {
    const running = deferred();
    mockDeleteEvent.mockReturnValue(running.promise);
    await scheduleEventDelete(EVENT);
    await vi.advanceTimersByTimeAsync(UNDO_MS);

    const flush = flushPendingDeletes();
    running.reject('kaputt');
    await expect(flush).resolves.toEqual({ failed: 1 });
    expect(isEventHidden(EVENT)).toBe(false);
  });

  it('blendet nur bei gleicher id und gleicher uid aus und bleibt nach Erfolg dabei', async () => {
    await scheduleEventDelete(EVENT);
    expect(isEventHidden({ id: EVENT.id, uid: 'andere' })).toBe(false);
    expect(isEventHidden({ id: 99, uid: EVENT.uid })).toBe(false);

    await flushPendingDeletes();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(isEventHidden(EVENT)).toBe(true);
  });

  it('die Hooks liefern nach jeder Änderung eine neue Funktion', async () => {
    const { result } = renderHook(() => ({
      hidden: useEventHidden(),
      idHidden: useEventIdHidden(),
    }));
    const before = result.current;
    expect(before.hidden(EVENT)).toBe(false);

    await act(async () => {
      await scheduleEventDelete(EVENT);
    });

    expect(result.current.hidden).not.toBe(before.hidden);
    expect(result.current.idHidden).not.toBe(before.idHidden);
    expect(result.current.hidden(EVENT)).toBe(true);
    expect(result.current.idHidden(EVENT.id)).toBe(true);
    expect(result.current.idHidden(OTHER.id)).toBe(false);

    act(() => {
      undoEventDelete(EVENT.id);
    });
    expect(result.current.hidden(EVENT)).toBe(false);
  });
});
