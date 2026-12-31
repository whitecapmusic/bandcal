import {
  type BandEvent,
  type EventStatus,
  type EventConflict,
  type EventSendStatus,
} from '@/lib/api';
import { EmptyState } from '@/components/EmptyState';
import { EventListRow } from './EventListRow';

interface EventListProps {
  events: BandEvent[];
  /** Es gibt Termine, auch wenn die Filter alle verbergen (D-21). */
  hasEvents: boolean;
  onCreate: () => void;
  onResetFilters: () => void;
  onEdit: (event: BandEvent) => void;
  onStatusChange: (id: number, status: EventStatus) => void;
  /** Increment to force all SendStatusBadges to re-fetch after a send */
  refreshCounter?: number;
  /** Map of eventId -> EventConflict[] for rendering conflict badges per row */
  conflictMap?: Map<number, EventConflict[]>;
  /** Map of eventId -> EventSendStatus for batch-loaded send statuses */
  sendStatusMap?: Map<number, EventSendStatus>;
}

export function EventList({
  events,
  hasEvents,
  onCreate,
  onResetFilters,
  onEdit,
  onStatusChange,
  refreshCounter,
  conflictMap,
  sendStatusMap,
}: EventListProps) {
  return (
    <div className="space-y-4">
      {/* Event list */}
      {events.length === 0 ? (
        hasEvents ? (
          <EmptyState
            title="Keine Termine für diese Filter"
            actionLabel="Filter zurücksetzen"
            onAction={onResetFilters}
          />
        ) : (
          <EmptyState
            title="Noch keine Termine"
            actionLabel="Ersten Termin anlegen"
            onAction={onCreate}
          />
        )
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
              sendStatus={sendStatusMap?.get(event.id)}
            />
          ))}
        </div>
      )}
    </div>
  );
}
