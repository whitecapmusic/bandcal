import { describe, it, expect, vi, beforeEach } from 'vitest';
import { renderHook, act, waitFor, render, fireEvent } from '@testing-library/react';
import {
  SyncProvider,
  useSyncState,
  formatSyncResult,
  collectFullSyncWarnings,
  formatFullSyncPartialSummary,
  joinWarnings,
} from '@/hooks/useSyncState';
import type { FullSyncResult, SyncResult } from '@/lib/api';

// Wave-0-Gap (02-03-PLAN.md Task 2): kein `.tsx`-Hook-Test mit Provider-Wrapper
// existiert bisher in diesem Repo. Muster fuer API-Mocking uebernommen aus
// useConflicts.test.ts, Muster fuer vi.mock('sonner') aus CalDavSection.test.tsx.

const LS_KEY = 'bandcal-last-sync-at';

// vi.mock factories are hoisted above the module body -- mock fns referenced
// inside them must be declared via vi.hoisted() so they exist by hoist-time.
const {
  mockFullSync,
  mockRepush,
  mockMemberSync,
  mockToast,
  mockListen,
  listenHandlers,
  listenUnlistens,
} = vi.hoisted(() => {
  const listenHandlers = new Map<string, (event: { payload: unknown }) => void>();
  const listenUnlistens = new Map<string, ReturnType<typeof vi.fn>>();
  return {
    mockFullSync: vi.fn(),
    // 05-17/D-06: Antwort von invoke('get_caldav_repush_pending').
    mockRepush: vi.fn(),
    mockMemberSync: vi.fn(),
    mockToast: {
      loading: vi.fn(),
      success: vi.fn(),
      warning: vi.fn(),
      error: vi.fn(),
      info: vi.fn(),
      dismiss: vi.fn(),
    },
    // 02-04/Task 1: Handler-Capture-Mock statt eines statischen Stubs -- erlaubt
    // den drei SYNC-06/08-Tests, den registrierten Event-Handler direkt aufzurufen
    // und die pro Event gespeicherte unlisten-Mock-Funktion zu assertieren.
    mockListen: vi.fn(),
    listenHandlers,
    listenUnlistens,
  };
});

// 05-17 (Naht-Test): gemockt wird auf invoke-Ebene, NICHT mehr der api-Wrapper --
// so laufen die echten Wrapper (Command-Name, Parameter) und der echte Hook
// gegeneinander, und die Result-Literale tragen exakt die JSON-Schluessel des
// Rust-Backends (eventsPushTotal/blockersPushTotal, camelCase).
vi.mock('@tauri-apps/api/core', async (importOriginal) => {
  const original = await importOriginal<typeof import('@tauri-apps/api/core')>();
  return {
    ...original,
    invoke: (cmd: string, args?: unknown): Promise<unknown> => {
      if (cmd === 'full_sync') return mockFullSync(args) as Promise<unknown>;
      if (cmd === 'get_caldav_repush_pending') return mockRepush() as Promise<unknown>;
      if (cmd === 'sync_single_member_feed') return mockMemberSync(args) as Promise<unknown>;
      if (cmd === 'cancel_sync') return Promise.resolve();
      return Promise.reject(new Error(`unerwarteter invoke im Test: ${cmd}`));
    },
  };
});

vi.mock('sonner', () => ({
  toast: mockToast,
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: (...args: unknown[]) => mockListen(...args) as Promise<unknown>,
}));

/** Default-Verhalten des listen()-Mocks: Handler + eine assertierbare
 *  vi.fn()-unlisten-Funktion je Event-Name merken, sofort resolven. Einzelne
 *  Tests (Cleanup/StrictMode) ueberschreiben dies gezielt per
 *  mockImplementationOnce. */
function setDefaultListenImpl() {
  mockListen.mockImplementation(
    (eventName: string, handler: (event: { payload: unknown }) => void) => {
      listenHandlers.set(eventName, handler);
      const unlistenFn = vi.fn();
      listenUnlistens.set(eventName, unlistenFn);
      return Promise.resolve(unlistenFn);
    },
  );
}

function makeFullSyncResult(overrides: Partial<FullSyncResult> = {}): FullSyncResult {
  return {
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
    ...overrides,
  };
}

/** renderHook + auf das Ende des SILENT Auto-Sync-Mount-Effekts warten
 *  (useSyncState.tsx feuert `runFullSync(false, true)` sofort bei Mount), damit
 *  der naechste, im Test explizit ueberwachte api.fullSync-Aufruf eindeutig der
 *  vom Test ausgeloeste ist und nicht mit dem Mount-Call kollidiert. */
async function renderSyncState() {
  const utils = renderHook(() => useSyncState(), { wrapper: SyncProvider });
  await waitFor(() => expect(utils.result.current.isSyncing).toBe(false));
  return utils;
}

/** O-1: Endzustand des sonner-Toasts mit id 'sync'. sonner ersetzt bei gleicher
 *  id, dismiss('sync') entfernt ihn -- die zuletzt ausgefuehrte Aktion ist also
 *  der Endzustand. 'loading' als letzte Aktion entspricht einem stehenden
 *  Spinner. */
function lastSyncToastAction(): string | undefined {
  const actions: { name: string; order: number }[] = [];
  for (const name of ['loading', 'success', 'warning', 'error', 'info'] as const) {
    const fn = mockToast[name];
    fn.mock.calls.forEach((call, i) => {
      const opts = call[1] as { id?: string } | undefined;
      if (opts?.id === 'sync') actions.push({ name, order: fn.mock.invocationCallOrder[i] });
    });
  }
  mockToast.dismiss.mock.calls.forEach((call, i) => {
    if (call[0] === 'sync') {
      actions.push({ name: 'dismiss', order: mockToast.dismiss.mock.invocationCallOrder[i] });
    }
  });
  actions.sort((a, b) => a.order - b.order);
  return actions[actions.length - 1]?.name;
}

