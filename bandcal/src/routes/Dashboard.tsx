import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useNavigate } from 'react-router';
import { format } from 'date-fns';
import { parseLocalISO } from '@/lib/dates';
import { de } from 'date-fns/locale';
import {
  Calendar,
  CircleCheck,
  CircleDashed,
  CircleX,
  Handshake,
  Plus,
  TriangleAlert,
} from 'lucide-react';
import {
  api,
  type BandEvent,
  type DashboardStats,
  type EventConflict,
  EVENT_TYPE_COLORS,
  STATUS_LABELS,
  getStatusColor,
} from '@/lib/api';
import { ConflictBadge } from '@/components/events/ConflictBadge';
import { useTheme } from '@/hooks/useTheme';
import { showApiError } from '@/lib/errors';
import { reloadKeepingFocus, useReloadAfterSync } from '@/hooks/useReloadAfterSync';
import { loadErrorId } from '@/lib/loadErrorId';
import { useEventHidden } from '@/lib/pendingDeletes';
import { LoadError } from '@/components/LoadError';

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

function formatEventDate(isoString: string): string {
  // [FE-BUG-04 / D-10] Render-Pfad: Fallback statt White-Screen bei korruptem ISO.
  try {
    const d = parseLocalISO(isoString);
    return format(d, 'EEE, d. MMM yyyy, HH:mm', { locale: de });
  } catch {
    return 'Datum ungültig';
  }
}

// Die fünf nächsten: ohne abgesagte, nur künftige, aufsteigend sortiert.
function nextEvents(events: BandEvent[]): BandEvent[] {
  const now = new Date();
  return events
    .filter((e) => {
      if (e.status === 'CANCELLED') return false;
      // [FE-BUG-04 / D-10] Render-Pfad: kaputtes start_at → Event nicht filtern.
      try {
        return parseLocalISO(e.start_at) > now;
      } catch {
        return false;
      }
    })
    .sort((a, b) => {
      // [FE-BUG-04 / D-10] Render-Pfad: kaputtes ISO → ans Ende sortieren.
      try {
        return parseLocalISO(a.start_at).getTime() - parseLocalISO(b.start_at).getTime();
      } catch {
        return 0;
      }
    })
    .slice(0, 5);
}

// Dieselben Regeln wie `get_dashboard_stats` (conflicts.rs): „Gesamt“ zählt jeden Termin.
function countStats(events: BandEvent[]): DashboardStats {
  const count = (status: BandEvent['status']) => events.filter((e) => e.status === status).length;
  return {
    total: events.length,
    options: count('TENTATIVE'),
    negotiating: count('NEGOTIATING'),
    confirmed: count('CONFIRMED'),
    cancelled: count('CANCELLED'),
  };
}

// ---------------------------------------------------------------------------
// Skeleton loader sub-components
// ---------------------------------------------------------------------------

function StatsSkeleton() {
  return (
    <div className="grid grid-cols-2 lg:grid-cols-5 gap-4">
      {Array.from({ length: 5 }).map((_, i) => (
        <div key={i} className="h-24 rounded-lg bg-muted animate-pulse" />
      ))}
    </div>
  );
}

function UpcomingEventsSkeleton() {
  return (
    <div className="space-y-3">
      {Array.from({ length: 5 }).map((_, i) => (
        <div key={i} className="h-16 rounded-lg bg-muted animate-pulse" />
      ))}
    </div>
  );
}

// ---------------------------------------------------------------------------
// Stats Card
// ---------------------------------------------------------------------------

interface StatsCardProps {
  label: string;
  value: number;
  icon: React.ReactNode;
  color?: string;
}

