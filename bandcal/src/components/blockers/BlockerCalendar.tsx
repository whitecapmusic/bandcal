import { useState, useMemo } from 'react';
import {
  startOfMonth,
  endOfMonth,
  startOfWeek,
  endOfWeek,
  eachDayOfInterval,
  isSameMonth,
  isToday,
  isSameDay,
  startOfDay,
  endOfDay,
  addMonths,
  subMonths,
  format,
} from 'date-fns';
import { de } from 'date-fns/locale';
import { ChevronLeft, ChevronRight } from 'lucide-react';
import { type Blocker, type BandEvent, EVENT_TYPE_COLORS } from '@/lib/api';
import { cn } from '@/lib/utils';
import { parseLocalISO } from '@/lib/dates';

interface BlockerCalendarProps {
  blockers: Blocker[];
  bandEvents: BandEvent[];
  memberColorMap: Record<number, string>;
  visibleMembers: Set<number>;
  onBlockerClick: (blocker: Blocker, el: HTMLElement) => void;
  onDayClick: (date: Date) => void;
  className?: string;
}

const WEEKDAYS = ['Mo', 'Di', 'Mi', 'Do', 'Fr', 'Sa', 'So'];

function chunkArray<T>(arr: T[], size: number): T[][] {
  const chunks: T[][] = [];
  for (let i = 0; i < arr.length; i += size) {
    chunks.push(arr.slice(i, i + size));
  }
  return chunks;
}

/** Pre-compute which blockers touch each day in the current month view */
function buildBlockersForRange(
  blockers: Blocker[],
  visibleMembers: Set<number>,
  days: Date[],
): Map<string, Blocker[]> {
  const map = new Map<string, Blocker[]>();

  for (const day of days) {
    const dayStart = startOfDay(day);
    const dayEnd = endOfDay(day);
    const key = format(day, 'yyyy-MM-dd');

    const dayBlockers = blockers.filter((b) => {
      if (!visibleMembers.has(b.member_id)) return false;
      try {
        const start = parseLocalISO(b.start_at);
        const end = parseLocalISO(b.end_at);
        return start <= dayEnd && end >= dayStart;
      } catch {
        return false;
      }
    });

    map.set(key, dayBlockers);
  }

  return map;
}

/** Get band events touching a day */
function getBandEventsForDay(bandEvents: BandEvent[], day: Date): BandEvent[] {
  const dayStart = startOfDay(day);
  const dayEnd = endOfDay(day);
  return bandEvents.filter((e) => {
    try {
      const start = parseLocalISO(e.start_at);
      const end = parseLocalISO(e.end_at);
      return start <= dayEnd && end >= dayStart;
    } catch {
      return false;
    }
  });
}

