import { useState, useMemo } from 'react';
import { parseISO, isPast } from 'date-fns';
import {
  type BandEvent,
  type EventStatus,
  type EventType,
  type EventConflict,
  STATUS_LABELS,
  STATUS_COLORS,
  EVENT_TYPE_COLORS,
  EVENT_TYPE_LABELS,
} from '@/lib/api';
import { EventListRow } from './EventListRow';
import { cn } from '@/lib/utils';

const ALL_STATUSES: EventStatus[] = ['TENTATIVE', 'CONFIRMED', 'CANCELLED'];
const ALL_TYPES: EventType[] = ['Gig', 'Probe', 'Meeting', 'Sonstiges'];

interface EventListProps {
  events: BandEvent[];
  onEdit: (event: BandEvent) => void;
  onStatusChange: (id: number, status: EventStatus) => void;
  /** Increment to force all SendStatusBadges to re-fetch after a send */
  refreshCounter?: number;
  /** Map of eventId -> EventConflict[] for rendering conflict badges per row */
  conflictMap?: Map<number, EventConflict[]>;
}

export function EventList({ events, onEdit, onStatusChange, refreshCounter, conflictMap }: EventListProps) {
  // Filter state — default: show all statuses including Abgesagt
  const [activeStatuses, setActiveStatuses] = useState<Set<EventStatus>>(
    new Set(['TENTATIVE', 'CONFIRMED', 'CANCELLED']),
  );
  const [activeTypes, setActiveTypes] = useState<Set<EventType>>(
    new Set(ALL_TYPES),
  );
  const [showPast, setShowPast] = useState(false);

  function toggleStatus(status: EventStatus) {
    setActiveStatuses((prev) => {
      const next = new Set(prev);
      if (next.has(status)) {
        next.delete(status);
      } else {
        next.add(status);
      }
      return next;
    });
  }

  function toggleType(type: EventType) {
    setActiveTypes((prev) => {
      const next = new Set(prev);
      if (next.has(type)) {
        next.delete(type);
      } else {
        next.add(type);
      }
      return next;
    });
  }

  const filtered = useMemo(() => {
    return events
      .filter((e) => activeStatuses.has(e.status))
      .filter((e) => activeTypes.has(e.event_type))
      .filter((e) => {
        if (showPast) return true;
        // Hide events where end_at is in the past
        return !isPast(parseISO(e.end_at));
      })
      .sort((a, b) => a.start_at.localeCompare(b.start_at));
  }, [events, activeStatuses, activeTypes, showPast]);

  return (
    <div className="space-y-4">
      {/* Filter bar */}
      <div className="flex flex-wrap items-center gap-3">
        {/* Status filters */}
        <div className="flex items-center gap-1.5">
          {ALL_STATUSES.map((status) => {
            const isActive = activeStatuses.has(status);
            return (
              <button
                key={status}
                type="button"
                onClick={() => toggleStatus(status)}
                className={cn(
                  'px-2.5 py-1 rounded-full text-xs font-medium border transition-colors',
                  isActive
                    ? 'text-white border-transparent'
                    : 'border-border text-muted-foreground hover:border-muted-foreground',
                )}
                style={isActive ? { backgroundColor: STATUS_COLORS[status], borderColor: STATUS_COLORS[status] } : undefined}
              >
                {STATUS_LABELS[status]}
              </button>
            );
          })}
        </div>

        <div className="w-px h-5 bg-border" />

        {/* Type filters */}
        <div className="flex items-center gap-1.5">
          {ALL_TYPES.map((type) => {
            const isActive = activeTypes.has(type);
            return (
              <button
                key={type}
                type="button"
                onClick={() => toggleType(type)}
                className={cn(
                  'px-2.5 py-1 rounded-full text-xs font-medium border transition-colors',
                  isActive
                    ? 'text-white border-transparent'
                    : 'border-border text-muted-foreground hover:border-muted-foreground',
                )}
                style={isActive ? { backgroundColor: EVENT_TYPE_COLORS[type], borderColor: EVENT_TYPE_COLORS[type] } : undefined}
              >
                {EVENT_TYPE_LABELS[type]}
              </button>
            );
          })}
        </div>

        <div className="flex-1" />

        {/* Past events toggle */}
        <button
          type="button"
          onClick={() => setShowPast((prev) => !prev)}
          className={cn(
            'px-2.5 py-1 rounded-full text-xs font-medium border transition-colors',
            showPast
              ? 'bg-primary text-primary-foreground border-primary'
              : 'border-border text-muted-foreground hover:border-muted-foreground',
          )}
        >
          Vergangene anzeigen
        </button>
      </div>

      {/* Event list */}
      {filtered.length === 0 ? (
        <div className="text-center py-12 text-muted-foreground text-sm">
          Keine Termine gefunden
        </div>
      ) : (
        <div className="space-y-2">
          {filtered.map((event) => (
            <EventListRow
              key={event.id}
              event={event}
              onEdit={onEdit}
              onStatusChange={onStatusChange}
              refreshCounter={refreshCounter}
              conflicts={conflictMap?.get(event.id)}
            />
          ))}
        </div>
      )}
    </div>
  );
}
