import { useEffect, useRef, useMemo, useState } from 'react';
import {
  startOfWeek,
  startOfDay,
  addDays,
  isToday,
  format,
  differenceInMinutes,
  getHours,
  getMinutes,
} from 'date-fns';
import { de } from 'date-fns/locale';
import { type BandEvent, type Blocker, type Member, type EventConflict } from '@/lib/api';
import { CalendarEventBar } from './CalendarEventBar';
import { cn } from '@/lib/utils';
import { parseLocalISO } from '@/lib/dates';

interface CalendarWeekProps {
  currentDate: Date;
  events: BandEvent[];
  onSlotClick: (date: Date) => void;
  onEventClick: (event: BandEvent, el: HTMLElement) => void;
  /** Map of eventId -> EventConflict[] for rendering conflict indicators on event bars */
  conflictMap?: Map<number, EventConflict[]>;
  /** Blocker data for rendering member availability bars */
  blockers?: Blocker[];
  /** Member data for resolving blocker member names */
  members?: Member[];
}

const HOUR_HEIGHT = 60; // px per hour
const START_HOUR = 0; // 00:00
const END_HOUR = 24; // 24:00 (inclusive of 23:00 slot)
const HOURS = Array.from({ length: END_HOUR - START_HOUR }, (_, i) => START_HOUR + i);

interface PositionedEvent {
  event: BandEvent;
  top: number;
  height: number;
  column: number;
  totalColumns: number;
}

function getWeekDays(currentDate: Date): Date[] {
  const weekStart = startOfWeek(currentDate, { weekStartsOn: 1 });
  return Array.from({ length: 7 }, (_, i) => addDays(weekStart, i));
}

function layoutEvents(events: BandEvent[], day: Date): PositionedEvent[] {
  if (events.length === 0) return [];

  const dayStart = new Date(day);
  dayStart.setHours(0, 0, 0, 0);
  const dayEnd = new Date(day);
  dayEnd.setHours(23, 59, 59, 999);

  // Sort by start time
  const sorted = [...events].sort(
    (a, b) => parseLocalISO(a.start_at).getTime() - parseLocalISO(b.start_at).getTime(),
  );

  const result: PositionedEvent[] = [];

  // Simple overlap grouping
  const groups: BandEvent[][] = [];

  for (const event of sorted) {
    const start = parseLocalISO(event.start_at);
    const end = parseLocalISO(event.end_at);

    // Find a group this event overlaps with
    let placed = false;
    for (const group of groups) {
      const overlaps = group.some((g) => {
        const gStart = parseLocalISO(g.start_at);
        const gEnd = parseLocalISO(g.end_at);
        return start < gEnd && end > gStart;
      });
      if (overlaps) {
        group.push(event);
        placed = true;
        break;
      }
    }
    if (!placed) {
      groups.push([event]);
    }
  }

  // Assign columns within each group
  for (const group of groups) {
    const totalColumns = group.length;
    group.forEach((event, colIndex) => {
      const rawStart = parseLocalISO(event.start_at);
      const rawEnd = parseLocalISO(event.end_at);

      // Clamp to current day boundaries for multi-day events
      const clampedStart = rawStart < dayStart ? dayStart : rawStart;
      const clampedEnd = rawEnd > dayEnd ? dayEnd : rawEnd;

      const startH = getHours(clampedStart);
      const startM = getMinutes(clampedStart);
      const durationMin = Math.max(differenceInMinutes(clampedEnd, clampedStart), 30);

      const top = (startH - START_HOUR) * HOUR_HEIGHT + startM;
      const height = (durationMin / 60) * HOUR_HEIGHT;

      result.push({
        event,
        top: Math.max(0, top),
        height: Math.max(30, height),
        column: colIndex,
        totalColumns,
      });
    });
  }

  return result;
}

function getCurrentTimeTop(): number {
  const now = new Date();
  const h = getHours(now);
  const m = getMinutes(now);
  return (h - START_HOUR) * HOUR_HEIGHT + m;
}