export function BlockerCalendar({
  blockers,
  bandEvents,
  memberColorMap,
  visibleMembers,
  onBlockerClick,
  onDayClick,
  className,
}: BlockerCalendarProps) {
  const [currentDate, setCurrentDate] = useState<Date>(new Date());

  const monthStart = startOfMonth(currentDate);
  const monthEnd = endOfMonth(currentDate);
  const calStart = startOfWeek(monthStart, { weekStartsOn: 1 });
  const calEnd = endOfWeek(monthEnd, { weekStartsOn: 1 });
  const allDays = eachDayOfInterval({ start: calStart, end: calEnd });
  const weeks = chunkArray(allDays, 7);

  // Pre-group blockers by day (memoized so it only recomputes when blockers/visibility changes)
  const blockersForDay = useMemo(
    () => buildBlockersForRange(blockers, visibleMembers, allDays),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [blockers, visibleMembers, currentDate],
  );

  function handlePrevMonth() {
    setCurrentDate((prev) => subMonths(prev, 1));
  }

  function handleNextMonth() {
    setCurrentDate((prev) => addMonths(prev, 1));
  }

  function handleToday() {
    setCurrentDate(new Date());
  }

  return (
    <div className={cn('flex flex-col h-full', className)}>
      {/* Month navigation */}
      <div className="flex items-center justify-between px-1 pb-2 shrink-0">
        <button
          type="button"
          onClick={handlePrevMonth}
          className="p-1.5 rounded hover:bg-accent transition-colors text-muted-foreground hover:text-foreground"
          aria-label="Vorheriger Monat"
        >
          <ChevronLeft size={16} />
        </button>

        <div className="flex items-center gap-2">
          <span className="text-sm font-semibold capitalize">
            {format(currentDate, 'MMMM yyyy', { locale: de })}
          </span>
          <button
            type="button"
            onClick={handleToday}
            className="px-2 py-0.5 text-xs rounded border border-border hover:bg-accent transition-colors text-muted-foreground hover:text-foreground"
          >
            Heute
          </button>
        </div>

        <button
          type="button"
          onClick={handleNextMonth}
          className="p-1.5 rounded hover:bg-accent transition-colors text-muted-foreground hover:text-foreground"
          aria-label="Nächster Monat"
        >
          <ChevronRight size={16} />
        </button>
      </div>

      {/* Weekday header */}
      <div className="grid grid-cols-7 border-b border-border shrink-0">
        {WEEKDAYS.map((wd) => (
          <div key={wd} className="py-1.5 text-center text-xs font-medium text-muted-foreground">
            {wd}
          </div>
        ))}
      </div>

      {/* Day grid */}
      <div
        className="flex-1 grid min-h-0"
        style={{ gridTemplateRows: `repeat(${weeks.length}, minmax(0, 1fr))` }}
      >
        {weeks.map((week) => (
          <div key={week[0].toISOString()} className="grid grid-cols-7">
            {week.map((day) => {
              const isCurrentMonth = isSameMonth(day, currentDate);
              const isTodayDay = isToday(day);
              const dayKey = format(day, 'yyyy-MM-dd');
              const dayBlockers = blockersForDay.get(dayKey) ?? [];
              const dayBandEvents = getBandEventsForDay(bandEvents, day);

              return (
                <div
                  key={day.toISOString()}
                  role="button"
                  tabIndex={0}
                  onClick={() => onDayClick(day)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' || e.key === ' ') {
                      e.preventDefault();
                      onDayClick(day);
                    }
                  }}
                  className={cn(
                    'border-b border-r border-border p-0.5 cursor-pointer',
                    'hover:bg-accent/10 transition-colors',
                    'flex flex-col gap-px overflow-hidden',
                    !isCurrentMonth && 'bg-muted/20',
                  )}
                >
                  {/* Day number */}
                  <div className="flex items-center justify-center w-full mb-0.5 shrink-0">
                    <span
                      className={cn(
                        'text-xs font-medium w-5 h-5 flex items-center justify-center rounded-full leading-none',
                        !isCurrentMonth && 'text-muted-foreground/30',
                        isCurrentMonth && !isTodayDay && 'text-foreground',
                        isTodayDay &&
                          'bg-primary text-primary-foreground ring-1 ring-primary ring-offset-1',
                      )}
                    >
                      {format(day, 'd')}
                    </span>
                  </div>

                  {/* Band events — dezente text labels */}
                  {dayBandEvents.slice(0, 2).map((event) => (
                    <div
                      key={event.id}
                      className="text-[9px] leading-tight truncate px-0.5 opacity-60"
                      style={{ color: EVENT_TYPE_COLORS[event.event_type] }}
                      title={`${event.event_type}: ${event.title}`}
                    >
                      {event.title}
                    </div>
                  ))}

                  {/* Blocker strips — Gantt-style */}
                  <div className="flex flex-col gap-px flex-1 min-h-0">
                    {dayBlockers.slice(0, 4).map((blocker) => {
                      const color = memberColorMap[blocker.member_id] ?? '#6B7280';
                      let blockerStart: Date;
                      let blockerEnd: Date;
                      try {
                        blockerStart = parseLocalISO(blocker.start_at);
                        blockerEnd = parseLocalISO(blocker.end_at);
                      } catch {
                        return null;
                      }

                      const startsThisDay = isSameDay(blockerStart, day);
                      const endsThisDay = isSameDay(blockerEnd, day);

                      return (
                        <div
                          key={blocker.id}
                          role="button"
                          tabIndex={0}
                          className={cn(
                            'h-2 cursor-pointer',
                            'transition-opacity hover:opacity-100',
                            startsThisDay && endsThisDay && 'rounded-full',
                            startsThisDay && !endsThisDay && 'rounded-l-full',
                            !startsThisDay && endsThisDay && 'rounded-r-full',
                            // No rounded for middle days (full width continuation)
                          )}
                          style={{
                            backgroundColor: color,
                            opacity: 0.8,
                            marginLeft: startsThisDay ? '2px' : '0px',
                            marginRight: endsThisDay ? '2px' : '0px',
                          }}
                          title={`${blocker.title}`}
                          onClick={(e) => {
                            e.stopPropagation();
                            onBlockerClick(blocker, e.currentTarget as HTMLElement);
                          }}
                          onKeyDown={(e) => {
                            if (e.key === 'Enter' || e.key === ' ') {
                              e.preventDefault();
                              e.stopPropagation();
                              onBlockerClick(blocker, e.currentTarget as HTMLElement);
                            }
                          }}
                        />
                      );
                    })}
                    {dayBlockers.length > 4 && (
                      <span className="text-[9px] text-muted-foreground px-0.5">
                        +{dayBlockers.length - 4}
                      </span>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        ))}
      </div>
    </div>
  );
}
