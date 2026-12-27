import { TriangleAlert } from 'lucide-react';
import { type BandEvent, EVENT_TYPE_COLORS, STATUS_COLORS } from '@/lib/api';
import { format } from 'date-fns';
import { parseLocalISO } from '@/lib/dates';
import { cn } from '@/lib/utils';

interface CalendarEventBarProps {
  event: BandEvent;
  onClick: (event: BandEvent, anchorEl: HTMLElement) => void;
  /** compact: thin bar for month view cells */
  compact?: boolean;
  /** block: fills full height of container, Google Calendar style (for week view) */
  block?: boolean;
  /** hasConflict: show small conflict warn icon on the bar */
  hasConflict?: boolean;
}

export function CalendarEventBar({
  event,
  onClick,
  compact = false,
  block = false,
  hasConflict = false,
}: CalendarEventBarProps) {
  const color = EVENT_TYPE_COLORS[event.event_type];
  // [FE-BUG-04 / D-10] Render-Pfad: Fallback statt White-Screen bei korruptem ISO.
  let startTime = '--:--';
  let endTime = '--:--';
  try {
    startTime = format(parseLocalISO(event.start_at), 'HH:mm');
    endTime = format(parseLocalISO(event.end_at), 'HH:mm');
  } catch {
    /* korruptes ISO — Fallback-Werte bleiben */
  }

  function handleClick(e: React.MouseEvent<HTMLDivElement>) {
    e.stopPropagation();
    onClick(event, e.currentTarget);
  }

  return (
    <div
      role="button"
      tabIndex={0}
      data-event-id={event.id}
      onClick={handleClick}
      onKeyDown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          // Sonst trifft die Taste den Knopf im Popup, das dabei den Fokus nimmt, und
          // schließt es sofort wieder.
          e.preventDefault();
          e.stopPropagation();
          onClick(event, e.currentTarget as HTMLElement);
        }
      }}
      className={cn(
        'rounded-sm cursor-pointer select-none',
        'min-w-0 w-full overflow-hidden',
        'transition-[filter] hover:brightness-110',
        block
          ? 'h-full px-2 py-1 flex flex-col border-l-[3px]'
          : 'px-1.5 py-0.5 flex items-center gap-1',
      )}
      style={{
        ...(block
          ? { backgroundColor: color + '26', borderLeftColor: color }
          : { backgroundColor: color + 'D9' }),
        // Status-dependent visual effects
        ...(event.status === 'TENTATIVE' || event.status === 'NEGOTIATING'
          ? {
              border: `2px dashed ${STATUS_COLORS[event.status]}`,
              ...(block
                ? {
                    borderLeftWidth: '3px',
                    borderLeftStyle: 'solid' as const,
                    borderLeftColor: color,
                  }
                : {}),
            }
          : {}),
        ...(event.status === 'CANCELLED' ? { opacity: 0.5 } : {}),
      }}
      title={event.title}
    >
      {block ? (
        <>
          <div className="flex items-center gap-1 min-w-0">
            <span
              className={cn(
                'text-xs font-semibold leading-tight truncate flex-1 min-w-0',
                event.status === 'CANCELLED' && 'line-through',
              )}
              style={{ color }}
            >
              {event.title}
            </span>
            {hasConflict && (
              <TriangleAlert
                size={11}
                aria-label="Konflikt"
                className="flex-shrink-0"
                style={{ color: '#EAB308' }}
              />
            )}
          </div>
          <span className="text-[10px] leading-tight text-muted-foreground">
            {startTime} – {endTime}
          </span>
        </>
      ) : (
        <span
          className={cn(
            'text-white text-xs leading-tight truncate flex-1 min-w-0 inline-flex items-center gap-0.5',
            event.status === 'CANCELLED' && 'line-through',
          )}
        >
          {!compact && <span className="mr-1 opacity-90">{startTime}</span>}
          {event.title}
          {hasConflict && (
            <TriangleAlert
              size={10}
              aria-label="Konflikt"
              className="flex-shrink-0 ml-0.5"
              style={{ color: '#EAB308' }}
            />
          )}
        </span>
      )}
    </div>
  );
}
