import { useMemo } from 'react';
import {
  startOfMonth,
  endOfMonth,
  startOfWeek,
  endOfWeek,
  eachDayOfInterval,
  isSameMonth,
  isToday,
  startOfDay,
  format,
  addDays,
} from 'date-fns';
import { de } from 'date-fns/locale';
import { type BandEvent, EVENT_TYPE_COLORS } from '@/lib/api';
import { cn } from '@/lib/utils';
import { parseLocalISO } from '@/lib/dates';

interface CalendarYearProps {
  year: number;
  events: BandEvent[];
  onMonthClick: (date: Date) => void;
}

const WEEKDAYS_SHORT = ['Mo', 'Di', 'Mi', 'Do', 'Fr', 'Sa', 'So'];

interface MiniMonthProps {
  month: Date;
  eventsByDay: Map<string, BandEvent[]>;
  onClick: () => void;
}

function MiniMonth({ month, eventsByDay, onClick }: MiniMonthProps) {
  const monthStart = startOfMonth(month);
  const monthEnd = endOfMonth(month);
  const calStart = startOfWeek(monthStart, { weekStartsOn: 1 });
  const calEnd = endOfWeek(monthEnd, { weekStartsOn: 1 });
  const days = eachDayOfInterval({ start: calStart, end: calEnd });
  const monthName = format(month, 'MMMM', { locale: de });

  return (
    <div
      className="group/month rounded-lg border border-border p-3 cursor-pointer hover:bg-accent/20 transition-colors"
      onClick={onClick}
      role="button"
      tabIndex={0}
      onKeyDown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault();
          onClick();
        }
      }}
      aria-label={`${monthName} ${format(month, 'yyyy')}`}
    >
      {/* Month name */}
      <div className="text-xs font-semibold text-foreground mb-2 capitalize">{monthName}</div>

      {/* Weekday header */}
      <div className="grid grid-cols-7 mb-1">
        {WEEKDAYS_SHORT.map((wd) => (
          <div
            key={wd}
            className="text-center text-[9px] text-muted-foreground group-hover/month:text-foreground"
          >
            {wd}
          </div>
        ))}
      </div>

      {/* Day grid */}
      <div className="grid grid-cols-7 gap-y-0.5">
        {days.map((day) => {
          const isCurrentMonth = isSameMonth(day, month);
          const isTodayDay = isToday(day);
          const dayKey = format(day, 'yyyy-MM-dd');
          const dayEventsForColor = isCurrentMonth ? (eventsByDay.get(dayKey) ?? []) : [];
          const eventColor =
            dayEventsForColor.length > 0
              ? (EVENT_TYPE_COLORS[dayEventsForColor[0].event_type] ?? null)
              : null;

          return (
            <div key={day.toISOString()} className="flex flex-col items-center">
              <span
                className={cn(
                  'w-5 h-5 flex items-center justify-center text-[10px] rounded-full',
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
              {!eventColor && isCurrentMonth && <span className="w-1 h-1 mt-0.5" />}
            </div>
          );
        })}
      </div>
    </div>
  );
}

export function CalendarYear({ year, events, onMonthClick }: CalendarYearProps) {
  const months = Array.from({ length: 12 }, (_, i) => new Date(year, i, 1));

  const eventsByDay = useMemo(() => {
    const eMap = new Map<string, BandEvent[]>();
    for (const e of events) {
      try {
        const start = startOfDay(parseLocalISO(e.start_at));
        const end = startOfDay(parseLocalISO(e.end_at));
        for (let d = start; d <= end; d = addDays(d, 1)) {
          const key = format(d, 'yyyy-MM-dd');
          const list = eMap.get(key);
          if (list) list.push(e);
          else eMap.set(key, [e]);
        }
      } catch {
        // skip kaputte ISO-Strings
      }
    }
    return eMap;
  }, [events]);

  return (
    <div className="flex-1 overflow-y-auto p-2">
      <div className="grid grid-cols-3 md:grid-cols-4 gap-4">
        {months.map((month) => (
          <MiniMonth
            key={month.toISOString()}
            month={month}
            eventsByDay={eventsByDay}
            onClick={() => onMonthClick(month)}
          />
        ))}
      </div>
    </div>
  );
}
