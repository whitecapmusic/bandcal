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
import { type BandEvent, type Blocker, type Member, type EventConflict } from '@/lib/api';
import { CalendarEventBar } from './CalendarEventBar';
import { cn } from '@/lib/utils';

interface CalendarMonthProps {
  currentDate: Date;
  events: BandEvent[];
  onDayClick: (date: Date) => void;
  onEventClick: (event: BandEvent, el: HTMLElement) => void;
  /** Map of eventId -> EventConflict[] for rendering conflict indicators on event bars */
  conflictMap?: Map<number, EventConflict[]>;
  /** Blocker data for rendering member availability bars */
  blockers?: Blocker[];
  /** Member data for resolving blocker member names */
  members?: Member[];
}

const WEEKDAYS = ['Mo', 'Di', 'Mi', 'Do', 'Fr', 'Sa', 'So'];
const MAX_VISIBLE_EVENTS = 3;

function chunkArray<T>(arr: T[], size: number): T[][] {
  const chunks: T[][] = [];
  for (let i = 0; i < arr.length; i += size) {
    chunks.push(arr.slice(i, i + size));
  }
  return chunks;
}

function getEventsForDay(events: BandEvent[], day: Date): BandEvent[] {
  const dayStart = startOfDay(day);
  const dayEnd = endOfDay(day);
  return events.filter((e) => {
    try {
      const start = parseISO(e.start_at);
      const end = parseISO(e.end_at);
      // Event touches this day if it starts before day ends AND ends after day starts
      return start <= dayEnd && end >= dayStart;
    } catch {
      return false;
    }
  });
}

function getBlockersForDay(blockers: Blocker[], day: Date): Blocker[] {
  const dayStart = startOfDay(day);
  const dayEnd = endOfDay(day);
  return blockers.filter((b) => {
    try {
      const start = parseISO(b.start_at);
      const end = parseISO(b.end_at);
      return start <= dayEnd && end >= dayStart;
    } catch {
      return false;
    }
  });
}

export function CalendarMonth({ currentDate, events, onDayClick, onEventClick, conflictMap, blockers, members }: CalendarMonthProps) {
  // Build member name map for blocker labels
  const memberNameMap = new Map<number, string>();
  if (members) {
    for (const m of members) {
      memberNameMap.set(m.id, m.name);
    }
  }
  const monthStart = startOfMonth(currentDate);
  const monthEnd = endOfMonth(currentDate);
  const calStart = startOfWeek(monthStart, { weekStartsOn: 1 });
  const calEnd = endOfWeek(monthEnd, { weekStartsOn: 1 });
  const allDays = eachDayOfInterval({ start: calStart, end: calEnd });
  const weeks = chunkArray(allDays, 7);

  return (
    <div className="flex flex-col flex-1 min-h-0">
      {/* Weekday header */}
      <div className="grid grid-cols-7 border-b border-border">
        {WEEKDAYS.map((wd) => (
          <div
            key={wd}
            className="py-2 text-center text-xs font-medium text-muted-foreground"
          >
            {wd}
          </div>
        ))}
      </div>

      {/* Day grid */}
      <div className="flex-1 grid" style={{ gridTemplateRows: `repeat(${weeks.length}, minmax(100px, 1fr))` }}>
        {weeks.map((week, wi) => (
          <div key={wi} className="grid grid-cols-7">
            {week.map((day) => {
              const isCurrentMonth = isSameMonth(day, currentDate);
              const isTodayDay = isToday(day);
              const dayEvents = getEventsForDay(events, day);
              const dayBlockers = blockers ? getBlockersForDay(blockers, day) : [];
              const visibleEvents = dayEvents.slice(0, MAX_VISIBLE_EVENTS);
              const hiddenCount = dayEvents.length - visibleEvents.length;

              // Unique blocker member names for this day
              const blockerMembers = dayBlockers.length > 0
                ? [...new Set(dayBlockers.map((b) => memberNameMap.get(b.member_id) ?? '?'))]
                : [];

              return (
                <div
                  key={day.toISOString()}
                  onClick={() => onDayClick(day)}
                  className={cn(
                    'border-b border-r border-border p-1 cursor-pointer',
                    'hover:bg-accent/20 transition-colors',
                    'flex flex-col gap-0.5 min-h-[100px]',
                  )}
                >
                  {/* Day number */}
                  <div className="flex items-center justify-center w-full mb-0.5">
                    <span
                      className={cn(
                        'text-xs font-medium w-6 h-6 flex items-center justify-center rounded-full',
                        !isCurrentMonth && 'text-muted-foreground/30',
                        isCurrentMonth && !isTodayDay && 'text-foreground',
                        isTodayDay && 'bg-primary text-primary-foreground ring-2 ring-primary',
                      )}
                    >
                      {format(day, 'd')}
                    </span>
                  </div>

                  {/* Blocker bars (red, semi-transparent) */}
                  {blockerMembers.length > 0 && (
                    <div className="flex flex-col gap-px mb-0.5">
                      {blockerMembers.map((name) => (
                        <div
                          key={name}
                          className="h-2 rounded-sm"
                          style={{ backgroundColor: '#DC2626', opacity: 0.35 }}
                          title={`Sperrtermin: ${name}`}
                        />
                      ))}
                    </div>
                  )}

                  {/* Event bars */}
                  <div className="flex flex-col gap-0.5 flex-1 min-h-0">
                    {visibleEvents.map((event) => (
                      <CalendarEventBar
                        key={event.id}
                        event={event}
                        onClick={onEventClick}
                        compact
                        hasConflict={conflictMap ? conflictMap.has(event.id) : false}
                      />
                    ))}
                    {hiddenCount > 0 && (
                      <span className="text-xs text-muted-foreground px-1">
                        +{hiddenCount} weitere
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
