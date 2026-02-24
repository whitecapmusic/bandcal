import { createContext, useContext, useEffect, useRef, useState } from 'react';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import { api, type SyncProgress, type SyncResult } from '../lib/api';

interface SyncState {
  isSyncing: boolean;
  lastSyncAt: string | null; // ISO string
  triggerSync: () => Promise<void>;
  triggerMemberSync: (memberId: number) => Promise<void>;
  cancel: () => void;
}

const SyncContext = createContext<SyncState | null>(null);

const LS_KEY = 'bandcal-last-sync-at';

function formatSyncResult(result: SyncResult): { message: string; description?: string } {
  const total = result.succeeded + result.failed.length + result.skippedNoFeed;
  let message = `${result.succeeded} von ${total} Feeds erfolgreich`;
  const parts: string[] = [];

  if (result.failed.length > 0) {
    const failList = result.failed
      .map((f) => `${f.memberName} (${f.error})`)
      .join(', ');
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
  const [lastSyncAt, setLastSyncAt] = useState<string | null>(() => {
    try {
      return localStorage.getItem(LS_KEY);
    } catch {
      return null;
    }
  });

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

  async function triggerSync(): Promise<void> {
    if (isSyncing) return;
    setIsSyncing(true);
    toast.loading('Feeds werden synchronisiert...', { id: 'sync' });
    try {
      const result: SyncResult = await api.syncAllFeeds();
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
    }
  }

  async function triggerMemberSync(memberId: number): Promise<void> {
    if (isSyncing) return;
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
    }
  }

  function cancel(): void {
    api.cancelSync().catch(console.error);
    toast.info('Sync wird abgebrochen...', { id: 'sync', duration: 3000 });
  }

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
    triggerSync();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  return (
    <SyncContext.Provider value={{ isSyncing, lastSyncAt, triggerSync, triggerMemberSync, cancel }}>
      {children}
    </SyncContext.Provider>
  );
}

export function useSyncState(): SyncState {
  const ctx = useContext(SyncContext);
  if (!ctx) {
    throw new Error('useSyncState must be used inside SyncProvider');
  }
  return ctx;
}
