import { useRef, useEffect, useMemo } from 'react';
import {
  startOfMonth,
  endOfMonth,
  startOfWeek,
  endOfWeek,
  eachDayOfInterval,
  isSameMonth,
  isSameDay,
  isToday,
  startOfDay,
  format,
  addDays,
  addMonths,
  subMonths,
} from 'date-fns';
import { de } from 'date-fns/locale';
import { type BandEvent, type Blocker, type Member, type EventConflict } from '@/lib/api';
import { CalendarEventBar } from './CalendarEventBar';
import { cn } from '@/lib/utils';
import { parseLocalISO } from '@/lib/dates';

interface CalendarMonthProps {
  currentDate: Date;
  /** Currently focused date for roving tabindex (keyboard navigation) */
  focusedDate?: Date;
  /** Callback when focused date changes via keyboard */
  onFocusedDateChange?: (date: Date) => void;
  /** Callback when keyboard navigation crosses a month boundary */
  onMonthChange?: (date: Date) => void;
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

export function CalendarMonth({
  currentDate,
  focusedDate,
  onFocusedDateChange,
  onMonthChange,
  events,
  onDayClick,
  onEventClick,
  conflictMap,
  blockers,
  members,
}: CalendarMonthProps) {
  const gridRef = useRef<HTMLDivElement>(null);
  const focusedCellRef = useRef<HTMLDivElement>(null);

  // Auto-focus the cell after focusedDate changes, but only if grid has focus
  useEffect(() => {
    if (focusedCellRef.current && gridRef.current?.contains(document.activeElement)) {
      focusedCellRef.current.focus();
    }
  }, [focusedDate]);

  function handleKeyDown(e: React.KeyboardEvent) {
    if (!focusedDate || !onFocusedDateChange) return;

    let newDate: Date | null = null;
    switch (e.key) {
      case 'ArrowRight':
        newDate = addDays(focusedDate, 1);
        break;
      case 'ArrowLeft':
        newDate = addDays(focusedDate, -1);
        break;
      case 'ArrowDown':
        newDate = addDays(focusedDate, 7);
        break;
      case 'ArrowUp':
        newDate = addDays(focusedDate, -7);
        break;
      case 'PageDown':
        newDate = addMonths(focusedDate, 1);
        break;
      case 'PageUp':
        newDate = subMonths(focusedDate, 1);
        break;
      case 'Home':
        newDate = startOfDay(new Date());
        break;
      case 'Enter':
      case ' ':
        e.preventDefault();
        onDayClick(focusedDate);
        return;
      default:
        return;
    }
    e.preventDefault();
    if (newDate) {
      onFocusedDateChange(newDate);
      // If new date is outside current month, trigger month navigation
      if (onMonthChange && !isSameMonth(newDate, currentDate)) {
        onMonthChange(newDate);
      }
    }
  }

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

  const { eventsByDay, blockersByDay } = useMemo(() => {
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
        // skip kaputte ISO-Strings — gleiche Semantik wie alter getEventsForDay
      }
    }
    const bMap = new Map<string, Blocker[]>();
    for (const b of blockers ?? []) {
      try {
        const start = startOfDay(parseLocalISO(b.start_at));
        const end = startOfDay(parseLocalISO(b.end_at));
        for (let d = start; d <= end; d = addDays(d, 1)) {
          const key = format(d, 'yyyy-MM-dd');
          const list = bMap.get(key);
          if (list) list.push(b);
          else bMap.set(key, [b]);
        }
      } catch {
        // skip kaputte ISO-Strings
      }
    }
    return { eventsByDay: eMap, blockersByDay: bMap };
  }, [events, blockers]);

  return (
    <div className="flex flex-col flex-1 min-h-0">
      {/* Weekday header */}
      <div role="row" className="grid grid-cols-7 border-b border-border">
        {WEEKDAYS.map((wd) => (
          <div
            key={wd}
            role="columnheader"
            className="py-2 text-center text-xs font-medium text-muted-foreground"
          >
            {wd}
          </div>
        ))}
      </div>

      {/* Day grid */}
      <div
        ref={gridRef}
        role="grid"
        tabIndex={0}
        aria-label="Kalender"
        onKeyDown={handleKeyDown}
        className="flex-1 grid"
        style={{ gridTemplateRows: `repeat(${weeks.length}, minmax(100px, 1fr))` }}
      >
        {weeks.map((week) => (
          <div key={week[0].toISOString()} role="row" className="grid grid-cols-7">
            {week.map((day) => {
              const isCurrentMonth = isSameMonth(day, currentDate);
              const isTodayDay = isToday(day);
              const dayKey = format(day, 'yyyy-MM-dd');
              const dayEvents = eventsByDay.get(dayKey) ?? [];
              const dayBlockers = blockersByDay.get(dayKey) ?? [];
              const visibleEvents = dayEvents.slice(0, MAX_VISIBLE_EVENTS);
              const hiddenCount = dayEvents.length - visibleEvents.length;

              // Unique blocker member names for this day
              const blockerMembers =
                dayBlockers.length > 0
                  ? [...new Set(dayBlockers.map((b) => memberNameMap.get(b.member_id) ?? '?'))]
                  : [];

              const isFocused = focusedDate ? isSameDay(day, focusedDate) : false;

              return (
                <div
                  key={day.toISOString()}
                  role="gridcell"
                  tabIndex={isFocused ? 0 : -1}
                  ref={isFocused ? focusedCellRef : undefined}
                  onClick={() => onDayClick(day)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' || e.key === ' ') {
                      e.preventDefault();
                      onDayClick(day);
                    }
                  }}
                  aria-label={
                    blockerMembers.length > 0
                      ? `${format(day, 'd. MMMM yyyy', { locale: de })}, Sperrtermin: ${blockerMembers.join(', ')}`
                      : format(day, 'd. MMMM yyyy', { locale: de })
                  }
                  className={cn(
                    'group/day border-b border-r border-border p-1 cursor-pointer',
                    'hover:bg-accent/20 transition-colors',
                    'flex flex-col gap-0.5 min-h-[100px]',
                    'outline-none focus-visible:ring-2 focus-visible:ring-primary focus-visible:ring-offset-1 focus-visible:ring-offset-card',
                  )}
                >
                  {/* Day number */}
                  <div className="flex items-center justify-center w-full mb-0.5">
                    <span
                      className={cn(
                        'text-xs font-medium w-6 h-6 flex items-center justify-center rounded-full',
                        !isCurrentMonth &&
                          !isTodayDay &&
                          'text-muted-foreground group-hover/day:text-foreground',
                        isCurrentMonth && !isTodayDay && 'text-foreground',
                        isTodayDay && 'bg-primary text-primary-foreground ring-2 ring-primary',
                      )}
                    >
                      {format(day, 'd')}
                    </span>
                  </div>

                  {/* Blocker bars (red, semi-transparent) */}
                  {blockerMembers.length > 0 && (
                    <div aria-hidden="true" className="flex flex-col gap-px mb-0.5">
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
                      <span className="text-xs text-muted-foreground group-hover/day:text-foreground px-1">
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
