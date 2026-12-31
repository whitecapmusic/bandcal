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

const { mockDeleteEvent, mockGetDbPath, mockListEvents, mockShowApiError, mockToast } = vi.hoisted(
  () => ({
    mockDeleteEvent: vi.fn(),
    mockGetDbPath: vi.fn(),
    mockListEvents: vi.fn(),
    mockShowApiError: vi.fn(),
    mockToast: Object.assign(vi.fn(), {
      dismiss: vi.fn(),
      success: vi.fn(),
      error: vi.fn(),
      info: vi.fn(),
      warning: vi.fn(),
    }),
  }),
);

vi.mock('sonner', () => ({ toast: mockToast }));
vi.mock('@/lib/errors', () => ({ showApiError: mockShowApiError }));
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      deleteEvent: (id: number) => mockDeleteEvent(id) as Promise<void>,
      getDbPath: () => mockGetDbPath() as Promise<unknown>,
      listEvents: () => mockListEvents() as Promise<unknown>,
    },
  };
});

const EVENT = { id: 1, uid: 'uid-1', title: 'Sommerfest' };
const OTHER = { id: 2, uid: 'uid-2', title: 'Bandprobe' };

const LS_KEY = 'bandcal-pending-deletes';
const DB = 'C:\\Band\\bandcal.sqlite';
const STAMP = '2026-03-01T10:00:00.000Z';
const ROW = { ...EVENT, sequence: 3, updated_at: STAMP };
const OTHER_ROW = { ...OTHER, sequence: 0, updated_at: STAMP };
const MARK = { dbPath: DB, ...EVENT, sequence: 3, updatedAt: STAMP };

const dbInfo = (path: string) => ({ path, isNetwork: false, isCustom: false });

const seed = (value: unknown) => localStorage.setItem(LS_KEY, JSON.stringify(value));
const stored = (): unknown => JSON.parse(localStorage.getItem(LS_KEY) ?? '[]') as unknown;

/** Wie nach einem Neustart: Module neu, localStorage bleibt. */
async function restart() {
  vi.resetModules();
  const store = await import('@/lib/pendingDeletes');
  const activity = await import('@/lib/syncActivity');
  activity.resetSyncActivityForTests({ idle: true });
  return { store, activity };
}