describe('useSyncState (full_sync)', () => {
  beforeEach(() => {
    localStorage.clear();
    mockFullSync.mockReset();
    mockToast.loading.mockReset();
    mockToast.success.mockReset();
    mockToast.warning.mockReset();
    mockToast.error.mockReset();
    mockToast.info.mockReset();
    mockToast.dismiss.mockReset();
    mockListen.mockReset();
    listenHandlers.clear();
    listenUnlistens.clear();
    setDefaultListenImpl();
    // Default: der stille Auto-Sync-Mount-Call resolved sauber und beeinflusst
    // die Assertions der Tests nicht (kein Fehler, kein Abbruch).
    mockFullSync.mockResolvedValue(makeFullSyncResult());
    mockRepush.mockReset();
    mockRepush.mockResolvedValue(false);
  });

  it('Test 1 (SYNC-07/D-12 positiv): success:true setzt "Letzter Sync" und laesst caldavSyncError leer', async () => {
    const { result } = await renderSyncState();
    mockFullSync.mockResolvedValueOnce(makeFullSyncResult({ success: true, cancelled: false }));

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(localStorage.getItem(LS_KEY)).not.toBeNull();
    expect(result.current.caldavSyncError).toBeNull();
  });

  it('Test 2 (SYNC-07/D-04 Abbruch): cancelled:true setzt "Letzter Sync" NICHT und zeigt Teil-Zusammenfassungs-Toast', async () => {
    const { result } = await renderSyncState();
    localStorage.removeItem(LS_KEY);
    mockFullSync.mockResolvedValueOnce(
      makeFullSyncResult({
        cancelled: true,
        success: false,
        eventsPushed: 2,
        newEmailsSent: 3,
      }),
    );

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(localStorage.getItem(LS_KEY)).toBeNull();
    expect(mockToast.info).toHaveBeenCalledWith('Sync abgebrochen', expect.any(Object));
    const [, options] = mockToast.info.mock.calls[0] as [string, { description?: string }];
    expect(options.description).toContain('gepusht');
  });

  // SEC-13 / D-23: Auch ein Abbruch verschluckt keine gescheiterten Mails.
  it('SEC-13: Abbruch nach gescheiterter Mail warnt mit dem Grund', async () => {
    const { result } = await renderSyncState();
    mockFullSync.mockResolvedValueOnce(
      makeFullSyncResult({
        cancelled: true,
        success: false,
        newEmailsSent: 1,
        emailErrors: ['Bert: möglicherweise schon angekommen'],
      }),
    );

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(mockToast.warning).toHaveBeenCalledWith('Sync abgebrochen', {
      id: 'sync',
      description: '1 E-Mail bereits versendet\nE-Mail: Bert: möglicherweise schon angekommen',
      duration: Infinity,
    });
    expect(mockToast.info).not.toHaveBeenCalledWith('Sync abgebrochen', expect.anything());
  });

  it('Test 3 (SYNC-07/D-12 Teilfehler): emailErrors nicht leer setzt "Letzter Sync" NICHT', async () => {
    const { result } = await renderSyncState();
    localStorage.removeItem(LS_KEY);
    mockFullSync.mockResolvedValueOnce(
      makeFullSyncResult({
        success: false,
        cancelled: false,
        emailErrors: ['Event 1: SMTP-Fehler'],
      }),
    );

    await act(async () => {
      await result.current.triggerFullSync(true);
    });

    expect(localStorage.getItem(LS_KEY)).toBeNull();
    expect(mockToast.warning).toHaveBeenCalled();
  });

  it('Test 4 (D-10 sichtbar): fatalError zeigt einen Fehler-Toast und setzt "Letzter Sync" NICHT', async () => {
    const { result } = await renderSyncState();
    localStorage.removeItem(LS_KEY);
    mockFullSync.mockResolvedValueOnce(
      makeFullSyncResult({
        success: false,
        cancelled: false,
        fatalError: 'iCloud-Import fehlgeschlagen: Zeitüberschreitung',
      }),
    );

    mockToast.dismiss.mockClear();

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(localStorage.getItem(LS_KEY)).toBeNull();
    expect(mockToast.error).toHaveBeenCalled();
    expect(lastSyncToastAction()).toBe('error');
    expect(mockToast.dismiss).not.toHaveBeenCalledWith('sync');
  });

  it('Test 4b (O-1/D-08): stiller Auto-Start mit fatalError schliesst den Lade-Toast ohne Fehler-Toast', async () => {
    mockFullSync.mockResolvedValueOnce(
      makeFullSyncResult({
        success: false,
        cancelled: false,
        fatalError: 'iCloud-Import fehlgeschlagen: Zeitüberschreitung',
      }),
    );

    await renderSyncState();

    // Vorbedingung: der stille Lauf hat den Lade-Toast tatsaechlich geoeffnet.
    expect(mockToast.loading).toHaveBeenCalledWith(expect.any(String), { id: 'sync' });
    expect(lastSyncToastAction()).toBe('dismiss');
    expect(mockToast.error).not.toHaveBeenCalled();
    expect(localStorage.getItem(LS_KEY)).toBeNull();
  });

  it('Test 4c (G-08-3): fatalError mit icloudWarnings zeigt die Tombstone-Warnung im Fehler-Toast', async () => {
    const { result } = await renderSyncState();
    localStorage.removeItem(LS_KEY);
    mockFullSync.mockResolvedValueOnce(
      makeFullSyncResult({
        success: false,
        cancelled: false,
        fatalError: 'iCloud-Import fehlgeschlagen: CalDAV-Anfrage fehlgeschlagen',
        icloudWarnings: ['Löschung in iCloud steht aus: 1 Termin(e)'],
      }),
    );

    mockToast.error.mockClear();

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(mockToast.error).toHaveBeenCalled();
    const [title, options] = mockToast.error.mock.calls[0] as [string, { description: string }];
    expect(title).toBe('Sync unvollständig');
    expect(options.description).toContain('iCloud-Import fehlgeschlagen');
    expect(options.description).toContain(
      'iCloud-Warnungen: Löschung in iCloud steht aus: 1 Termin(e)',
    );
    expect(localStorage.getItem(LS_KEY)).toBeNull();
  });

  it('Test 5 (D-08/B3): caldavSyncError wird aus icloudErrors abgeleitet und bei Erfolg wieder geleert', async () => {
    const { result } = await renderSyncState();
    mockFullSync.mockResolvedValueOnce(
      makeFullSyncResult({
        success: false,
        icloudErrors: ['CalDAV nicht erreichbar'],
      }),
    );

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(result.current.caldavSyncError).toBeTruthy();

    mockFullSync.mockResolvedValueOnce(makeFullSyncResult({ success: true, icloudErrors: [] }));

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(result.current.caldavSyncError).toBeNull();
  });
});

