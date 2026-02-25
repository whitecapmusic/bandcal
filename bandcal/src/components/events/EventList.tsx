import { type BandEvent, type EventStatus, type EventConflict } from '@/lib/api';
import { EventListRow } from './EventListRow';

interface EventListProps {
  events: BandEvent[];
  onEdit: (event: BandEvent) => void;
  onStatusChange: (id: number, status: EventStatus) => void;
  /** Increment to force all SendStatusBadges to re-fetch after a send */
  refreshCounter?: number;
  /** Map of eventId -> EventConflict[] for rendering conflict badges per row */
  conflictMap?: Map<number, EventConflict[]>;
}

export function EventList({
  events,
  onEdit,
  onStatusChange,
  refreshCounter,
  conflictMap,
}: EventListProps) {
  return (
    <div className="space-y-4">
      {/* Event list */}
      {events.length === 0 ? (
        <div className="text-center py-12 text-muted-foreground text-sm">
          Keine Termine gefunden
        </div>
      ) : (
        <div className="space-y-2">
          {events.map((event) => (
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