function mockBackend() {
  mockDeleteEvent.mockReset();
  mockDeleteEvent.mockResolvedValue(undefined);
  mockGetDbPath.mockReset();
  mockGetDbPath.mockResolvedValue(dbInfo(DB));
  mockListEvents.mockReset();
  mockListEvents.mockResolvedValue([ROW, OTHER_ROW]);
}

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
    mockBackend();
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

    await expect(flushPendingDeletes()).resolves.toEqual({ failed: 0, unreadable: 0 });
    expect(mockDeleteEvent.mock.calls).toEqual([[EVENT.id], [OTHER.id]]);

    await vi.advanceTimersByTimeAsync(UNDO_MS);
    expect(mockDeleteEvent).toHaveBeenCalledTimes(2);
  });

  it('flush wartet auf einen laufenden Aufruf und ruft nicht doppelt auf', async () => {
    const running = deferred();
    mockDeleteEvent.mockReturnValue(running.promise);
    await scheduleEventDelete(EVENT);
    await vi.advanceTimersByTimeAsync(UNDO_MS);

    let done: { failed: number; unreadable: number } | null = null;
    const flush = flushPendingDeletes().then((r) => {
      done = r;
    });
    await vi.advanceTimersByTimeAsync(0);
    expect(done).toBeNull();

    running.resolve();
    await flush;
    expect(done).toEqual({ failed: 0, unreadable: 0 });
    expect(mockDeleteEvent).toHaveBeenCalledTimes(1);
  });

  it('flush ohne Einträge löst keinen IPC-Aufruf aus', async () => {
    await expect(flushPendingDeletes()).resolves.toEqual({ failed: 0, unreadable: 0 });
    expect(mockDeleteEvent).not.toHaveBeenCalled();
  });

  it('macht den Termin nach Ablehnung wieder sichtbar und zählt den Fehlschlag', async () => {
    mockDeleteEvent.mockRejectedValueOnce('Einladung wurde schon gesendet');
    await scheduleEventDelete(EVENT);

    await expect(flushPendingDeletes()).resolves.toEqual({ failed: 1, unreadable: 0 });
    expect(isEventHidden(EVENT)).toBe(false);
    expect(mockShowApiError).toHaveBeenCalledWith(
      'Einladung wurde schon gesendet',
      'Termin konnte nicht gelöscht werden',
    );

    await expect(flushPendingDeletes()).resolves.toEqual({ failed: 0, unreadable: 0 });
    expect(mockDeleteEvent).toHaveBeenCalledTimes(1);
  });

  it('zählt auch die Ablehnung eines schon laufenden Aufrufs', async () => {
    const running = deferred();
    mockDeleteEvent.mockReturnValue(running.promise);
    await scheduleEventDelete(EVENT);
    await vi.advanceTimersByTimeAsync(UNDO_MS);

    const flush = flushPendingDeletes();
    running.reject('kaputt');
    await expect(flush).resolves.toEqual({ failed: 1, unreadable: 0 });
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

describe('pendingDeletes: Merker schreiben', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.clearAllMocks();
    localStorage.clear();
    mockBackend();
    resetPendingDeletesForTests();
    resetSyncActivityForTests({ idle: true });
  });

  afterEach(() => {
    vi.restoreAllMocks();
    resetPendingDeletesForTests();
    vi.useRealTimers();
  });

  it('schreibt den Merker mit dem frischen Stand, bevor true zurückkommt', async () => {
    await expect(scheduleEventDelete(EVENT)).resolves.toBe(true);
    expect(stored()).toEqual([MARK]);
  });

  it('entfernt den Merker bei Rückgängig, und kein späterer Flush löscht', async () => {
    await scheduleEventDelete(EVENT);
    undoEventDelete(EVENT.id);
    expect(localStorage.getItem(LS_KEY)).toBeNull();
    await expect(flushPendingDeletes()).resolves.toEqual({ failed: 0, unreadable: 0 });
    expect(mockDeleteEvent).not.toHaveBeenCalled();
  });

  it('behält den Merker während des Löschens und entfernt ihn nach Erfolg', async () => {
    const running = deferred();
    mockDeleteEvent.mockReturnValue(running.promise);
    await scheduleEventDelete(EVENT);
    await vi.advanceTimersByTimeAsync(UNDO_MS);
    expect(stored()).toEqual([MARK]);
    running.resolve();
    await vi.advanceTimersByTimeAsync(0);
    expect(localStorage.getItem(LS_KEY)).toBeNull();
  });

  it('entfernt den Merker nach einer Ablehnung', async () => {
    mockDeleteEvent.mockRejectedValue('nein');
    await scheduleEventDelete(EVENT);
    await vi.advanceTimersByTimeAsync(UNDO_MS);
    expect(localStorage.getItem(LS_KEY)).toBeNull();
  });

  it.each([
    ['der Pfad nicht lesbar ist', () => mockGetDbPath.mockRejectedValue('kaputt')],
    ['der Pfad leer ist', () => mockGetDbPath.mockResolvedValue(dbInfo(''))],
    ['die Antwort zum Pfad fehlt', () => mockGetDbPath.mockResolvedValue(null)],
    ['die Terminliste nicht lesbar ist', () => mockListEvents.mockRejectedValue('kaputt')],
    ['die Zeile fehlt', () => mockListEvents.mockResolvedValue([OTHER_ROW])],
    [
      'die id einem anderen Termin gehört',
      () => mockListEvents.mockResolvedValue([{ ...ROW, uid: 'fremd' }]),
    ],
  ])('liefert false ohne Merker, wenn %s', async (_name, arrange) => {
    arrange();
    await expect(scheduleEventDelete(EVENT)).resolves.toBe(false);
    expect(localStorage.getItem(LS_KEY)).toBeNull();
    expect(isEventHidden(EVENT)).toBe(false);
    expect(mockToast).not.toHaveBeenCalled();
  });

  it('liefert false, wenn sich der Merker nicht schreiben lässt', async () => {
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('voll');
    });
    await expect(scheduleEventDelete(EVENT)).resolves.toBe(false);
    expect(isEventHidden(EVENT)).toBe(false);
    expect(mockToast).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(UNDO_MS);
    expect(mockDeleteEvent).not.toHaveBeenCalled();
  });

  it.each([
    ['der Pfad', mockGetDbPath, dbInfo(DB)],
    ['die Terminliste', mockListEvents, [ROW]],
  ])('liefert false, wenn ein Sync startet, während %s noch lädt', async (_name, mock, value) => {
    const slow = deferred();
    mock.mockReturnValueOnce(slow.promise.then(() => value));
    const scheduled = scheduleEventDelete(EVENT);
    const release = beginBackendWork();
    slow.resolve();
    await expect(scheduled).resolves.toBe(false);
    release();
    expect(localStorage.getItem(LS_KEY)).toBeNull();
    expect(isEventHidden(EVENT)).toBe(false);
  });

  it('startet bei zwei gleichzeitigen Aufrufen nur eine Frist', async () => {
    await expect(
      Promise.all([scheduleEventDelete(EVENT), scheduleEventDelete(EVENT)]),
    ).resolves.toEqual([true, true]);
    await vi.advanceTimersByTimeAsync(UNDO_MS);
    expect(mockToast).toHaveBeenCalledTimes(1);
    expect(mockDeleteEvent).toHaveBeenCalledTimes(1);
  });
});

