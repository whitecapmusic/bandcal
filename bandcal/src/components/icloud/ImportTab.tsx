import { useState, useEffect, useCallback, useRef } from 'react';
import { List, Calendar, Send, AlertTriangle } from 'lucide-react';
import { api, type ICloudEvent, type ICloudChangeInfo } from '@/lib/api';
import { useSyncState } from '@/hooks/useSyncState';
import { reloadKeepingFocus, useReloadAfterSync } from '@/hooks/useReloadAfterSync';
import { LoadError } from '@/components/LoadError';
import { ICloudEmptyState } from './ICloudEmptyState';
import { ImportListView } from './ImportListView';
import { ImportCalendarView } from './ImportCalendarView';
import { cn } from '@/lib/utils';
import { showApiError } from '@/lib/errors';
import { loadErrorId } from '@/lib/loadErrorId';
import { useEventIdHidden } from '@/lib/pendingDeletes';

interface ImportTabProps {
  onForwardSingle: (event: ICloudEvent) => void;
  onForwardBatch: (events: ICloudEvent[]) => void;
  /** Register a refresh callback so the parent can trigger reload after forward */
  onRefresh?: (refreshFn: () => void) => void;
  /** Fester Platz für den Fokus, wenn ein Neuladen das fokussierte Element entfernt. */
  getFocusFallback: () => HTMLElement | null;
}