describe('useSyncState (full_sync_progress-Listener -- SYNC-06/SYNC-08, 02-04 Task 1)', () => {
  beforeEach(() => {
    localStorage.clear();
    mockFullSync.mockReset();
    mockToast.loading.mockReset();
    mockToast.success.mockReset();
    mockToast.warning.mockReset();
    mockToast.error.mockReset();
    mockToast.info.mockReset();
    mockListen.mockReset();
    listenHandlers.clear();
    listenUnlistens.clear();
    setDefaultListenImpl();
    mockFullSync.mockResolvedValue(makeFullSyncResult());
    mockRepush.mockReset();
    mockRepush.mockResolvedValue(false);
  });

  it('Test 6 (SYNC-06): full_sync_progress rendert Phasen-Label + Zaehler waehrend laufendem Sync, inkl. iCloud-Push-Zaehler (W1)', async () => {
    const { result } = await renderSyncState();

    let resolveFullSync: ((value: FullSyncResult) => void) | undefined;
    mockFullSync.mockImplementationOnce(
      () =>
        new Promise<FullSyncResult>((resolve) => {
          resolveFullSync = resolve;
        }),
    );

    let syncPromise: Promise<void> = Promise.resolve();
    act(() => {
      syncPromise = result.current.triggerFullSync(false);
    });

    await waitFor(() => expect(result.current.isSyncing).toBe(true));

    const handler = listenHandlers.get('full_sync_progress');
    expect(handler).toBeDefined();

    act(() => {
      handler?.({
        payload: { phase: 'emails', label: 'E-Mails werden versendet…', done: 3, total: 10 },
      });
    });

    const emailsCallIndex = mockToast.loading.mock.calls.length - 1;
    const emailsCall = mockToast.loading.mock.calls[emailsCallIndex] as [string, { id: string }];
    expect(emailsCall[0]).toContain('E-Mails werden versendet…');
    expect(emailsCall[0]).toContain('3/10');
    expect(emailsCall[1]).toEqual({ id: 'sync' });

    act(() => {
      handler?.({
        payload: { phase: 'icloud', label: 'Events werden gepusht…', done: 5, total: 50 },
      });
    });

    const pushCallIndex = mockToast.loading.mock.calls.length - 1;
    const pushCall = mockToast.loading.mock.calls[pushCallIndex] as [string, { id: string }];
    expect(pushCall[0]).toContain('Events werden gepusht…');
    expect(pushCall[0]).toContain('5/50');
    expect(pushCall[1]).toEqual({ id: 'sync' });

    // Pending fullSync sauber aufloesen, damit kein State-Update nach dem Test-Ende haengt.
    await act(async () => {
      resolveFullSync?.(makeFullSyncResult());
      await syncPromise;
    });
  });

  it('Test 7 (SYNC-08): verspaetetes full_sync_progress-Event nach Sync-Ende erzeugt keinen Toast', async () => {
    const { result } = await renderSyncState();
    mockFullSync.mockResolvedValueOnce(makeFullSyncResult({ success: true }));

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    await waitFor(() => expect(result.current.isSyncing).toBe(false));

    const handler = listenHandlers.get('full_sync_progress');
    expect(handler).toBeDefined();
    const callCountBefore = mockToast.loading.mock.calls.length;

    act(() => {
      handler?.({
        payload: { phase: 'feeds', label: 'Feeds werden synchronisiert…', done: 1, total: 2 },
      });
    });

    expect(mockToast.loading.mock.calls.length).toBe(callCountBefore);
  });

  it('Test 8 (SYNC-08): Listener-Cleanup ist StrictMode-sicher -- unlisten wird auch bei Nach-Unmount-Resolution aufgerufen', async () => {
    const deferredUnlisten = vi.fn();
    let resolveDeferred: ((fn: () => void) => void) | undefined;

    mockListen
      .mockImplementationOnce(
        (eventName: string, handler: (event: { payload: unknown }) => void) => {
          // sync_progress -- resolved wie gewohnt sofort.
          listenHandlers.set(eventName, handler);
          const fn = vi.fn();
          listenUnlistens.set(eventName, fn);
          return Promise.resolve(fn);
        },
      )
      .mockImplementationOnce(
        (eventName: string, handler: (event: { payload: unknown }) => void) => {
          // full_sync_progress -- resolved absichtlich erst NACH dem Unmount.
          listenHandlers.set(eventName, handler);
          return new Promise<() => void>((resolve) => {
            resolveDeferred = resolve;
          });
        },
      );

    const { unmount } = renderHook(() => useSyncState(), { wrapper: SyncProvider });

    await waitFor(() => expect(listenHandlers.get('sync_progress')).toBeDefined());
    const syncProgressUnlisten = listenUnlistens.get('sync_progress');

    unmount();

    // Der bereits vor dem Unmount resolvte sync_progress-Listener wird sofort aufgeraeumt.
    expect(syncProgressUnlisten).toHaveBeenCalled();

    // Das full_sync_progress-listen()-Promise resolved erst NACH dem Unmount --
    // die unlisten-Funktion muss trotzdem aufgerufen werden (kein verwaister Listener).
    expect(deferredUnlisten).not.toHaveBeenCalled();
    resolveDeferred?.(deferredUnlisten);
    await waitFor(() => expect(deferredUnlisten).toHaveBeenCalled());
  });
});