describe('pendingDeletes: Merker früherer Läufe', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    mockBackend();
  });

  it.each([
    ['nicht lesbar', () => mockGetDbPath.mockRejectedValue('kaputt')],
    ['leer', () => mockGetDbPath.mockResolvedValue(dbInfo(''))],
  ])('behält den Merker und zählt unreadable, wenn der Pfad %s ist', async (_name, arrange) => {
    seed([MARK]);
    arrange();
    const { store } = await restart();
    await expect(store.flushPendingDeletes()).resolves.toEqual({ failed: 0, unreadable: 1 });
    expect(stored()).toEqual([MARK]);
    expect(mockDeleteEvent).not.toHaveBeenCalled();
  });

  it('behält den Merker einer anderen Datenbank, ohne ihn zu zählen', async () => {
    const foreign = { ...MARK, dbPath: 'D:\\Andere\\bandcal.sqlite' };
    seed([foreign]);
    const { store } = await restart();
    await expect(store.flushPendingDeletes()).resolves.toEqual({ failed: 0, unreadable: 0 });
    expect(stored()).toEqual([foreign]);
    expect(mockDeleteEvent).not.toHaveBeenCalled();
  });

  it('behält den Merker und zählt unreadable, wenn die Terminliste nicht lesbar ist', async () => {
    seed([MARK]);
    mockListEvents.mockRejectedValue('kaputt');
    const { store } = await restart();
    await expect(store.flushPendingDeletes()).resolves.toEqual({ failed: 0, unreadable: 1 });
    expect(stored()).toEqual([MARK]);
    expect(mockDeleteEvent).not.toHaveBeenCalled();
  });

  it.each([
    ['die Zeile fehlt', [OTHER_ROW]],
    ['die uid abweicht', [{ ...ROW, uid: 'fremd' }]],
  ])('verwirft den Merker still, wenn %s', async (_name, rows) => {
    seed([MARK]);
    mockListEvents.mockResolvedValue(rows);
    const { store } = await restart();
    await expect(store.flushPendingDeletes()).resolves.toEqual({ failed: 0, unreadable: 0 });
    expect(localStorage.getItem(LS_KEY)).toBeNull();
    expect(mockDeleteEvent).not.toHaveBeenCalled();
    expect(mockToast.warning).not.toHaveBeenCalled();
  });

  it.each([
    ['sequence', { ...ROW, sequence: 4 }],
    ['updated_at', { ...ROW, updated_at: '2026-03-02T10:00:00.000Z' }],
  ])('löscht nicht und nennt den Titel, wenn sich %s geändert hat', async (_name, row) => {
    seed([MARK]);
    mockListEvents.mockResolvedValue([row]);
    const { store } = await restart();
    await expect(store.flushPendingDeletes()).resolves.toEqual({ failed: 1, unreadable: 0 });
    expect(mockDeleteEvent).not.toHaveBeenCalled();
    expect(mockToast.warning.mock.calls).toEqual([
      [
        '„Sommerfest“ wurde nicht gelöscht, weil der Termin sich inzwischen geändert hat.',
        { id: 'pending-delete-changed-1', duration: 10000 },
      ],
    ]);
    expect(store.isEventHidden(EVENT)).toBe(false);
    expect(localStorage.getItem(LS_KEY)).toBeNull();

    await expect(store.flushPendingDeletes()).resolves.toEqual({ failed: 0, unreadable: 0 });
    expect(mockToast.warning).toHaveBeenCalledTimes(1);
  });

  it('blendet aus und löscht, wenn alles gleich ist', async () => {
    seed([MARK]);
    const running = deferred();
    mockDeleteEvent.mockReturnValue(running.promise);
    const { store } = await restart();
    const flush = store.flushPendingDeletes();
    await vi.waitFor(() => expect(mockDeleteEvent.mock.calls).toEqual([[EVENT.id]]));
    expect(store.isEventHidden(EVENT)).toBe(true);
    expect(stored()).toEqual([MARK]);

    running.resolve();
    await expect(flush).resolves.toEqual({ failed: 0, unreadable: 0 });
    expect(localStorage.getItem(LS_KEY)).toBeNull();
    expect(store.isEventHidden(EVENT)).toBe(true);
  });

  it('macht den Termin nach Ablehnung sichtbar, meldet und zählt', async () => {
    seed([MARK]);
    mockDeleteEvent.mockRejectedValue('nein');
    const { store } = await restart();
    await expect(store.flushPendingDeletes()).resolves.toEqual({ failed: 1, unreadable: 0 });
    expect(store.isEventHidden(EVENT)).toBe(false);
    expect(mockShowApiError).toHaveBeenCalledWith('nein', 'Termin konnte nicht gelöscht werden');
    expect(localStorage.getItem(LS_KEY)).toBeNull();
  });

  it('ruft delete_event bei zwei gleichzeitigen Flushes einmal auf', async () => {
    seed([MARK]);
    const { store } = await restart();
    const results = await Promise.all([store.flushPendingDeletes(), store.flushPendingDeletes()]);
    expect(results).toEqual([
      { failed: 0, unreadable: 0 },
      { failed: 0, unreadable: 0 },
    ]);
    expect(mockDeleteEvent).toHaveBeenCalledTimes(1);
  });

  it('macht ohne Merker und ohne Einträge keinen IPC-Aufruf', async () => {
    const { store } = await restart();
    await expect(store.flushPendingDeletes()).resolves.toEqual({ failed: 0, unreadable: 0 });
    expect(mockGetDbPath).not.toHaveBeenCalled();
    expect(mockListEvents).not.toHaveBeenCalled();
    expect(mockDeleteEvent).not.toHaveBeenCalled();
  });

  it.each([
    ['kein JSON', '{kaputt'],
    ['keine Liste', '{"id":1}'],
    ['null', 'null'],
    ['eine fremde Form', '[{"id":"1"}]'],
    ['eine teils fremde Form', JSON.stringify([MARK, null])],
  ])('entfernt den Schlüssel bei Inhalt: %s', async (_name, raw) => {
    localStorage.setItem(LS_KEY, raw);
    const { store } = await restart();
    await expect(store.flushPendingDeletes()).resolves.toEqual({ failed: 0, unreadable: 0 });
    expect(localStorage.getItem(LS_KEY)).toBeNull();
    expect(mockDeleteEvent).not.toHaveBeenCalled();
  });

  it('überschreibt beim Löschen keine Merker früherer Läufe', async () => {
    const foreign = { ...MARK, dbPath: 'D:\\Andere\\bandcal.sqlite' };
    seed([foreign]);
    const { store } = await restart();
    await store.scheduleEventDelete(EVENT);
    expect(stored()).toEqual([foreign, MARK]);
    store.undoEventDelete(EVENT.id);
    expect(stored()).toEqual([foreign]);
  });

  it('ersetzt beim erneuten Löschen den alten Merker, sodass Rückgängig gilt', async () => {
    seed([MARK]);
    const { store } = await restart();
    await store.scheduleEventDelete(EVENT);
    expect(stored()).toEqual([MARK]);
    store.undoEventDelete(EVENT.id);
    await expect(store.flushPendingDeletes()).resolves.toEqual({ failed: 0, unreadable: 0 });
    expect(mockDeleteEvent).not.toHaveBeenCalled();
  });
});

