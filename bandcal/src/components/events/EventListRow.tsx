import { format } from 'date-fns';
import { parseLocalISO } from '@/lib/dates';
import { de } from 'date-fns/locale';
import { MapPin } from 'lucide-react';
import {
  type BandEvent,
  type EventStatus,
  type EventConflict,
  type EventSendStatus,
  EVENT_TYPE_COLORS,
} from '@/lib/api';
import { StatusBadge } from './StatusBadge';
import { SendStatusBadge } from './SendStatusBadge';
import { ConflictBadge } from './ConflictBadge';
import { cn } from '@/lib/utils';

interface EventListRowProps {
  event: BandEvent;
  onEdit: (event: BandEvent) => void;
  onStatusChange: (id: number, status: EventStatus) => void;
  /** Increment to force SendStatusBadge to re-fetch after a send */
  refreshCounter?: number;
  /** Conflicts for this event — shown as a ConflictBadge */
  conflicts?: EventConflict[];
  /** Pre-fetched send status from batch loading */
  sendStatus?: EventSendStatus;
}

export function EventListRow({
  event,
  onEdit,
  onStatusChange,
  refreshCounter,
  conflicts = [],
  sendStatus,
}: EventListRowProps) {
  const isCancelled = event.status === 'CANCELLED';
  const typeColor = EVENT_TYPE_COLORS[event.event_type];

  // [FE-BUG-04 / D-10] Render-Pfad: Fallback statt White-Screen bei korruptem ISO.
  let startFormatted = 'Datum ungültig';
  let endFormatted = '--:--';
  try {
    startFormatted = format(parseLocalISO(event.start_at), 'dd.MM.yyyy HH:mm', { locale: de });
    endFormatted = format(parseLocalISO(event.end_at), 'HH:mm', { locale: de });
  } catch {
    /* korruptes ISO — Fallback-Werte bleiben */
  }

  return (
    <div
      className={cn(
        'group/row flex items-center gap-4 px-4 py-3 rounded-lg border border-border bg-card hover:bg-accent/30 transition-colors cursor-pointer',
        'border-l-4',
        isCancelled && 'opacity-50',
      )}
      style={{ borderLeftColor: typeColor }}
      data-list-event-id={event.id}
      onClick={() => onEdit(event)}
      role="button"
      tabIndex={0}
      onKeyDown={(e) => {
        // D-05: nur eigene Tasten. Badge und Menü (Portal) reichen ihre Ereignisse hierher durch.
        if (e.target !== e.currentTarget) return;
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault();
          // D-26: Das Enter aus der Suche kann noch gehalten sein, wenn die Zeile den Fokus bekommt.
          if (!e.repeat) onEdit(event);
        }
      }}
    >
      {/* Date/time block */}
      <div className="min-w-[120px] flex-shrink-0">
        <p className="text-sm font-medium tabular-nums">{startFormatted}</p>
        <p className="text-xs text-muted-foreground group-hover/row:text-foreground">
          bis {endFormatted}
        </p>
      </div>

      {/* Title + location */}
      <div className="flex-1 min-w-0">
        <p className={cn('text-sm font-semibold truncate', isCancelled && 'line-through')}>
          {event.title}
        </p>
        {event.location && (
          <p className="text-xs text-muted-foreground group-hover/row:text-foreground flex items-center gap-1 mt-0.5 truncate">
            <MapPin size={10} className="flex-shrink-0" />
            {event.location}
          </p>
        )}
      </div>

      {/* Type label */}
      <div className="flex-shrink-0">
        <span
          className="text-xs font-medium text-foreground px-2 py-0.5 rounded"
          style={{ backgroundColor: `${typeColor}20` }}
        >
          {event.event_type}
        </span>
      </div>

      {/* Status badge */}
      {/* eslint-disable-next-line jsx-a11y/no-static-element-interactions, jsx-a11y/click-events-have-key-events */}
      <div className="flex-shrink-0" onClick={(e) => e.stopPropagation()}>
        <StatusBadge
          status={event.status}
          eventType={event.event_type}
          onStatusChange={(newStatus) => onStatusChange(event.id, newStatus)}
          disabled={false}
        />
      </div>

      {/* Conflict badge */}
      {conflicts.length > 0 && (
        // eslint-disable-next-line jsx-a11y/no-static-element-interactions, jsx-a11y/click-events-have-key-events
        <div className="flex-shrink-0" onClick={(e) => e.stopPropagation()}>
          <ConflictBadge
            conflicts={conflicts.map((c) => ({
              memberName: c.memberName,
              blockerTitle: c.blockerTitle,
            }))}
          />
        </div>
      )}

      {/* Send status badge */}
      {/* eslint-disable-next-line jsx-a11y/no-static-element-interactions, jsx-a11y/click-events-have-key-events */}
      <div className="flex-shrink-0" onClick={(e) => e.stopPropagation()}>
        <SendStatusBadge
          eventId={event.id}
          updatedAt={event.updated_at}
          refreshCounter={refreshCounter}
          sendStatus={sendStatus}
        />
      </div>
    </div>
  );
}