describe('useSyncState -- collectFullSyncWarnings/formatSyncResult (B6/B7/B8, 03-07 Task 3)', () => {
  beforeEach(() => {
    localStorage.clear();
    mockFullSync.mockReset();
    mockToast.loading.mockReset();
    mockToast.success.mockReset();
    mockToast.warning.mockReset();
    mockToast.error.mockReset();
    mockToast.info.mockReset();
    mockListen.mockReset();
    listenHandlers.clear();
    listenUnlistens.clear();
    setDefaultListenImpl();
    mockFullSync.mockResolvedValue(makeFullSyncResult());
    mockRepush.mockReset();
    mockRepush.mockResolvedValue(false);
  });

  it('collectFullSyncWarnings: Feed-Warnung erzeugt eine "Feed-Warnungen:"-Zeile', () => {
    const result = makeFullSyncResult({
      feedWarnings: ['Max: Serie auf 365 Termine begrenzt'],
    });

    const lines = collectFullSyncWarnings(result);

    expect(lines).toEqual(['Feed-Warnungen: Max: Serie auf 365 Termine begrenzt']);
  });

  it('collectFullSyncWarnings: iCloud-Warnung erzeugt eine "iCloud-Warnungen:"-Zeile', () => {
    const result = makeFullSyncResult({
      icloudWarnings: ["Blocker 'Zahnarzt' ohne Kuerzel-Match uebersprungen"],
    });

    const lines = collectFullSyncWarnings(result);

    expect(lines).toEqual([
      "iCloud-Warnungen: Blocker 'Zahnarzt' ohne Kuerzel-Match uebersprungen",
    ]);
  });

  it('collectFullSyncWarnings: ohne Warnungen liefert ein leeres Array', () => {
    const result = makeFullSyncResult();

    expect(collectFullSyncWarnings(result)).toEqual([]);
  });

  it('formatSyncResult (B7): feedWarnings erzeugt eine "Warnungen:"-Zeile in der Description', () => {
    const { description } = formatSyncResult({
      succeeded: 1,
      failed: [],
      skippedNoFeed: 0,
      feedWarnings: ['Max: Serie auf 365 Termine begrenzt'],
    });

    expect(description).toContain('Warnungen: Max: Serie auf 365 Termine begrenzt');
  });

  it('W-2: Absagen und Verschonte erscheinen als eigene Warn-Toasts neben dem Sync-Toast', async () => {
    const { result } = await renderSyncState();
    mockToast.success.mockReset();
    mockToast.warning.mockReset();
    localStorage.removeItem(LS_KEY);
    mockFullSync.mockResolvedValueOnce(
      makeFullSyncResult({
        success: true,
        icloudAutoCancelled: ['„Sommerfest“ am 14.08.2027'],
        icloudCancelSkipped: ['„Clubabend“ am 03.09.2027 (das Original steht noch in iCloud)'],
      }),
    );

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(mockToast.warning).toHaveBeenCalledWith('In BandCal abgesagt', {
      description:
        'In iCloud nicht mehr gefunden: „Sommerfest“ am 14.08.2027. Hast du einen Termin nur in einen anderen Kalender verschoben, lege ihn in BandCal neu an.',
      duration: Infinity,
    });
    expect(mockToast.warning).toHaveBeenCalledWith('Termine nicht abgesagt', {
      id: 'icloud-cancel-skipped',
      description:
        'Sie fehlen im Abruf aus iCloud, in BandCal bleiben sie unverändert: „Clubabend“ am 03.09.2027 (das Original steht noch in iCloud). Hast du einen davon in iCloud verschoben, passe ihn in BandCal an.',
      duration: Infinity,
    });
    expect(mockToast.warning).toHaveBeenCalledTimes(2);
    expect(mockToast.success).toHaveBeenCalledWith(expect.any(String), {
      id: 'sync',
      duration: 5000,
    });
    expect(localStorage.getItem(LS_KEY)).not.toBeNull();
  });

  it('Test 9 (B6): success:true MIT Warnungen zeigt toast.warning statt toast.success und setzt "Letzter Sync" trotzdem', async () => {
    const { result } = await renderSyncState();
    // Der stille Auto-Sync-Mount-Call (renderSyncState-Setup) hat bereits
    // einen toast.success ausgeloest -- Zaehler zuruecksetzen, damit nur der
    // im Test explizit ausgeloeste Lauf assertiert wird.
    mockToast.success.mockReset();
    mockToast.warning.mockReset();
    mockFullSync.mockResolvedValueOnce(
      makeFullSyncResult({
        success: true,
        feedWarnings: ['Max: Serie auf 365 Termine begrenzt'],
      }),
    );

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(mockToast.warning).toHaveBeenCalled();
    const [, options] = mockToast.warning.mock.calls[0] as [string, { description?: string }];
    expect(options.description).toContain('Max: Serie auf 365 Termine begrenzt');
    expect(mockToast.success).not.toHaveBeenCalled();
    expect(localStorage.getItem(LS_KEY)).not.toBeNull();
  });

  it('Test 10 (B6-Gegenprobe): success:true OHNE Warnungen zeigt weiterhin toast.success', async () => {
    const { result } = await renderSyncState();
    mockToast.success.mockReset();
    mockToast.warning.mockReset();
    mockFullSync.mockResolvedValueOnce(makeFullSyncResult({ success: true }));

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(mockToast.success).toHaveBeenCalled();
    expect(mockToast.warning).not.toHaveBeenCalled();
  });
});