export function CalendarWeek({
  currentDate,
  events,
  onSlotClick,
  onEventClick,
  conflictMap,
  blockers,
  members,
}: CalendarWeekProps) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const weekDays = useMemo(() => getWeekDays(currentDate), [currentDate]);
  const isCurrentWeek = useMemo(() => weekDays.some((d) => isToday(d)), [weekDays]);

  // memberNameMap memoized so blocker-label resolution does not rebuild
  // the entire member->name map on every parent re-render.
  const memberNameMap = useMemo(() => {
    const m = new Map<number, string>();
    if (members) for (const member of members) m.set(member.id, member.name);
    return m;
  }, [members]);

  // currentTimeTop ticks once a minute so the red "Jetzt"-line stays accurate
  // for a long-open calendar (previously frozen at mount time).
  const [currentTimeTop, setCurrentTimeTop] = useState<number | null>(() =>
    isCurrentWeek ? getCurrentTimeTop() : null,
  );
  useEffect(() => {
    if (!isCurrentWeek) {
      setCurrentTimeTop(null);
      return;
    }
    setCurrentTimeTop(getCurrentTimeTop());
    const id = window.setInterval(() => {
      setCurrentTimeTop(getCurrentTimeTop());
    }, 60_000);
    return () => window.clearInterval(id);
  }, [isCurrentWeek]);

  // Auto-scroll to business hours / current time on mount
  useEffect(() => {
    if (scrollRef.current) {
      const defaultScroll = 8 * HOUR_HEIGHT; // scroll to 08:00
      const scrollTarget = isCurrentWeek
        ? Math.max(defaultScroll, getCurrentTimeTop() - 60)
        : defaultScroll;
      scrollRef.current.scrollTop = scrollTarget;
    }
  }, [isCurrentWeek]);

  function handleSlotClick(day: Date, hour: number) {
    const date = new Date(day);
    date.setHours(hour, 0, 0, 0);
    onSlotClick(date);
  }

  const totalHeight = HOURS.length * HOUR_HEIGHT;

  // Single memoized pass: bucket events+blockers by day, AND run layoutEvents
  // per day so we don't re-do parseLocalISO ~4x per event per render in the
  // JSX loop (~560 calls at 7x20 events).
  const { blockersByDay, positionedByDay } = useMemo(() => {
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
    const pMap = new Map<string, PositionedEvent[]>();
    for (const day of weekDays) {
      const dayKey = format(day, 'yyyy-MM-dd');
      const dayEvents = eMap.get(dayKey) ?? [];
      pMap.set(dayKey, layoutEvents(dayEvents, day));
    }
    return { blockersByDay: bMap, positionedByDay: pMap };
  }, [events, blockers, weekDays]);

  return (
    <div className="flex flex-col flex-1 min-h-0">
      {/* Day header row */}
      <div role="row" className="flex border-b border-border flex-shrink-0">
        {/* Time gutter */}
        <div className="w-16 flex-shrink-0" />
        {weekDays.map((day) => {
          const isTodayDay = isToday(day);
          return (
            <div
              key={day.toISOString()}
              role="columnheader"
              aria-label={format(day, 'EEEE, d. MMMM yyyy', { locale: de })}
              className={cn('flex-1 py-2 text-center border-l border-border')}
            >
              <div
                className={cn(
                  'text-xs text-muted-foreground',
                  isTodayDay && 'text-primary font-semibold',
                )}
              >
                {format(day, 'EEE', { locale: de })}
              </div>
              <div
                className={cn(
                  'text-sm font-medium mx-auto w-7 h-7 flex items-center justify-center rounded-full',
                  isTodayDay && 'bg-primary text-primary-foreground',
                )}
              >
                {format(day, 'd')}
              </div>
            </div>
          );
        })}
      </div>

      {/* Scrollable time grid */}
      <div ref={scrollRef} className="flex-1 overflow-y-auto">
        <div className="flex" style={{ height: `${totalHeight}px`, minWidth: 0 }}>
          {/* Hour labels */}
          <div className="w-16 flex-shrink-0 relative">
            {HOURS.map((hour) => (
              <div
                key={hour}
                className="absolute w-full flex items-start justify-end pr-2"
                style={{
                  top: `${(hour - START_HOUR) * HOUR_HEIGHT}px`,
                  height: `${HOUR_HEIGHT}px`,
                }}
              >
                <span className="text-xs text-muted-foreground -mt-2">
                  {String(hour).padStart(2, '0')}:00
                </span>
              </div>
            ))}
          </div>

          {/* Day columns */}
          {weekDays.map((day) => {
            const dayKey = format(day, 'yyyy-MM-dd');
            const positioned = positionedByDay.get(dayKey) ?? [];
            const dayBlockerList = blockersByDay.get(dayKey) ?? [];

            // Unique blocker member names for this day
            const blockerMembers =
              dayBlockerList.length > 0
                ? [...new Set(dayBlockerList.map((b) => memberNameMap.get(b.member_id) ?? '?'))]
                : [];

            return (
              <div
                key={day.toISOString()}
                className="flex-1 border-l border-border relative"
                style={{ height: `${totalHeight}px` }}
              >
                {/* Hour slot lines */}
                {HOURS.map((hour) => (
                  <div
                    key={hour}
                    role="button"
                    tabIndex={0}
                    aria-label={`${format(day, 'EEEE, d. MMMM yyyy', { locale: de })} um ${String(hour).padStart(2, '0')}:00 Uhr`}
                    className="absolute w-full border-t border-border/50 cursor-pointer hover:bg-accent/10 transition-colors"
                    style={{
                      top: `${(hour - START_HOUR) * HOUR_HEIGHT}px`,
                      height: `${HOUR_HEIGHT}px`,
                    }}
                    onClick={() => handleSlotClick(day, hour)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        handleSlotClick(day, hour);
                      }
                    }}
                  />
                ))}

                {/* Blocker background bars (semi-transparent red overlay for entire day) */}
                {blockerMembers.length > 0 && (
                  <div
                    className="absolute inset-0 pointer-events-none z-[1]"
                    style={{ backgroundColor: '#DC2626', opacity: 0.08 }}
                    title={`Sperrtermin: ${blockerMembers.join(', ')}`}
                  />
                )}

                {/* Current time indicator */}
                {isCurrentWeek &&
                  isToday(day) &&
                  currentTimeTop !== null &&
                  currentTimeTop >= 0 &&
                  currentTimeTop <= totalHeight && (
                    <div
                      className="absolute left-0 right-0 flex items-center pointer-events-none z-10"
                      style={{ top: `${currentTimeTop}px` }}
                    >
                      <div className="w-2 h-2 rounded-full bg-red-500 -ml-1 flex-shrink-0" />
                      <div className="flex-1 h-px bg-red-500" />
                    </div>
                  )}

                {/* Positioned events */}
                {positioned.map(({ event, top, height, column, totalColumns }) => {
                  const widthPct = 100 / totalColumns;
                  const leftPct = column * widthPct;
                  return (
                    <div
                      key={event.id}
                      className="absolute px-0.5"
                      style={{
                        top: `${top}px`,
                        height: `${height}px`,
                        left: `${leftPct}%`,
                        width: `${widthPct}%`,
                        zIndex: 5,
                      }}
                    >
                      <CalendarEventBar
                        event={event}
                        onClick={onEventClick}
                        block={true}
                        hasConflict={conflictMap ? conflictMap.has(event.id) : false}
                      />
                    </div>
                  );
                })}
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}
