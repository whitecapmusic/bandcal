import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import {
  api,
  type SyncProgress,
  type SyncResult,
  type SyncCaldavResult,
  type PushCaldavResult,
  type SyncAndNotifyResult,
} from '../lib/api';
import { showApiError } from '@/lib/errors';

interface SyncState {
  isSyncing: boolean;
  lastSyncAt: string | null; // ISO string
  caldavSyncError: string | null;
  triggerSync: () => Promise<void>;
  triggerSyncAndNotify: () => Promise<void>;
  triggerMemberSync: (memberId: number) => Promise<void>;
  cancel: () => void;
}

const SyncContext = createContext<SyncState | null>(null);

const LS_KEY = 'bandcal-last-sync-at';

function formatSyncResult(result: SyncResult): { message: string; description?: string } {
  const total = result.succeeded + result.failed.length + result.skippedNoFeed;
  const message = `${result.succeeded} von ${total} Feeds erfolgreich`;
  const parts: string[] = [];

  if (result.failed.length > 0) {
    const failList = result.failed.map((f) => `${f.memberName} (${f.error})`).join(', ');
    parts.push(`Fehlgeschlagen: ${failList}`);
  }

  if (result.skippedNoFeed > 0) {
    parts.push(`${result.skippedNoFeed} Mitglieder ohne Feed-URL übersprungen`);
  }

  return {
    message,
    description: parts.length > 0 ? parts.join('\n') : undefined,
  };
}

