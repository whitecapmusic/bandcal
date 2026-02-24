import { useEffect, useRef, useState } from 'react';
import { useNavigate } from 'react-router';
import { format, parseISO } from 'date-fns';
import { de } from 'date-fns/locale';
import {
  Calendar,
  CircleCheck,
  CircleDashed,
  CircleX,
  Plus,
  RefreshCw,
  TriangleAlert,
} from 'lucide-react';
import {
  api,
  type BandEvent,
  type DashboardStats,
  type EventConflict,
  EVENT_TYPE_COLORS,
  STATUS_COLORS,
  STATUS_LABELS,
} from '@/lib/api';
import { ConflictBadge } from '@/components/events/ConflictBadge';
import { useSyncState } from '@/hooks/useSyncState';

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

function formatEventDate(isoString: string): string {
  // Strip trailing 'Z' to parse as local time (avoids phantom +1h UTC offset)
  const normalized = isoString.endsWith('Z')
    ? isoString.slice(0, -1)
    : isoString;
  const d = parseISO(normalized);
  return format(d, "EEE, d. MMM yyyy, HH:mm", { locale: de });
}

// ---------------------------------------------------------------------------
// Skeleton loader sub-components
// ---------------------------------------------------------------------------

function StatsSkeleton() {
  return (
    <div className="grid grid-cols-2 lg:grid-cols-4 gap-4">
      {Array.from({ length: 4 }).map((_, i) => (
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
  const { triggerSync, isSyncing } = useSyncState();

  const [loading, setLoading] = useState(true);
  const [stats, setStats] = useState<DashboardStats | null>(null);
  const [upcomingEvents, setUpcomingEvents] = useState<BandEvent[]>([]);
  const [conflictMap, setConflictMap] = useState<Map<number, EventConflict[]>>(
    new Map(),
  );
  const [allConflictEvents, setAllConflictEvents] = useState<BandEvent[]>([]);

  const isMounted = useRef(true);

  useEffect(() => {
    isMounted.current = true;

    async function loadDashboard() {
      try {
        // Parallel fetch for stats and events
        const [statsResult, allEvents] = await Promise.all([
          api.getDashboardStats(),
          api.listEvents(),
        ]);

        if (!isMounted.current) return;

        // Filter upcoming events: not cancelled, future only, sorted ASC, max 5
        const now = new Date();
        const upcoming = allEvents
          .filter((e) => {
            if (e.status === 'CANCELLED') return false;
            const startNormalized = e.start_at.endsWith('Z')
              ? e.start_at.slice(0, -1)
              : e.start_at;
            return parseISO(startNormalized) > now;
          })
          .sort((a, b) => {
            const aNorm = a.start_at.endsWith('Z') ? a.start_at.slice(0, -1) : a.start_at;
            const bNorm = b.start_at.endsWith('Z') ? b.start_at.slice(0, -1) : b.start_at;
            return parseISO(aNorm).getTime() - parseISO(bNorm).getTime();
          })
          .slice(0, 5);

        // Fetch conflicts for ALL event IDs (including past/cancelled per locked decision)
        const allEventIds = allEvents.map((e) => e.id);
        let conflicts: EventConflict[] = [];
        if (allEventIds.length > 0) {
          conflicts = await api.getConflictsForEvents(allEventIds);
        }

        if (!isMounted.current) return;

        // Build conflict map: eventId → EventConflict[]
        const cMap = new Map<number, EventConflict[]>();
        for (const c of conflicts) {
          const existing = cMap.get(c.eventId) ?? [];
          existing.push(c);
          cMap.set(c.eventId, existing);
        }

        // All events that have at least one conflict
        const conflictEvents = allEvents.filter(
          (e) => (cMap.get(e.id)?.length ?? 0) > 0,
        );

        setStats(statsResult);
        setUpcomingEvents(upcoming);
        setConflictMap(cMap);
        setAllConflictEvents(conflictEvents);
      } catch {
        // Poll failures are silently ignored; initial load errors fall through
        // (loading state stays true only on initial load — set to false regardless)
      } finally {
        if (isMounted.current) {
          setLoading(false);
        }
      }
    }

    // Initial load
    void loadDashboard();

    // 30-second polling — failures silently ignored (show stale data)
    const intervalId = setInterval(() => void loadDashboard(), 30_000);

    return () => {
      isMounted.current = false;
      clearInterval(intervalId);
    };
  }, []);

  // ---------------------------------------------------------------------------
  // Empty state (no events at all)
  // ---------------------------------------------------------------------------

  if (!loading && stats?.total === 0) {
    return (
      <div className="page-enter p-8 flex flex-col items-center justify-center min-h-[60vh] text-center">
        <Calendar className="size-16 text-muted-foreground mb-4" />
        <h1 className="text-2xl font-bold text-foreground mb-2">
          Willkommen bei BandCal!
        </h1>
        <p className="text-muted-foreground text-base mb-6 max-w-sm">
          Erstelle deinen ersten Termin, um loszulegen.
        </p>
        <button
          type="button"
          onClick={() => navigate('/events')}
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
            Uebersicht aller Bandtermine und Konflikte
          </p>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => navigate('/events')}
            className="inline-flex items-center gap-1.5 px-4 py-2 rounded-md border border-border text-sm font-medium hover:bg-muted transition-colors"
          >
            <Plus size={15} />
            Neuer Termin
          </button>
          <button
            type="button"
            onClick={() => void triggerSync()}
            disabled={isSyncing}
            className="inline-flex items-center gap-1.5 px-4 py-2 rounded-md border border-border text-sm font-medium hover:bg-muted transition-colors disabled:opacity-50"
          >
            <RefreshCw size={15} className={isSyncing ? 'animate-spin' : undefined} />
            Feeds synchen
          </button>
        </div>
      </div>

      {/* Stats cards */}
      {stats && (
        <div className="grid grid-cols-2 lg:grid-cols-4 gap-4">
          <StatsCard
            label="Gesamt"
            value={stats.total}
            icon={<Calendar size={18} />}
          />
          <StatsCard
            label="Optionen"
            value={stats.options}
            icon={<CircleDashed size={18} />}
            color="#EAB308"
          />
          <StatsCard
            label="Bestaetigt"
            value={stats.confirmed}
            icon={<CircleCheck size={18} />}
            color="#22C55E"
          />
          <StatsCard
            label="Abgesagt"
            value={stats.cancelled}
            icon={<CircleX size={18} />}
            color="#EF4444"
          />
        </div>
      )}

      {/* Upcoming events */}
      <div>
        <div className="flex items-center justify-between mb-4">
          <h2 className="text-lg font-semibold text-foreground">
            Naechste Termine
          </h2>
          <button
            type="button"
            onClick={() => navigate('/events')}
            className="text-sm text-muted-foreground hover:text-foreground transition-colors"
          >
            Alle anzeigen &rarr;
          </button>
        </div>

        {upcomingEvents.length === 0 ? (
          <div className="rounded-lg border border-border bg-card p-6 text-center">
            <p className="text-muted-foreground text-sm">
              Keine bevorstehenden Termine.
            </p>
          </div>
        ) : (
          <div className="space-y-2">
            {upcomingEvents.map((event) => {
              const typeColor = EVENT_TYPE_COLORS[event.event_type] ?? '#6B7280';
              const statusColor = STATUS_COLORS[event.status];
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
                  <div
                    className="w-1 shrink-0"
                    style={{ backgroundColor: typeColor }}
                  />
                  <div className="flex-1 px-4 py-3 flex items-center justify-between gap-3 min-w-0">
                    <div className="min-w-0">
                      <p className="font-medium text-sm text-foreground truncate">
                        {event.title}
                      </p>
                      <p className="text-xs text-muted-foreground mt-0.5">
                        {formatEventDate(event.start_at)}
                        {event.location && (
                          <span className="ml-2 text-muted-foreground/70">
                            &bull; {event.location}
                          </span>
                        )}
                      </p>
                    </div>
                    <div className="flex items-center gap-2 shrink-0">
                      {/* Status badge */}
                      <span
                        className="text-xs font-medium px-2 py-0.5 rounded-full"
                        style={{
                          color: statusColor,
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
                  <div
                    className="w-1 shrink-0"
                    style={{ backgroundColor: typeColor }}
                  />
                  <div className="flex-1 px-4 py-3">
                    <p className="font-medium text-sm text-foreground">
                      {event.title}
                    </p>
                    <p className="text-xs text-muted-foreground mt-0.5 mb-2">
                      {formatEventDate(event.start_at)}
                    </p>
                    <div className="flex flex-wrap gap-x-3 gap-y-1">
                      {conflicts.map((c, i) => (
                        <span
                          key={i}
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