describe('joinWarnings (Phase 6 S2 cap)', () => {
  const warnings = (n: number) => Array.from({ length: n }, (_, i) => `w${i + 1}`);

  it('leere Liste liefert einen leeren String', () => {
    expect(joinWarnings([])).toBe('');
  });

  it('zwei Eintraege werden mit "; " verbunden', () => {
    expect(joinWarnings(['a', 'b'])).toBe('a; b');
  });

  it('genau 5 Eintraege: kein Suffix', () => {
    expect(joinWarnings(warnings(5))).toBe('w1; w2; w3; w4; w5');
  });

  it('6 Eintraege: erste 5 plus "… und 1 weitere"', () => {
    expect(joinWarnings(warnings(6))).toBe('w1; w2; w3; w4; w5; … und 1 weitere');
  });

  it('12 Eintraege: erste 5 plus "… und 7 weitere"', () => {
    expect(joinWarnings(warnings(12))).toBe('w1; w2; w3; w4; w5; … und 7 weitere');
  });

  it('formatSyncResult: 8 feedWarnings werden gekappt (kein w6 in der Description)', () => {
    const { description } = formatSyncResult({
      succeeded: 1,
      failed: [],
      skippedNoFeed: 0,
      feedWarnings: warnings(8),
    });

    expect(description).toContain('Warnungen: w1; w2; w3; w4; w5; … und 3 weitere');
    expect(description).not.toContain('w6');
  });

  it('collectFullSyncWarnings: 8 feedWarnings werden gekappt', () => {
    const lines = collectFullSyncWarnings(makeFullSyncResult({ feedWarnings: warnings(8) }));

    expect(lines).toEqual(['Feed-Warnungen: w1; w2; w3; w4; w5; … und 3 weitere']);
  });
});

describe('formatFullSyncPartialSummary (D-01, UI-SPEC S1)', () => {
  it('Abbruch im Event-Push: "{n} von {total} Terminen gepusht"', () => {
    const r = makeFullSyncResult({ eventsPushed: 86, eventsPushTotal: 522, cancelled: true });
    expect(formatFullSyncPartialSummary(r)).toBe('86 von 522 Terminen gepusht');
  });

  it('abgeschlossener Event-Push + abgebrochener Blocker-Push: Zaehler + Verhaeltnis', () => {
    const r = makeFullSyncResult({
      eventsPushed: 522,
      blockersPushed: 40,
      blockersPushTotal: 310,
      cancelled: true,
    });
    expect(formatFullSyncPartialSummary(r)).toBe(
      '522 Termine gepusht, 40 von 310 Sperrzeiträumen gepusht',
    );
  });

  it('abgeschlossener Blocker-Push nutzt den schlichten Zaehler', () => {
    const r = makeFullSyncResult({ blockersPushed: 310, cancelled: true });
    expect(formatFullSyncPartialSummary(r)).toBe('310 Sperrzeiträume gepusht');
  });

  it('Verhaeltnis auch bei n = 0, Singular beim Nenner 1: "0 von 1 Termin gepusht"', () => {
    const r = makeFullSyncResult({ eventsPushed: 0, eventsPushTotal: 1, cancelled: true });
    expect(formatFullSyncPartialSummary(r)).toBe('0 von 1 Termin gepusht');
    const b = makeFullSyncResult({ blockersPushed: 0, blockersPushTotal: 1, cancelled: true });
    expect(formatFullSyncPartialSummary(b)).toBe('0 von 1 Sperrzeitraum gepusht');
  });

  it('Singularformen: 1 Termin, 1 Sperrzeitraum, 1 Feed, 1 iCloud-Termin, 1 E-Mail', () => {
    const r = makeFullSyncResult({
      feedsSucceeded: 1,
      icloudSynced: 1,
      eventsPushed: 1,
      blockersPushed: 1,
      newEmailsSent: 1,
    });
    expect(formatFullSyncPartialSummary(r)).toBe(
      '1 Termin gepusht, 1 Sperrzeitraum gepusht, 1 Feed synchronisiert, 1 iCloud-Termin importiert, 1 E-Mail bereits versendet',
    );
  });

  it('Reihenfolge Events, Blocker, Feeds, iCloud, Mails; Mails summieren neu/update/cancel', () => {
    const r = makeFullSyncResult({
      feedsSucceeded: 4,
      icloudSynced: 7,
      eventsPushed: 2,
      blockersPushed: 3,
      newEmailsSent: 1,
      updateEmailsSent: 1,
      cancelEmailsSent: 1,
    });
    expect(formatFullSyncPartialSummary(r)).toBe(
      '2 Termine gepusht, 3 Sperrzeiträume gepusht, 4 Feeds synchronisiert, 7 iCloud-Termine importiert, 3 E-Mails bereits versendet',
    );
  });

  it('Mails werden bei Abbruch im Push immer genannt, wenn > 0', () => {
    const r = makeFullSyncResult({
      eventsPushed: 86,
      eventsPushTotal: 522,
      newEmailsSent: 3,
      cancelled: true,
    });
    expect(formatFullSyncPartialSummary(r)).toBe(
      '86 von 522 Terminen gepusht, 3 E-Mails bereits versendet',
    );
  });

  it('nichts erledigt und kein Nenner: keine Description', () => {
    expect(formatFullSyncPartialSummary(makeFullSyncResult({ cancelled: true }))).toBeUndefined();
  });
});

