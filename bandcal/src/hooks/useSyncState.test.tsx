import { describe, it, expect, vi, beforeEach } from 'vitest';
import { renderHook, act, waitFor } from '@testing-library/react';
import { SyncProvider, useSyncState } from '@/hooks/useSyncState';
import type { FullSyncResult } from '@/lib/api';

// Wave-0-Gap (02-03-PLAN.md Task 2): kein `.tsx`-Hook-Test mit Provider-Wrapper
// existiert bisher in diesem Repo. Muster fuer API-Mocking uebernommen aus
// useConflicts.test.ts, Muster fuer vi.mock('sonner') aus CalDavSection.test.tsx.

const LS_KEY = 'bandcal-last-sync-at';

// vi.mock factories are hoisted above the module body -- mock fns referenced
// inside them must be declared via vi.hoisted() so they exist by hoist-time.
const { mockFullSync, mockToast } = vi.hoisted(() => ({
  mockFullSync: vi.fn(),
  mockToast: {
    loading: vi.fn(),
    success: vi.fn(),
    warning: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
  },
}));

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      fullSync: (...args: unknown[]) => mockFullSync(...args) as Promise<unknown>,
    },
  };
});

vi.mock('sonner', () => ({
  toast: mockToast,
}));

// useSyncState only needs an unlisten stub -- the actual full_sync_progress
// handler capture is Plan 02-04's concern (per 02-03-PLAN.md read_first note).
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(() => Promise.resolve(() => undefined)),
}));

function makeFullSyncResult(overrides: Partial<FullSyncResult> = {}): FullSyncResult {
  return {
    feedsSucceeded: 0,
    feedsFailed: [],
    feedsSkippedNoFeed: 0,
    icloudSynced: 0,
    icloudDeleted: 0,
    eventsPushed: 0,
    blockersPushed: 0,
    blockersPulled: 0,
    icloudErrors: [],
    icloudSyncWarning: null,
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

describe('useSyncState (full_sync)', () => {
  beforeEach(() => {
    localStorage.clear();
    mockFullSync.mockReset();
    mockToast.loading.mockReset();
    mockToast.success.mockReset();
    mockToast.warning.mockReset();
    mockToast.error.mockReset();
    mockToast.info.mockReset();
    // Default: der stille Auto-Sync-Mount-Call resolved sauber und beeinflusst
    // die Assertions der Tests nicht (kein Fehler, kein Abbruch).
    mockFullSync.mockResolvedValue(makeFullSyncResult());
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

    await act(async () => {
      await result.current.triggerFullSync(false);
    });

    expect(localStorage.getItem(LS_KEY)).toBeNull();
    expect(mockToast.error).toHaveBeenCalled();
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
