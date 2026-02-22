import { type BandEvent, EVENT_TYPE_COLORS } from '@/lib/api';
import { format } from 'date-fns';
import { cn } from '@/lib/utils';

interface CalendarEventBarProps {
  event: BandEvent;
  onClick: (event: BandEvent, anchorEl: HTMLElement) => void;
  compact?: boolean;
}

export function CalendarEventBar({ event, onClick, compact = false }: CalendarEventBarProps) {
  const color = EVENT_TYPE_COLORS[event.event_type];
  const startTime = format(new Date(event.start_at), 'HH:mm');

  function handleClick(e: React.MouseEvent<HTMLDivElement>) {
    e.stopPropagation();
    onClick(event, e.currentTarget);
  }

  return (
    <div
      role="button"
      tabIndex={0}
      onClick={handleClick}
      onKeyDown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.stopPropagation();
          onClick(event, e.currentTarget as HTMLElement);
        }
      }}
      className={cn(
        'rounded-sm px-1.5 py-0.5 cursor-pointer select-none',
        'flex items-center gap-1 min-w-0 w-full',
        'transition-[filter] hover:brightness-110',
        event.status === 'CANCELLED' && 'opacity-50',
      )}
      style={{ backgroundColor: color + 'D9' }} // ~85% opacity
      title={event.title}
    >
      <span
        className={cn(
          'text-white text-xs leading-tight truncate flex-1 min-w-0',
          event.status === 'CANCELLED' && 'line-through',
        )}
      >
        {!compact && (
          <span className="mr-1 opacity-90">{startTime}</span>
        )}
        {event.title}
      </span>
    </div>
  );
}