export function ImportTab({
  onForwardSingle,
  onForwardBatch,
  onRefresh,
  getFocusFallback,
}: ImportTabProps) {
  const [events, setEvents] = useState<ICloudEvent[]>([]);
  const [selectedIds, setSelectedIds] = useState<Set<number>>(new Set());
  const [subView, setSubView] = useState<'list' | 'calendar'>('list');
  const [loading, setLoading] = useState(true);
  const [connected, setConnected] = useState<boolean | null>(null);
  const [calendarName, setCalendarName] = useState<string>('');
  const [changeMap, setChangeMap] = useState<Map<number, ICloudChangeInfo>>(new Map());

  const { caldavSyncError } = useSyncState();
  const isEventIdHidden = useEventIdHidden();
  // D-40: Die Quelle eines ausgeblendeten Termins erscheint nirgends und ist nicht weiterleitbar.
  const visibleEvents = events.filter(
    (e) => e.forwardedEventId === null || !isEventIdHidden(e.forwardedEventId),
  );

  // Nur die neueste Antwort gilt. Nach dem ersten Erfolg behält der Reiter bei Fehlern
  // seinen Stand, außer er war verbunden und leer (D-22).
  const loadGenRef = useRef(0);
  const hasLoadedRef = useRef(false);
  const loadedEmptyRef = useRef(false);
  const [loadFailed, setLoadFailed] = useState(false);

  // `silent` (nach einem Sync): ohne Skelett, damit Ansicht, Monat und Auswahl bleiben.
  const loadData = useCallback(async ({ silent = false }: { silent?: boolean } = {}) => {
    const myGen = ++loadGenRef.current;
    if (!silent) {
      setLoading(true);
      // Clear selection on reload: events may have been forwarded externally,
      // members removed, etc. Stale selectedIds + already-forwarded events
      // could otherwise cause double-forwards (MED-023).
      setSelectedIds(new Set());
    }
    try {
      const settings = await api.getSettings();
      const isConnected = settings.caldav_connected === 1;
      let icloudEvents: ICloudEvent[] = [];
      // `null` = Prüfung gescheitert, der bisherige Stand bleibt.
      let changes: Map<number, ICloudChangeInfo> | null = new Map();

      if (isConnected) {
        icloudEvents = await api.listIcloudEvents();

        // Load change detection info for forwarded events
        try {
          for (const change of await api.checkIcloudChanges()) {
            changes.set(change.icloudEventId, change);
          }
        } catch (err) {
          if (myGen !== loadGenRef.current) return;
          showApiError(err, 'iCloud-Änderungen konnten nicht geprüft werden', {
            id: loadErrorId(err),
          });
          changes = null;
        }
      }

      if (myGen !== loadGenRef.current) return;
      hasLoadedRef.current = true;
      loadedEmptyRef.current = isConnected && icloudEvents.length === 0;
      setLoadFailed(false);
      setConnected(isConnected);
      setCalendarName(settings.caldav_calendar_name || '');
      setEvents(icloudEvents);
      if (changes) setChangeMap(changes);
      // MED-023: Ausgewählt bleibt nur, was noch da und nicht weitergeleitet ist.
      const selectable = new Set(
        icloudEvents.filter((e) => e.forwardedEventId === null).map((e) => e.id),
      );
      setSelectedIds((prev) => new Set([...prev].filter((id) => selectable.has(id))));
    } catch (err) {
      if (myGen !== loadGenRef.current) return;
      showApiError(err, 'iCloud-Daten konnten nicht geladen werden', { id: loadErrorId(err) });
      if (!hasLoadedRef.current || loadedEmptyRef.current) setLoadFailed(true);
    } finally {
      if (myGen === loadGenRef.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadData();
  }, [loadData]);

  useReloadAfterSync(() => loadData({ silent: true }), getFocusFallback);

  // Register refresh callback so parent can trigger reload after forward
  useEffect(() => {
    if (onRefresh) {
      onRefresh(() => {
        void loadData();
        setSelectedIds(new Set());
      });
    }
  }, [onRefresh, loadData]);

  function handleToggleSelect(id: number) {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) {
        next.delete(id);
      } else {
        next.add(id);
      }
      return next;
    });
  }

  function handleSelectAll() {
    const selectableIds = visibleEvents.filter((e) => e.forwardedEventId === null).map((e) => e.id);
    setSelectedIds(new Set(selectableIds));
  }

  function handleDeselectAll() {
    setSelectedIds(new Set());
  }

  function handleForwardBatch() {
    // Defense-in-depth: filter on forwardedEventId === null even though
    // handleSelectAll already enforces this. A delayed reload (selectedIds
    // can briefly include now-forwarded events) would otherwise create
    // duplicate BandCal-Termine.
    const selectedEvents = visibleEvents.filter(
      (e) => selectedIds.has(e.id) && e.forwardedEventId === null,
    );
    if (selectedEvents.length > 0) {
      onForwardBatch(selectedEvents);
    }
  }

  // Loading skeleton
  if (loading) {
    return (
      <div className="flex flex-col gap-3 animate-pulse">
        {[...Array<unknown>(5)].map((_, i) => (
          <div key={i} className="h-14 bg-muted rounded-lg" />
        ))}
      </div>
    );
  }

  if (loadFailed) {
    return (
      <LoadError
        message="iCloud-Termine konnten nicht geladen werden."
        onRetry={() => void reloadKeepingFocus(() => loadData({ silent: true }), getFocusFallback)}
      />
    );
  }

  // Not connected
  if (connected === false) {
    return <ICloudEmptyState variant="not-connected" />;
  }

  // Connected but no events
  if (visibleEvents.length === 0) {
    return <ICloudEmptyState variant="empty-calendar" calendarName={calendarName} />;
  }

  return (
    <div className="flex flex-col gap-3 flex-1 min-h-0">
      {/* Header: calendar name, sub-view toggle, selection info, forward button */}
      <div className="flex items-center justify-between flex-wrap gap-2">
        <div className="flex items-center gap-3">
          <span className="text-sm text-muted-foreground">
            iCloud-Kalender: <span className="font-medium text-foreground">{calendarName}</span>
          </span>
          {caldavSyncError && (
            <span className="inline-flex items-center gap-1 text-xs text-amber-500 font-medium">
              <AlertTriangle size={12} />
              Sync-Fehler
            </span>
          )}
        </div>

        <div className="flex items-center gap-2">
          {/* Sub-view toggle (Liste/Kalender) */}
          <div className="flex items-center gap-1 bg-muted rounded-lg p-1">
            <button
              type="button"
              onClick={() => setSubView('list')}
              className={cn(
                'inline-flex items-center gap-1.5 px-3 py-1 rounded-md text-xs font-medium transition-colors',
                subView === 'list'
                  ? 'bg-card text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <List size={12} />
              Liste
            </button>
            <button
              type="button"
              onClick={() => setSubView('calendar')}
              className={cn(
                'inline-flex items-center gap-1.5 px-3 py-1 rounded-md text-xs font-medium transition-colors',
                subView === 'calendar'
                  ? 'bg-card text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <Calendar size={12} />
              Kalender
            </button>
          </div>

          {/* Selection count + forward button */}
          {selectedIds.size > 0 && (
            <div className="flex items-center gap-2">
              <span className="text-xs font-medium text-muted-foreground">
                {selectedIds.size} ausgewählt
              </span>
              <button
                type="button"
                onClick={handleForwardBatch}
                className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-md bg-primary text-primary-foreground text-xs font-medium hover:bg-primary/90 transition-colors"
              >
                <Send size={12} />
                Weiterleiten
              </button>
            </div>
          )}
        </div>
      </div>

      {/* Sub-view content */}
      <div className="flex-1 min-h-0 relative">
        {subView === 'list' ? (
          <ImportListView
            events={visibleEvents}
            selectedIds={selectedIds}
            onToggleSelect={handleToggleSelect}
            onSelectAll={handleSelectAll}
            onDeselectAll={handleDeselectAll}
            onForwardSingle={onForwardSingle}
            changeMap={changeMap}
          />
        ) : (
          <ImportCalendarView
            events={visibleEvents}
            selectedIds={selectedIds}
            onToggleSelect={handleToggleSelect}
            onForwardSingle={onForwardSingle}
            changeMap={changeMap}
          />
        )}

        {/* Floating batch action bar */}
        {selectedIds.size > 0 && (
          <div className="absolute bottom-4 left-1/2 -translate-x-1/2 flex items-center gap-3 px-4 py-2.5 rounded-lg border border-border bg-card shadow-lg z-10">
            <span className="text-sm font-medium">{selectedIds.size} Termine ausgewählt</span>
            <button
              type="button"
              onClick={handleForwardBatch}
              className="inline-flex items-center gap-1.5 px-4 py-1.5 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
            >
              <Send size={14} />
              Weiterleiten
            </button>
            <button
              type="button"
              onClick={handleDeselectAll}
              className="px-3 py-1.5 rounded-md border border-border text-sm hover:bg-muted transition-colors"
            >
              Auswahl aufheben
            </button>
          </div>
        )}
      </div>
    </div>
  );
}