describe('runAfterPendingDeletes', () => {
  const FOREIGN = { ...MARK, dbPath: 'D:\\Andere\\bandcal.sqlite' };

  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    mockBackend();
  });

  const action = () => vi.fn().mockResolvedValue('fertig');

  it('nennt im Abbruchtext nicht „Abgebrochen“', async () => {
    const { store } = await restart();
    expect(store.PENDING_DELETE_ABORTED).toBe(
      'Ein gelöschter Termin konnte nicht entfernt werden. Es wurde nichts ausgeführt.',
    );
  });

  it('führt ohne ausstehende Löschung aus und reicht das Ergebnis durch', async () => {
    const { store } = await restart();
    await expect(store.runAfterPendingDeletes('abort', action())).resolves.toBe('fertig');
  });

  it('löscht vor der Aktion', async () => {
    const { store } = await restart();
    await store.scheduleEventDelete(EVENT);
    const run = action();
    await store.runAfterPendingDeletes('abort', run);
    expect(mockDeleteEvent.mock.invocationCallOrder[0]).toBeLessThan(
      run.mock.invocationCallOrder[0],
    );
  });

  it('lehnt bei abort ab, wenn delete_event scheitert', async () => {
    const { store } = await restart();
    await store.scheduleEventDelete(EVENT);
    mockDeleteEvent.mockRejectedValueOnce('nein');
    const run = action();
    await expect(store.runAfterPendingDeletes('abort', run)).rejects.toBe(
      store.PENDING_DELETE_ABORTED,
    );
    expect(run).not.toHaveBeenCalled();
  });

  it('lehnt bei abort ab, wenn der Termin sich geändert hat', async () => {
    seed([MARK]);
    mockListEvents.mockResolvedValue([{ ...ROW, sequence: 4 }]);
    const { store } = await restart();
    const run = action();
    await expect(store.runAfterPendingDeletes('abort', run)).rejects.toBe(
      store.PENDING_DELETE_ABORTED,
    );
    expect(run).not.toHaveBeenCalled();
  });

  it('lehnt bei nicht lesbarem Pfad einmal ab, verwirft dann die Merker und führt aus', async () => {
    seed([MARK]);
    mockGetDbPath.mockRejectedValue('kaputt');
    const { store } = await restart();
    const run = action();

    await expect(store.runAfterPendingDeletes('abort', run)).rejects.toBe(
      store.PENDING_DELETE_ABORTED,
    );
    expect(run).not.toHaveBeenCalled();
    expect(stored()).toEqual([MARK]);

    await expect(store.runAfterPendingDeletes('abort', run)).resolves.toBe('fertig');
    expect(localStorage.getItem(LS_KEY)).toBeNull();
    expect(mockDeleteEvent).not.toHaveBeenCalled();
  });

  it('verwirft bei nicht lesbarer Terminliste nur die Merker dieser Datenbank', async () => {
    seed([FOREIGN, MARK]);
    mockListEvents.mockRejectedValue('kaputt');
    const { store } = await restart();
    const run = action();

    await expect(store.runAfterPendingDeletes('abort', run)).rejects.toBeDefined();
    await store.runAfterPendingDeletes('abort', run);

    expect(run).toHaveBeenCalledTimes(1);
    expect(stored()).toEqual([FOREIGN]);
  });

  it('lehnt alle abort-Aufrufe desselben Durchgangs ab, erst der nächste Versuch läuft', async () => {
    seed([MARK]);
    mockGetDbPath.mockRejectedValue('kaputt');
    const { store } = await restart();
    const first = action();
    const second = action();

    const results = await Promise.allSettled([
      store.runAfterPendingDeletes('abort', first),
      store.runAfterPendingDeletes('abort', second),
    ]);

    const refusal = { status: 'rejected', reason: store.PENDING_DELETE_ABORTED };
    expect(results).toEqual([refusal, refusal]);
    expect(first).not.toHaveBeenCalled();
    expect(second).not.toHaveBeenCalled();
    expect(stored()).toEqual([MARK]);

    await expect(store.runAfterPendingDeletes('abort', first)).resolves.toBe('fertig');
    expect(localStorage.getItem(LS_KEY)).toBeNull();
  });

  it('verwirft keinen Merker, den ein Sync oder ein proceed-Lauf nicht prüfen konnte', async () => {
    seed([MARK]);
    mockGetDbPath.mockRejectedValue('kaputt');
    const { store } = await restart();
    await store.flushPendingDeletes();
    await store.runAfterPendingDeletes('proceed', action());

    const run = action();
    await expect(store.runAfterPendingDeletes('abort', run)).rejects.toBeDefined();
    expect(run).not.toHaveBeenCalled();
    expect(stored()).toEqual([MARK]);
  });

  it.each([
    ['failed', () => mockDeleteEvent.mockRejectedValue('nein'), []],
    ['unreadable', () => mockGetDbPath.mockRejectedValue('kaputt'), [MARK]],
  ])('führt bei proceed trotz %s aus', async (_name, arrange, left) => {
    seed([MARK]);
    arrange();
    const { store } = await restart();
    await expect(store.runAfterPendingDeletes('proceed', action())).resolves.toBe('fertig');
    expect(stored()).toEqual(left);
  });

  it.each(['abort', 'proceed'] as const)(
    'hält das Backend während der Aktion beschäftigt (%s), auch wenn sie scheitert',
    async (mode) => {
      const { store, activity } = await restart();
      expect(activity.isBackendBusy()).toBe(false);
      const seen: boolean[] = [];
      await expect(
        store.runAfterPendingDeletes(mode, async () => {
          seen.push(activity.isBackendBusy());
          await Promise.resolve();
          throw new Error('kaputt');
        }),
      ).rejects.toThrow('kaputt');
      expect(seen).toEqual([true]);
      expect(activity.isBackendBusy()).toBe(false);
    },
  );

  it('gibt das Backend auch nach einem Abbruch wieder frei', async () => {
    seed([MARK]);
    mockDeleteEvent.mockRejectedValue('nein');
    const { store, activity } = await restart();
    await expect(store.runAfterPendingDeletes('abort', action())).rejects.toBeDefined();
    expect(activity.isBackendBusy()).toBe(false);
  });
});