describe('useSyncState -- Abbruch-Toast mit Verhaeltnis (D-01, Naht ueber invoke)', () => {
  beforeEach(() => {
    localStorage.clear();
    mockFullSync.mockReset();
    mockToast.loading.mockReset();
    mockToast.success.mockReset();
    mockToast.warning.mockReset();
    mockToast.error.mockReset();
    mockToast.info.mockReset();
    mockListen.mockReset();
    listenHandlers.clear();
    listenUnlistens.clear();
    setDefaultListenImpl();
    mockFullSync.mockResolvedValue(makeFullSyncResult());
    mockRepush.mockReset();
    mockRepush.mockResolvedValue(false);
  });

  it('full_sync-JSON mit eventsPushTotal erzeugt "86 von 522 Terminen gepusht, 3 E-Mails bereits versendet"', async () => {
    const { result } = await renderSyncState();
    localStorage.removeItem(LS_KEY); // der stille Auto-Start-Sync hat ihn gesetzt
    // Roh-JSON in der Form, die das Rust-Backend (serde camelCase) liefert.
    const wire: FullSyncResult = {
      ...makeFullSyncResult(),
      eventsPushed: 86,
      eventsPushTotal: 522,
      blockersPushed: 0,
      blockersPushTotal: null,
      newEmailsSent: 3,
      cancelled: true,
      success: false,
    };
    mockFullSync.mockResolvedValueOnce(wire);

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(mockToast.info).toHaveBeenCalledWith('Sync abgebrochen', {
      id: 'sync',
      description: '86 von 522 Terminen gepusht, 3 E-Mails bereits versendet',
      duration: 6000,
    });
    expect(localStorage.getItem(LS_KEY)).toBeNull();
  });

  it('Abbruch im Blocker-Push: Event-Push als Zaehler, Blocker als Verhaeltnis', async () => {
    const { result } = await renderSyncState();
    mockFullSync.mockResolvedValueOnce(
      makeFullSyncResult({
        cancelled: true,
        success: false,
        eventsPushed: 522,
        blockersPushed: 40,
        blockersPushTotal: 310,
      }),
    );

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(mockToast.info).toHaveBeenCalledWith(
      'Sync abgebrochen',
      expect.objectContaining({
        description: '522 Termine gepusht, 40 von 310 Sperrzeiträumen gepusht',
      }),
    );
  });

  it('Abbruch ohne Fortschritt: Toast ohne Description', async () => {
    const { result } = await renderSyncState();
    mockFullSync.mockResolvedValueOnce(makeFullSyncResult({ cancelled: true, success: false }));

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(mockToast.info).toHaveBeenCalledWith('Sync abgebrochen', {
      id: 'sync',
      description: undefined,
      duration: 6000,
    });
  });
});

const HASH_MIGRATION_DESCRIPTION =
  'Nach dem Update werden alle Termine und Sperrtermine einmal neu zu iCloud übertragen. Dieser Sync dauert deshalb länger als gewöhnlich.';

function hashMigrationCalls(): unknown[][] {
  return mockToast.info.mock.calls.filter(
    (c) => (c[1] as { id?: string } | undefined)?.id === 'hash-migration',
  );
}

describe('useSyncState -- Einmal-Hinweis "hash-migration" (D-06, UI-SPEC S5)', () => {
  beforeEach(() => {
    localStorage.clear();
    mockFullSync.mockReset();
    mockToast.loading.mockReset();
    mockToast.success.mockReset();
    mockToast.warning.mockReset();
    mockToast.error.mockReset();
    mockToast.info.mockReset();
    mockListen.mockReset();
    listenHandlers.clear();
    listenUnlistens.clear();
    setDefaultListenImpl();
    mockFullSync.mockResolvedValue(makeFullSyncResult());
    mockRepush.mockReset();
    mockRepush.mockResolvedValue(false);
    mockMemberSync.mockReset();
  });

  it('Flag true + triggerFullSync(false): genau ein Hinweis-Toast mit exaktem S5-Text, VOR api.fullSync', async () => {
    const { result } = await renderSyncState();
    mockToast.info.mockReset();
    mockFullSync.mockClear();
    mockRepush.mockResolvedValue(true);

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(hashMigrationCalls()).toHaveLength(1);
    expect(mockToast.info).toHaveBeenCalledWith('Einmaliger vollständiger Abgleich mit iCloud', {
      id: 'hash-migration',
      description: HASH_MIGRATION_DESCRIPTION,
      duration: 10000,
    });
    // Reihenfolge: Hinweis vor dem eigentlichen Sync-Aufruf.
    const hintOrder = mockToast.info.mock.invocationCallOrder[0];
    const syncOrder = mockFullSync.mock.invocationCallOrder[0];
    expect(hintOrder).toBeLessThan(syncOrder);
  });

  it('Flag true + stiller Auto-Start (Mount): derselbe Hinweis erscheint', async () => {
    mockRepush.mockResolvedValue(true);
    const { result } = renderHook(() => useSyncState(), { wrapper: SyncProvider });
    await waitFor(() => expect(hashMigrationCalls().length).toBeGreaterThan(0));
    await waitFor(() => expect(result.current.isSyncing).toBe(false));
    expect(mockToast.info).toHaveBeenCalledWith(
      'Einmaliger vollständiger Abgleich mit iCloud',
      expect.objectContaining({ id: 'hash-migration', description: HASH_MIGRATION_DESCRIPTION }),
    );
  });

  it('Flag false: kein Hinweis-Toast', async () => {
    const { result } = await renderSyncState();
    mockRepush.mockResolvedValue(false);

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(hashMigrationCalls()).toHaveLength(0);
  });

  it('Flag-Abfrage schlaegt fehl: kein Hinweis, kein Fehler-Toast, full_sync laeuft trotzdem', async () => {
    const { result } = await renderSyncState();
    mockFullSync.mockClear();
    mockToast.error.mockReset();
    mockRepush.mockRejectedValue('DB gesperrt');

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(hashMigrationCalls()).toHaveLength(0);
    expect(mockToast.error).not.toHaveBeenCalled();
    expect(mockFullSync).toHaveBeenCalledTimes(1);
  });

  it('triggerMemberSync fragt das Flag nie ab', async () => {
    const { result } = await renderSyncState();
    mockRepush.mockClear();
    mockRepush.mockResolvedValue(true);
    mockMemberSync.mockResolvedValue({
      succeeded: 1,
      failed: [],
      skippedNoFeed: 0,
      feedWarnings: [],
    });

    await act(async () => {
      await result.current.triggerMemberSync(1);
    });

    expect(mockMemberSync).toHaveBeenCalledTimes(1);
    expect(mockRepush).not.toHaveBeenCalled();
    expect(hashMigrationCalls()).toHaveLength(0);
  });
});

