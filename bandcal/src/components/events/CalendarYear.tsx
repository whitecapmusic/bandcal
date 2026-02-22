import {
  startOfMonth,
  endOfMonth,
  startOfWeek,
  endOfWeek,
  eachDayOfInterval,
  isSameMonth,
  isToday,
  parseISO,
  startOfDay,
  endOfDay,
  format,
} from 'date-fns';
import { de } from 'date-fns/locale';
import { type BandEvent, EVENT_TYPE_COLORS, type EventType } from '@/lib/api';
import { cn } from '@/lib/utils';

interface CalendarYearProps {
  year: number;
  events: BandEvent[];
  onMonthClick: (date: Date) => void;
}

const WEEKDAYS_SHORT = ['Mo', 'Di', 'Mi', 'Do', 'Fr', 'Sa', 'So'];

function getFirstEventColorForDay(events: BandEvent[], day: Date): string | null {
  const dayStart = startOfDay(day);
  const dayEnd = endOfDay(day);

  const found = events.find((e) => {
    try {
      const start = parseISO(e.start_at);
      const end = parseISO(e.end_at);
      return start <= dayEnd && end >= dayStart;
    } catch {
      return false;
    }
  });

  return found ? EVENT_TYPE_COLORS[found.event_type as EventType] : null;
}

interface MiniMonthProps {
  month: Date;
  events: BandEvent[];
  onClick: () => void;
}

function MiniMonth({ month, events, onClick }: MiniMonthProps) {
  const monthStart = startOfMonth(month);
  const monthEnd = endOfMonth(month);
  const calStart = startOfWeek(monthStart, { weekStartsOn: 1 });
  const calEnd = endOfWeek(monthEnd, { weekStartsOn: 1 });
  const days = eachDayOfInterval({ start: calStart, end: calEnd });
  const monthName = format(month, 'MMMM', { locale: de });

  return (
    <div
      className="rounded-lg border border-border p-3 cursor-pointer hover:bg-accent/20 transition-colors"
      onClick={onClick}
      role="button"
      tabIndex={0}
      onKeyDown={(e) => { if (e.key === 'Enter' || e.key === ' ') onClick(); }}
      aria-label={`${monthName} ${format(month, 'yyyy')}`}
    >
      {/* Month name */}
      <div className="text-xs font-semibold text-foreground mb-2 capitalize">
        {monthName}
      </div>

      {/* Weekday header */}
      <div className="grid grid-cols-7 mb-1">
        {WEEKDAYS_SHORT.map((wd) => (
          <div key={wd} className="text-center text-[9px] text-muted-foreground">
            {wd}
          </div>
        ))}
      </div>

      {/* Day grid */}
      <div className="grid grid-cols-7 gap-y-0.5">
        {days.map((day) => {
          const isCurrentMonth = isSameMonth(day, month);
          const isTodayDay = isToday(day);
          const eventColor = isCurrentMonth ? getFirstEventColorForDay(events, day) : null;

          return (
            <div
              key={day.toISOString()}
              className="flex flex-col items-center"
            >
              <span
                className={cn(
                  'w-5 h-5 flex items-center justify-center text-[10px] rounded-full',
                  !isCurrentMonth && 'text-muted-foreground/20',
                  isCurrentMonth && !isTodayDay && 'text-foreground',
                  isTodayDay && 'bg-primary text-primary-foreground font-bold ring-1 ring-primary',
                )}
              >
                {isCurrentMonth ? format(day, 'd') : ''}
              </span>
              {/* Event dot */}
              {eventColor && !isTodayDay && (
                <span
                  className="w-1 h-1 rounded-full mt-0.5"
                  style={{ backgroundColor: eventColor }}
                />
              )}
              {/* Placeholder for non-event days to keep grid stable */}
              {!eventColor && isCurrentMonth && (
                <span className="w-1 h-1 mt-0.5" />
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
}

export function CalendarYear({ year, events, onMonthClick }: CalendarYearProps) {
  const months = Array.from({ length: 12 }, (_, i) => new Date(year, i, 1));

  return (
    <div className="flex-1 overflow-y-auto p-2">
      <div className="grid grid-cols-3 md:grid-cols-4 gap-4">
        {months.map((month) => (
          <MiniMonth
            key={month.toISOString()}
            month={month}
            events={events}
            onClick={() => onMonthClick(month)}
          />
        ))}
      </div>
    </div>
  );
}