function StatsCard({ label, value, icon, color }: StatsCardProps) {
  return (
    <div className="rounded-lg border border-border bg-card p-4 shadow-sm">
      <div className="flex items-center justify-between mb-2">
        <span className="text-sm text-muted-foreground font-medium">{label}</span>
        <span style={color ? { color } : undefined}>{icon}</span>
      </div>
      <p className="text-3xl font-bold text-foreground">{value}</p>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Main Dashboard component
// ---------------------------------------------------------------------------

export default function Dashboard() {
  const navigate = useNavigate();

  const [loading, setLoading] = useState(true);
  const [stats, setStats] = useState<DashboardStats | null>(null);
  const [conflictMap, setConflictMap] = useState<Map<number, EventConflict[]>>(new Map());
  // `null` = noch nie geladen. Ausgeblendete Termine (D-07) stehen hier noch drin.
  const [allEvents, setAllEvents] = useState<BandEvent[] | null>(null);
  const { theme } = useTheme();
  const isDark = theme === 'dark';

  const isMounted = useRef(true);
  // Nur die neueste Antwort gilt. Ein Neuladen nach Sync darf ein laufendes überholen.
  const loadSeqRef = useRef(0);
  const inFlightRef = useRef(0);
  const newEventButtonRef = useRef<HTMLButtonElement>(null);
  // Ob das letzte Laden der Liste gescheitert ist (D-22): Dann ist „leer“ nur geraten.
  const [listFailed, setListFailed] = useState(false);
  const isHidden = useEventHidden();
  const [sawHidden, setSawHidden] = useState(false);

  const loadDashboard = useCallback(async () => {
    const myId = ++loadSeqRef.current;
    const isStale = () => !isMounted.current || myId !== loadSeqRef.current;
    inFlightRef.current += 1;
    try {
      // [PERF-02] Stats und Events sind unabhaengig -> beide Calls sofort starten
      // (Wartezeit = max statt Summe). Jeder behaelt seinen eigenen try/catch, damit
      // ein Fehler den anderen nicht blockiert. Die No-op-Handler markieren die
      // Promises als behandelt, falls eines ablehnt, waehrend das andere noch awaited wird.
      const statsP = api.getDashboardStats();
      const eventsP = api.listEvents();
      statsP.catch(() => undefined);
      eventsP.catch(() => undefined);

      // `null` = gescheitert, der bisherige Stand bleibt stehen.
      let statsResult: DashboardStats | null = null;
      let events: BandEvent[] | null = null;

      try {
        statsResult = await statsP;
      } catch (err) {
        if (!isStale()) {
          showApiError(err, 'Dashboard-Statistiken konnten nicht geladen werden', {
            id: loadErrorId(err),
          });
        }
      }

      try {
        events = await eventsP;
      } catch (err) {
        if (!isStale()) {
          showApiError(err, 'Termine konnten nicht geladen werden', { id: loadErrorId(err) });
        }
      }

      if (isStale()) return;
      if (statsResult) setStats(statsResult);
      setListFailed(!events);
      if (!events) return;

      // Zahlen und Termine im selben Schritt, vor der Konfliktabfrage: Sonst widerspräche
      // die neue Zahl bis zu deren Antwort der alten Liste.
      setAllEvents(events);

      // Fetch conflicts for ALL event IDs (including past/cancelled)
      const allEventIds = events.map((e) => e.id);
      let conflicts: EventConflict[] | null = [];
      if (allEventIds.length > 0) {
        try {
          conflicts = await api.getConflictsForEvents(allEventIds);
        } catch (err) {
          if (!isStale()) {
            showApiError(err, 'Konflikte konnten nicht geladen werden', { id: loadErrorId(err) });
          }
          conflicts = null;
        }
      }

      if (isStale()) return;

      if (conflicts) {
        // Build conflict map: eventId → EventConflict[]
        const cMap = new Map<number, EventConflict[]>();
        for (const c of conflicts) {
          const existing = cMap.get(c.eventId) ?? [];
          existing.push(c);
          cMap.set(c.eventId, existing);
        }
        setConflictMap(cMap);
      }
    } catch (err) {
      if (!isStale()) {
        showApiError(err, 'Dashboard konnte nicht geladen werden', { id: loadErrorId(err) });
      }
    } finally {
      inFlightRef.current -= 1;
      if (!isStale()) setLoading(false);
    }
  }, []);

  useEffect(() => {
    isMounted.current = true;

    // Initial load
    void loadDashboard();

    // 30-second polling, a failed load keeps the shown data. Skip the tick while a load
    // is still in flight, sonst überholt jeder Takt den vorigen.
    const intervalId = setInterval(() => {
      if (inFlightRef.current === 0) void loadDashboard();
    }, 30_000);

    return () => {
      isMounted.current = false;
      clearInterval(intervalId);
    };
  }, [loadDashboard]);

  useReloadAfterSync(loadDashboard, () => newEventButtonRef.current);

  // Erst beim Anzeigen filtern: So rückt der nächste Termin nach, und jedes Neuladen, das
  // den Termin noch liefert, bleibt ohne Wirkung.
  const visibleEvents = useMemo(
    () => (allEvents ?? []).filter((e) => !isHidden(e)),
    [allEvents, isHidden],
  );
  const upcomingEvents = useMemo(() => nextEvents(visibleEvents), [visibleEvents]);

  // All non-cancelled events that have at least one conflict (CANCELLED events keep
  // their old conflict records but should not be surfaced here — they are no longer
  // actionable).
  const allConflictEvents = useMemo(
    () =>
      visibleEvents.filter(
        (e) => e.status !== 'CANCELLED' && (conflictMap.get(e.id)?.length ?? 0) > 0,
      ),
    [visibleEvents, conflictMap],
  );

  // Sobald einmal ein Termin ausgeblendet war, kommen die Zahlen aus der Liste: Statistik
  // und Liste laden getrennt und dürfen sich während und nach der Frist nicht widersprechen.
  const hasHidden = visibleEvents.length < (allEvents?.length ?? 0);
  if (hasHidden && !sawHidden) setSawHidden(true);
  const shownStats = hasHidden || sawHidden ? countStats(visibleEvents) : stats;

  // ---------------------------------------------------------------------------
  // Empty state (no events at all)
  // ---------------------------------------------------------------------------

  if (!loading && !listFailed && allEvents !== null && visibleEvents.length === 0) {
    return (
      <div className="page-enter p-8 flex flex-col items-center justify-center min-h-[60vh] text-center">
        <Calendar className="size-16 text-muted-foreground mb-4" />
        <h1 className="text-2xl font-bold text-foreground mb-2">Willkommen bei BandCal!</h1>
        <p className="text-muted-foreground text-base mb-6 max-w-sm">
          Erstelle deinen ersten Termin, um loszulegen.
        </p>
        <button
          ref={newEventButtonRef}
          type="button"
          onClick={() => navigate('/events?new=true')}
          className="inline-flex items-center gap-2 px-6 py-3 rounded-lg bg-primary text-primary-foreground font-semibold hover:bg-primary/90 transition-colors"
        >
          <Plus size={18} />
          Neuer Termin erstellen
        </button>
      </div>
    );
  }

  // ---------------------------------------------------------------------------
  // Skeleton state
  // ---------------------------------------------------------------------------

  if (loading) {
    return (
      <div className="page-enter p-8 space-y-8">
        {/* Header skeleton */}
        <div className="flex items-center justify-between">
          <div className="h-8 w-40 rounded bg-muted animate-pulse" />
          <div className="flex gap-2">
            <div className="h-9 w-32 rounded bg-muted animate-pulse" />
            <div className="h-9 w-32 rounded bg-muted animate-pulse" />
          </div>
        </div>
        <StatsSkeleton />
        <UpcomingEventsSkeleton />
      </div>
    );
  }

  // ---------------------------------------------------------------------------
  // Full dashboard
  // ---------------------------------------------------------------------------

  return (
    <div className="page-enter p-8 space-y-8">
      {/* Page header with quick actions */}
      <div className="flex items-center justify-between">
        <div>
          <h1 className="text-3xl font-bold text-foreground">Dashboard</h1>
          <p className="text-muted-foreground text-sm mt-1">
            Übersicht aller Bandtermine und Konflikte
          </p>
        </div>
        <button
          ref={newEventButtonRef}
          type="button"
          onClick={() => navigate('/events?new=true')}
          className="inline-flex items-center gap-1.5 px-4 py-2 rounded-md border border-border text-sm font-medium hover:bg-muted transition-colors"
        >
          <Plus size={15} />
          Neuer Termin
        </button>
      </div>

      {/* Stats cards */}
      {shownStats && (
        <div className="grid grid-cols-2 lg:grid-cols-5 gap-4">
          <StatsCard label="Gesamt" value={shownStats.total} icon={<Calendar size={18} />} />
          <StatsCard
            label="Optionen"
            value={shownStats.options}
            icon={<CircleDashed size={18} />}
            color="#16A34A"
          />
          <StatsCard
            label="Vertrag"
            value={shownStats.negotiating}
            icon={<Handshake size={18} />}
            color="#CA8A04"
          />
          <StatsCard
            label="Bestätigt"
            value={shownStats.confirmed}
            icon={<CircleCheck size={18} />}
            color="#DC2626"
          />
          <StatsCard
            label="Abgesagt"
            value={shownStats.cancelled}
            icon={<CircleX size={18} />}
            color={getStatusColor('CANCELLED', isDark)}
          />
        </div>
      )}

      {/* Upcoming events */}
      <div>
        <div className="flex items-center justify-between mb-4">
          <h2 className="text-lg font-semibold text-foreground">Nächste Termine</h2>
          <button
            type="button"
            onClick={() => navigate('/events')}
            className="text-sm text-muted-foreground hover:text-foreground transition-colors"
          >
            Alle anzeigen &rarr;
          </button>
        </div>

        {listFailed && upcomingEvents.length === 0 ? (
          <LoadError
            message="Termine konnten nicht geladen werden."
            onRetry={() => void reloadKeepingFocus(loadDashboard, () => newEventButtonRef.current)}
          />
        ) : upcomingEvents.length === 0 ? (
          <div className="rounded-lg border border-border bg-card p-6 text-center">
            <p className="text-muted-foreground text-sm">Keine bevorstehenden Termine.</p>
          </div>
        ) : (
          <div className="space-y-2">
            {upcomingEvents.map((event) => {
              const typeColor = EVENT_TYPE_COLORS[event.event_type] ?? '#6B7280';
              const statusColor = getStatusColor(event.status, isDark);
              const statusLabel = STATUS_LABELS[event.status];
              const conflicts = conflictMap.get(event.id) ?? [];

              return (
                <button
                  key={event.id}
                  type="button"
                  onClick={() => navigate('/events')}
                  className="w-full text-left rounded-lg border border-border bg-card hover:bg-muted/50 transition-colors overflow-hidden flex items-stretch"
                >
                  {/* Colored left border accent */}
                  <div className="w-1 shrink-0" style={{ backgroundColor: typeColor }} />
                  <div className="flex-1 px-4 py-3 flex items-center justify-between gap-3 min-w-0">
                    <div className="min-w-0">
                      <p className="font-medium text-sm text-foreground truncate">{event.title}</p>
                      <p className="text-xs text-muted-foreground mt-0.5">
                        {formatEventDate(event.start_at)}
                        {event.location && (
                          <span className="ml-2 text-muted-foreground">
                            &bull; {event.location}
                          </span>
                        )}
                      </p>
                    </div>
                    <div className="flex items-center gap-2 shrink-0">
                      {/* Status badge */}
                      <span
                        className="text-xs font-medium text-foreground px-2 py-0.5 rounded-full"
                        style={{
                          backgroundColor: `${statusColor}20`,
                        }}
                      >
                        {statusLabel}
                      </span>
                      {/* Conflict badge */}
                      {conflicts.length > 0 && (
                        <ConflictBadge
                          conflicts={conflicts.map((c) => ({
                            memberName: c.memberName,
                            blockerTitle: c.blockerTitle,
                          }))}
                          compact={false}
                        />
                      )}
                    </div>
                  </div>
                </button>
              );
            })}
          </div>
        )}
      </div>

      {/* Conflicts overview — only shown when conflicts exist */}
      {allConflictEvents.length > 0 && (
        <div>
          <div className="flex items-center gap-2 mb-4">
            <TriangleAlert size={18} style={{ color: '#EAB308' }} />
            <h2 className="text-lg font-semibold text-foreground">Konflikte</h2>
          </div>
          <div className="space-y-2">
            {allConflictEvents.map((event) => {
              const conflicts = conflictMap.get(event.id) ?? [];
              const typeColor = EVENT_TYPE_COLORS[event.event_type] ?? '#6B7280';

              return (
                <div
                  key={event.id}
                  className="rounded-lg border border-border bg-card overflow-hidden flex items-stretch"
                >
                  <div className="w-1 shrink-0" style={{ backgroundColor: typeColor }} />
                  <div className="flex-1 px-4 py-3">
                    <p className="font-medium text-sm text-foreground">{event.title}</p>
                    <p className="text-xs text-muted-foreground mt-0.5 mb-2">
                      {formatEventDate(event.start_at)}
                    </p>
                    <div className="flex flex-wrap gap-x-3 gap-y-1">
                      {conflicts.map((c) => (
                        <span
                          key={`${c.memberId}-${c.blockerTitle}`}
                          className="text-xs font-medium"
                          style={{ color: '#EAB308' }}
                        >
                          {c.memberName}
                          {c.blockerTitle && (
                            <span className="font-normal text-muted-foreground">
                              {' '}
                              ({c.blockerTitle})
                            </span>
                          )}
                        </span>
                      ))}
                    </div>
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
}