describe('useSyncState -- kein stehender Lade-Toast (O-1, Endpfad-Matrix)', () => {
  beforeEach(() => {
    localStorage.clear();
    mockFullSync.mockReset();
    mockToast.loading.mockReset();
    mockToast.success.mockReset();
    mockToast.warning.mockReset();
    mockToast.error.mockReset();
    mockToast.info.mockReset();
    mockToast.dismiss.mockReset();
    mockListen.mockReset();
    listenHandlers.clear();
    listenUnlistens.clear();
    setDefaultListenImpl();
    mockFullSync.mockResolvedValue(makeFullSyncResult());
    mockRepush.mockReset();
    mockRepush.mockResolvedValue(false);
    mockMemberSync.mockReset();
  });

  /** Mount-Lauf nicht mitzaehlen: alle Toast-Mocks leeren. */
  function clearToastMocks() {
    mockToast.loading.mockClear();
    mockToast.success.mockClear();
    mockToast.warning.mockClear();
    mockToast.error.mockClear();
    mockToast.info.mockClear();
    mockToast.dismiss.mockClear();
  }

  const manualCases: [string, Partial<FullSyncResult> | 'reject', string][] = [
    ['cancelled', { cancelled: true, success: false }, 'info'],
    ['fatalError (non-silent)', { fatalError: 'iCloud nicht erreichbar', success: false }, 'error'],
    ['!success (emailErrors)', { success: false, emailErrors: ['SMTP down'] }, 'warning'],
    ['success ohne Warnungen', {}, 'success'],
    ['success mit feedWarnings', { feedWarnings: ['RRULE uebersprungen'] }, 'warning'],
    ['rejected invoke (String-Fehler)', 'reject', 'error'],
  ];

  it.each(manualCases)(
    'triggerFullSync(false) -- %s: kein stehender Lade-Toast',
    async (_label, outcome, expected) => {
      const { result } = await renderSyncState();
      clearToastMocks();
      if (outcome === 'reject') {
        mockFullSync.mockRejectedValueOnce('Es läuft bereits ein Sync');
      } else {
        mockFullSync.mockResolvedValueOnce(makeFullSyncResult(outcome));
      }

      await act(async () => {
        await result.current.triggerFullSync(false);
      });

      expect(mockToast.loading).toHaveBeenCalledWith(expect.any(String), { id: 'sync' });
      expect(lastSyncToastAction()).toBe(expected);
    },
  );

  const silentCases: [string, Partial<FullSyncResult>, string][] = [
    ['cancelled', { cancelled: true, success: false }, 'info'],
    ['!success', { success: false, emailErrors: ['SMTP down'] }, 'warning'],
    ['success', {}, 'success'],
  ];

  it.each(silentCases)(
    'stiller Mount-Lauf -- %s: kein stehender Lade-Toast',
    async (_label, outcome, expected) => {
      mockFullSync.mockResolvedValueOnce(makeFullSyncResult(outcome));

      await renderSyncState();

      expect(mockToast.loading).toHaveBeenCalledWith(expect.any(String), { id: 'sync' });
      expect(lastSyncToastAction()).toBe(expected);
    },
  );

  const memberCases: [string, SyncResult | 'reject', string][] = [
    [
      'failed nicht leer',
      {
        succeeded: 0,
        failed: [{ memberName: 'Anna', error: 'HTTP 500' }],
        skippedNoFeed: 0,
        feedWarnings: [],
      },
      'error',
    ],
    [
      'feedWarnings nicht leer',
      { succeeded: 1, failed: [], skippedNoFeed: 0, feedWarnings: ['365-Cap erreicht'] },
      'warning',
    ],
    [
      'sauberes Ergebnis',
      { succeeded: 1, failed: [], skippedNoFeed: 0, feedWarnings: [] },
      'success',
    ],
    ['rejected invoke', 'reject', 'error'],
  ];

  it.each(memberCases)(
    'triggerMemberSync -- %s: kein stehender Lade-Toast',
    async (_label, outcome, expected) => {
      const { result } = await renderSyncState();
      clearToastMocks();
      if (outcome === 'reject') {
        mockMemberSync.mockRejectedValueOnce('Feed nicht erreichbar');
      } else {
        mockMemberSync.mockResolvedValueOnce(outcome);
      }

      await act(async () => {
        await result.current.triggerMemberSync(1);
      });

      expect(mockToast.loading).toHaveBeenCalledWith(expect.any(String), { id: 'sync' });
      expect(lastSyncToastAction()).toBe(expected);
    },
  );

  it('verspaetete full_sync_progress-/sync_progress-Events nach stillem fatalError-Lauf oeffnen keinen neuen Lade-Toast', async () => {
    mockFullSync.mockResolvedValueOnce(
      makeFullSyncResult({
        success: false,
        fatalError: 'iCloud-Import fehlgeschlagen: Zeitüberschreitung',
      }),
    );
    await renderSyncState();
    expect(lastSyncToastAction()).toBe('dismiss');

    const fullHandler = listenHandlers.get('full_sync_progress');
    const memberHandler = listenHandlers.get('sync_progress');
    expect(fullHandler).toBeDefined();
    expect(memberHandler).toBeDefined();
    const loadingBefore = mockToast.loading.mock.calls.length;

    act(() => {
      fullHandler?.({
        payload: { phase: 'feeds', label: 'Feeds werden synchronisiert…', done: 1, total: 2 },
      });
      memberHandler?.({ payload: { done: 1, total: 2, memberName: 'Anna' } });
    });

    expect(mockToast.loading.mock.calls.length).toBe(loadingBefore);
    expect(lastSyncToastAction()).toBe('dismiss');
  });
});

describe('useSyncState: Sync scheitert ganz', () => {
  // Beim Start steht daneben die Lademeldung mit demselben Fehler.
  it('nennt den Sync in der Meldung', async () => {
    const { result } = await renderSyncState();
    mockFullSync.mockRejectedValueOnce('Probe-Ausfall');
    await act(() => result.current.triggerFullSync(false));
    expect(mockToast.error).toHaveBeenCalledWith('Sync fehlgeschlagen: Probe-Ausfall', {
      id: 'sync',
      duration: Infinity,
    });
  });

  it('nennt den Feed-Sync eines Mitglieds in der Meldung', async () => {
    const { result } = await renderSyncState();
    mockMemberSync.mockRejectedValueOnce('Probe-Ausfall');
    await act(() => result.current.triggerMemberSync(1));
    expect(mockToast.error).toHaveBeenCalledWith('Feed-Sync fehlgeschlagen: Probe-Ausfall', {
      id: 'sync',
      duration: Infinity,
    });
  });
});