export function SyncProvider({ children }: { children: React.ReactNode }) {
  const [isSyncing, setIsSyncing] = useState(false);
  // FE-H03: synchronous concurrency guard. `isSyncing` state is async/batched,
  // so a rapid double-click can let two calls both observe isSyncing === false.
  // The ref is read+written synchronously, so the second call returns early.
  const isSyncingRef = useRef(false);
  const [lastSyncAt, setLastSyncAt] = useState<string | null>(() => {
    try {
      return localStorage.getItem(LS_KEY);
    } catch {
      return null;
    }
  });

  // CalDAV sync error state (for badge in Import tab, per locked decision)
  const [caldavSyncError, setCaldavSyncError] = useState<string | null>(null);

  // Track whether auto-sync on mount has already been triggered
  const autoSyncFired = useRef(false);

  function persistLastSync(iso: string) {
    setLastSyncAt(iso);
    try {
      localStorage.setItem(LS_KEY, iso);
    } catch {
      // ignore
    }
  }

  const triggerSync = useCallback(async (): Promise<void> => {
    if (isSyncingRef.current) return;
    isSyncingRef.current = true;
    setIsSyncing(true);
    setCaldavSyncError(null);
    toast.loading('Feeds werden synchronisiert...', { id: 'sync' });
    try {
      const result: SyncResult = await api.syncAllFeeds();

      // Sync iCloud CalDAV if connected
      let caldavResult: SyncCaldavResult | null = null;
      let eventPushResult: PushCaldavResult | null = null;
      let blockerPushResult: PushCaldavResult | null = null;
      let blockerPullResult: SyncCaldavResult | null = null;

      // Load settings separately from the CalDAV try/catch — a settings load
      // failure should not be labelled as 'iCloud-Sync fehlgeschlagen'.
      let settings: Awaited<ReturnType<typeof api.getSettings>> | null = null;
      try {
        settings = await api.getSettings();
      } catch (err) {
        const errStr =
          typeof err === 'string' ? err : err instanceof Error ? err.message : String(err);
        console.error('[BandCal] Failed to load settings for sync:', errStr);
        setCaldavSyncError(`Einstellungen konnten nicht geladen werden: ${errStr}`);
      }

      try {
        if (settings?.caldav_connected) {
          const pushErrors: string[] = [];
          toast.loading('iCloud-Kalender wird synchronisiert...', { id: 'sync' });
          caldavResult = await api.syncCaldav();

          // Push events to iCloud
          try {
            eventPushResult = await api.pushEventsToCaldav();
          } catch (err) {
            const errStr =
              typeof err === 'string' ? err : err instanceof Error ? err.message : String(err);
            pushErrors.push(`Event-Push: ${errStr}`);
            console.error('[BandCal] CalDAV event push error:', errStr);
          }

          // Push blockers to iCloud
          try {
            blockerPushResult = await api.pushBlockersToCaldav();
          } catch (err) {
            const errStr =
              typeof err === 'string' ? err : err instanceof Error ? err.message : String(err);
            pushErrors.push(`Blocker-Push: ${errStr}`);
            console.error('[BandCal] CalDAV blocker push error:', errStr);
          }

          // Pull blockers from iCloud blocker calendar
          if (settings.caldav_blocker_calendar_path) {
            try {
              blockerPullResult = await api.syncCaldavBlockers();
            } catch (err) {
              const errStr =
                typeof err === 'string' ? err : err instanceof Error ? err.message : String(err);
              pushErrors.push(`Blocker-Pull: ${errStr}`);
              console.error('[BandCal] CalDAV blocker pull error:', errStr);
            }
          }

          // Show push/pull errors as warning toast (separate from main sync toast)
          if (pushErrors.length > 0) {
            toast.warning('CalDAV-Sync teilweise fehlgeschlagen', {
              description: pushErrors.join('\n'),
              duration: 10000,
            });
          }

          // D-09 (CAL-03): surface a suspended deletion-detection run as its
          // own warning toast, same pattern/duration as the push/pull warning.
          const syncWarnings = [caldavResult?.syncWarning, blockerPullResult?.syncWarning].filter(
            (w): w is string => !!w,
          );
          if (syncWarnings.length > 0) {
            toast.warning('CalDAV-Sync: Lösch-Erkennung ausgesetzt', {
              description: syncWarnings.join('\n'),
              duration: 10000,
            });
          }
        }
      } catch (err) {
        // Sync-Fehler beim App-Start: kein Toast (per locked decision)
        // Only log, set state flag for Import Tab badge
        const errMsg = typeof err === 'string' ? err : 'iCloud-Sync fehlgeschlagen';
        console.error('[BandCal] CalDAV sync error:', errMsg);
        setCaldavSyncError(errMsg);
      }

      // D-14/D-15 (Phase 14): if ANY CalDAV leg was cancelled by the user,
      // surface a dedicated German info toast and skip the normal success/error toast.
      const wasCancelled =
        caldavResult?.cancelled === true ||
        eventPushResult?.cancelled === true ||
        blockerPushResult?.cancelled === true ||
        blockerPullResult?.cancelled === true;

      if (wasCancelled) {
        console.info('[BandCal] CalDAV sync cancelled by user');
        toast.info('Sync abgebrochen', { id: 'sync', duration: 4000 });
        persistLastSync(new Date().toISOString());
        return;
      }

      const { message, description } = formatSyncResult(result);
      const hasErrors = result.failed.length > 0;

      // Build combined message including CalDAV results
      let combinedMessage = message;
      if (caldavResult && caldavResult.synced > 0) {
        combinedMessage += ` + ${caldavResult.synced} iCloud-Termine`;
      }
      if (blockerPullResult && blockerPullResult.synced > 0) {
        combinedMessage += ` + ${blockerPullResult.synced} Blocker importiert`;
      }
      const totalPushed = (eventPushResult?.pushed ?? 0) + (blockerPushResult?.pushed ?? 0);
      if (totalPushed > 0) {
        combinedMessage += ` + ${totalPushed} gepusht`;
      }

      if (hasErrors) {
        toast.error(combinedMessage, {
          id: 'sync',
          description,
          duration: Infinity,
        });
      } else {
        toast.success(combinedMessage, {
          id: 'sync',
          description,
          duration: 5000,
        });
      }
      persistLastSync(new Date().toISOString());
    } catch (err) {
      const msg = typeof err === 'string' ? err : 'Feed-Sync fehlgeschlagen';
      toast.error(msg, { id: 'sync', duration: Infinity });
    } finally {
      setIsSyncing(false);
      isSyncingRef.current = false;
    }
  }, []);

  const triggerSyncAndNotify = useCallback(async (): Promise<void> => {
    if (isSyncingRef.current) return;
    isSyncingRef.current = true;
    setIsSyncing(true);
    setCaldavSyncError(null);
    toast.loading('Synchronisierung und E-Mail-Versand...', { id: 'sync' });
    try {
      // First sync member feeds (same as triggerSync)
      const feedResult: SyncResult = await api.syncAllFeeds();

      // Then run combined CalDAV sync + email notifications
      const result: SyncAndNotifyResult = await api.syncAndNotify();

      // D-14/D-15 (Phase 14): if sync-and-notify was cancelled by user,
      // surface dedicated German info toast and skip normal success/error branch.
      if (result.cancelled === true) {
        console.info('[BandCal] Sync-and-Notify cancelled by user');
        toast.info('Sync abgebrochen', { id: 'sync', duration: 4000 });
        persistLastSync(new Date().toISOString());
        return;
      }

      const cancelEmails = result.cancelEmailsSent ?? 0;
      const totalEmails = result.newEmailsSent + result.updateEmailsSent + cancelEmails;
      let message = `${result.synced} Termine synchronisiert, ${totalEmails} E-Mails versendet`;
      const parts: string[] = [];
      if (result.newEmailsSent > 0) parts.push(`${result.newEmailsSent} neue`);
      if (result.updateEmailsSent > 0) parts.push(`${result.updateEmailsSent} Update`);
      if (cancelEmails > 0) parts.push(`${cancelEmails} Absage`);
      if (parts.length > 1) {
        message = `${result.synced} Termine synchronisiert, ${parts.join(' + ')}-E-Mails versendet`;
      }

      if (result.emailErrors.length > 0) {
        toast.error(message, {
          id: 'sync',
          description: result.emailErrors.join('\n'),
          duration: Infinity,
        });
      } else {
        toast.success(message, {
          id: 'sync',
          duration: 5000,
        });
      }

      // Show sync errors as warning (separate from email errors)
      if (result.syncErrors.length > 0) {
        toast.warning('CalDAV-Sync teilweise fehlgeschlagen', {
          description: result.syncErrors.join('\n'),
          duration: 10000,
        });
      }

      // FE-H02: surface failed member feeds (previously the syncAllFeeds result
      // was discarded). Mirror the triggerSync reporting via formatSyncResult.
      if (feedResult.failed.length > 0) {
        const { description } = formatSyncResult(feedResult);
        toast.warning('Feed-Sync teilweise fehlgeschlagen', {
          description,
          duration: 10000,
        });
      }

      persistLastSync(new Date().toISOString());
    } catch (err) {
      const msg = typeof err === 'string' ? err : 'Sync & E-Mail-Versand fehlgeschlagen';
      toast.error(msg, { id: 'sync', duration: Infinity });
    } finally {
      setIsSyncing(false);
      isSyncingRef.current = false;
    }
  }, []);

  const triggerMemberSync = useCallback(async (memberId: number): Promise<void> => {
    if (isSyncingRef.current) return;
    isSyncingRef.current = true;
    setIsSyncing(true);
    toast.loading('Feeds werden synchronisiert...', { id: 'sync' });
    try {
      const result: SyncResult = await api.syncSingleMemberFeed(memberId);
      const { message, description } = formatSyncResult(result);
      const hasErrors = result.failed.length > 0;
      if (hasErrors) {
        toast.error(message, {
          id: 'sync',
          description,
          duration: Infinity,
        });
      } else {
        toast.success(message, {
          id: 'sync',
          description,
          duration: 5000,
        });
      }
      persistLastSync(new Date().toISOString());
    } catch (err) {
      const msg = typeof err === 'string' ? err : 'Feed-Sync fehlgeschlagen';
      toast.error(msg, { id: 'sync', duration: Infinity });
    } finally {
      setIsSyncing(false);
      isSyncingRef.current = false;
    }
  }, []);

  const cancel = useCallback((): void => {
    api.cancelSync().catch((err) => showApiError(err, 'Sync konnte nicht abgebrochen werden'));
    toast.info('Sync wird abgebrochen...', { id: 'sync', duration: 3000 });
  }, []);

  // Tauri event listener for live sync progress updates
  useEffect(() => {
    let unlisten: UnlistenFn | null = null;

    listen<SyncProgress>('sync_progress', (event) => {
      const { done, total, memberName } = event.payload;
      toast.loading(`${done}/${total} Feeds synchronisiert... (${memberName})`, { id: 'sync' });
    })
      .then((fn) => {
        unlisten = fn;
      })
      .catch(console.error);

    return () => {
      if (unlisten) unlisten();
    };
  }, []);

  // Auto-sync on app start (once)
  useEffect(() => {
    if (autoSyncFired.current) return;
    autoSyncFired.current = true;
    void triggerSync();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const contextValue = useMemo(
    () => ({
      isSyncing,
      lastSyncAt,
      caldavSyncError,
      triggerSync,
      triggerSyncAndNotify,
      triggerMemberSync,
      cancel,
    }),
    [
      isSyncing,
      lastSyncAt,
      caldavSyncError,
      triggerSync,
      triggerSyncAndNotify,
      triggerMemberSync,
      cancel,
    ],
  );

  return <SyncContext.Provider value={contextValue}>{children}</SyncContext.Provider>;
}

export function useSyncState(): SyncState {
  const ctx = useContext(SyncContext);
  if (!ctx) {
    throw new Error('useSyncState must be used inside SyncProvider');
  }
  return ctx;
}