describe('useSyncState: Meldungen zu automatischen Absagen (W-2)', () => {
  const CANCELLED_TITLE = 'In BandCal abgesagt';
  const SKIPPED_TITLE = 'Termine nicht abgesagt';
  const cancelled = '„Sommerfest“ am 14.08.2027';
  const skipped = '„Clubabend“ am 03.09.2027 (das Original steht noch in iCloud)';
  const bothLists = { icloudAutoCancelled: [cancelled], icloudCancelSkipped: [skipped] };
  const titles = ['Alpha', 'Bravo', 'Charlie', 'Delta', 'Echo', 'Foxtrott', 'Golf'].map(
    (name) => `„${name}“ am 14.08.2027`,
  );

  beforeEach(() => {
    localStorage.clear();
    mockFullSync.mockReset();
    mockFullSync.mockResolvedValue(makeFullSyncResult());
    mockRepush.mockReset();
    mockRepush.mockResolvedValue(false);
    Object.values(mockToast).forEach((fn) => fn.mockReset());
    mockListen.mockReset();
    setDefaultListenImpl();
  });

  /** Alle Warn-Toasts mit diesem Titel. */
  function notices(title: string) {
    return mockToast.warning.mock.calls
      .filter((call) => call[0] === title)
      .map((call) => call[1] as { id?: string; description: React.ReactNode; duration: number });
  }

  /** Ein Voll-Sync mit diesem Ergebnis, vom Nutzer ausgelöst. */
  async function syncWith(overrides: Partial<FullSyncResult>) {
    const { result } = await renderSyncState();
    Object.values(mockToast).forEach((fn) => fn.mockClear());
    mockFullSync.mockResolvedValueOnce(makeFullSyncResult(overrides));
    await act(async () => {
      await result.current.triggerFullSync(false);
    });
  }

  const outcomes: [string, Partial<FullSyncResult>, string, string][] = [
    ['success', {}, 'success', 'success'],
    ['Teilfehler', { success: false, emailErrors: ['SMTP down'] }, 'warning', 'warning'],
    ['cancelled', { cancelled: true, success: false }, 'info', 'info'],
    ['fatalError', { fatalError: 'iCloud weg', success: false }, 'error', 'dismiss'],
  ];
  const matrix = outcomes.flatMap(([label, outcome, manualEnd, silentEnd]) => [
    { label, outcome, silent: false, end: manualEnd },
    { label, outcome, silent: true, end: silentEnd },
  ]);

  it.each(matrix)(
    '$label (stiller Start: $silent): jede Meldung genau einmal',
    async ({ outcome, silent, end }) => {
      const overrides = { ...outcome, ...bothLists };
      if (silent) {
        mockFullSync.mockResolvedValueOnce(makeFullSyncResult(overrides));
        await renderSyncState();
      } else {
        await syncWith(overrides);
      }

      expect(notices(CANCELLED_TITLE)).toHaveLength(1);
      expect(notices(CANCELLED_TITLE)[0].description).toContain(cancelled);
      expect(notices(SKIPPED_TITLE)).toHaveLength(1);
      expect(notices(SKIPPED_TITLE)[0].description).toContain(skipped);
      expect(lastSyncToastAction()).toBe(end);
      if (silent && end === 'dismiss') expect(mockToast.error).not.toHaveBeenCalled();
    },
  );

  it('die endgültige Absage kommt zuletzt und liegt damit obenauf', async () => {
    await syncWith(bothLists);

    const titles = mockToast.warning.mock.calls.map(([title]) => title as string);
    expect(titles).toContain(SKIPPED_TITLE);
    expect(titles.indexOf(CANCELLED_TITLE)).toBeGreaterThan(titles.indexOf(SKIPPED_TITLE));
  });

  it('ohne Absagen und Verschonte kommt keine der beiden Meldungen', async () => {
    await syncWith({});

    expect(notices(CANCELLED_TITLE)).toHaveLength(0);
    expect(notices(SKIPPED_TITLE)).toHaveLength(0);
  });

  it('zwei Läufe: die Absage-Meldung hat keine id, die andere immer dieselbe', async () => {
    const { result } = await renderSyncState();
    mockFullSync.mockResolvedValue(makeFullSyncResult(bothLists));

    await act(async () => {
      await result.current.triggerFullSync(false);
    });
    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(notices(CANCELLED_TITLE)).toHaveLength(2);
    for (const options of notices(CANCELLED_TITLE)) expect(options).not.toHaveProperty('id');
    expect(notices(SKIPPED_TITLE).map((options) => options.id)).toEqual([
      'icloud-cancel-skipped',
      'icloud-cancel-skipped',
    ]);
  });

  it('sieben Abgesagte stehen alle in einer rollbaren Liste', async () => {
    await syncWith({ icloudAutoCancelled: titles });

    const onPointerDown = vi.fn();
    const view = render(
      <div onPointerDown={onPointerDown}>{notices(CANCELLED_TITLE)[0].description}</div>,
    );
    for (const title of titles) expect(view.container).toHaveTextContent(title);
    expect(view.container).toHaveTextContent('lege ihn in BandCal neu an');

    const list = view.getByText(titles[0], { exact: false });
    expect(list).toHaveClass('max-h-[40vh]', 'overflow-y-auto');
    expect(list).toHaveAttribute('tabindex', '0');
    // Sonner beginnt bei pointerdown eine Wischgeste, die die Meldung schlösse.
    fireEvent.pointerDown(list);
    expect(onPointerDown).not.toHaveBeenCalled();
  });

  it('von sieben Verschonten werden fünf genannt, der Rest als Anzahl', async () => {
    await syncWith({ icloudCancelSkipped: titles });

    const { description } = notices(SKIPPED_TITLE)[0];
    for (const title of titles.slice(0, 5)) expect(description).toContain(title);
    for (const title of titles.slice(5)) expect(description).not.toContain(title);
    expect(description).toContain('… und 2 weitere');
  });
});
