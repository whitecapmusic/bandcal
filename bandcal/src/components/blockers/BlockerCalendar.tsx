import { useMemo, useRef, useState, type KeyboardEvent } from 'react';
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
  addDays,
  format,
} from 'date-fns';
import { de } from 'date-fns/locale';
import { ChevronLeft, ChevronRight } from 'lucide-react';
import { type Blocker, type BandEvent, type Member, EVENT_TYPE_COLORS } from '@/lib/api';
import { cn } from '@/lib/utils';
import { parseLocalISO } from '@/lib/dates';
import type { BlockerClickOptions } from './AvailabilityMatrix';

interface BlockerCalendarProps {
  blockers: Blocker[];
  bandEvents: BandEvent[];
  memberColorMap: Record<number, string>;
  visibleMembers: Set<number>;
  /** Die aktiven Mitglieder: Namen für die Ansagen; wer hier, aber nicht in visibleMembers steht, ist ausgeblendet. */
  members: Pick<Member, 'id' | 'name'>[];
  currentMonth: Date;
  onPrevMonth: () => void;
  onNextMonth: () => void;
  onToday: () => void;
  onBlockerClick: (blocker: Blocker, el: HTMLElement, opts?: BlockerClickOptions) => void;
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

/** Blocker mit einmal geparsten Grenzen (PERF-03: pro blockers-Aenderung, nicht pro Monat/Zelle). */
interface ParsedBlocker {
  blocker: Blocker;
  start: Date;
  end: Date;
}

/** Parst start/end jedes Blockers genau einmal; kaputte ISO-Strings fallen heraus. */
function parseBlockers(blockers: Blocker[]): ParsedBlocker[] {
  const parsed: ParsedBlocker[] = [];
  for (const blocker of blockers) {
    try {
      parsed.push({
        blocker,
        start: parseLocalISO(blocker.start_at),
        end: parseLocalISO(blocker.end_at),
      });
    } catch {
      // skip kaputte ISO-Strings
    }
  }
  return parsed;
}

/**
 * Ordnet vorgeparste Blocker den Tagen der sichtbaren Spanne zu (yyyy-MM-dd -> Blocker).
 * Ein Blocker liegt auf Tag D, wenn start <= Ende von D und end >= Anfang von D; pro Blocker
 * werden nur die Tage der Schnittmenge mit der Spanne besucht, kein Filter pro Zelle.
 */
function buildBlockersForRange(
  parsed: ParsedBlocker[],
  visibleMembers: Set<number>,
  days: Date[],
): Map<string, ParsedBlocker[]> {
  const map = new Map<string, ParsedBlocker[]>();
  for (const day of days) map.set(format(day, 'yyyy-MM-dd'), []);
  if (days.length === 0) return map;

  const rangeStart = startOfDay(days[0]);
  const rangeEnd = endOfDay(days[days.length - 1]);

  for (const entry of parsed) {
    if (!visibleMembers.has(entry.blocker.member_id)) continue;
    if (entry.start > rangeEnd || entry.end < rangeStart) continue;
    const first = entry.start > rangeStart ? entry.start : rangeStart;
    for (let d = startOfDay(first); d <= entry.end && d <= rangeEnd; d = addDays(d, 1)) {
      map.get(format(d, 'yyyy-MM-dd'))?.push(entry);
    }
  }

  return map;
}

export function BlockerCalendar({
  blockers,
  bandEvents,
  memberColorMap,
  visibleMembers,
  members,
  currentMonth,
  onPrevMonth,
  onNextMonth,
  onToday,
  onBlockerClick,
  onDayClick,
  className,
}: BlockerCalendarProps) {
  const { allDays, weeks } = useMemo(() => {
    const monthStart = startOfMonth(currentMonth);
    const monthEnd = endOfMonth(currentMonth);
    const calStart = startOfWeek(monthStart, { weekStartsOn: 1 });
    const calEnd = endOfWeek(monthEnd, { weekStartsOn: 1 });
    const days = eachDayOfInterval({ start: calStart, end: calEnd });
    return { allDays: days, weeks: chunkArray(days, 7) };
  }, [currentMonth]);

  // PERF-03: start/end jedes Blockers einmal pro blockers-Aenderung parsen, nicht pro Monatswechsel.
  const parsedBlockers = useMemo(() => parseBlockers(blockers), [blockers]);

  // Pro Monat nur noch zuordnen (kein Parsen, kein Filter ueber alle Blocker pro Zelle).
  const blockersForDay = useMemo(
    () => buildBlockersForRange(parsedBlockers, visibleMembers, allDays),
    [parsedBlockers, visibleMembers, allDays],
  );

  // D-21: Ausgeblendete werden nicht gezeichnet, aber weiter angesagt.
  const hiddenMembers = useMemo(
    () => new Set(members.filter((m) => !visibleMembers.has(m.id)).map((m) => m.id)),
    [members, visibleMembers],
  );
  const hiddenBlockersForDay = useMemo(
    () => buildBlockersForRange(parsedBlockers, hiddenMembers, allDays),
    [parsedBlockers, hiddenMembers, allDays],
  );
  const memberNames = useMemo(() => new Map(members.map((m) => [m.id, m.name])), [members]);

  // Pre-group band events by yyyy-MM-dd so the per-cell render does not run
  // an O(n) filter over the full event list 42x per render (~6 weeks * 7 days).
  const bandEventsByDay = useMemo(() => {
    const map = new Map<string, BandEvent[]>();
    for (const e of bandEvents) {
      try {
        const start = startOfDay(parseLocalISO(e.start_at));
        const end = startOfDay(parseLocalISO(e.end_at));
        for (let d = start; d <= end; d = addDays(d, 1)) {
          const key = format(d, 'yyyy-MM-dd');
          const list = map.get(key);
          if (list) list.push(e);
          else map.set(key, [e]);
        }
      } catch {
        // skip kaputte ISO-Strings
      }
    }
    return map;
  }, [bandEvents]);

  // Ein Label je Tag. Es ersetzt den Zellinhalt, deshalb stehen auch die Terminnamen darin.
  const dayLabels = useMemo(() => {
    const namesOf = (entries: ParsedBlocker[]) =>
      [...new Set(entries.map((entry) => entry.blocker.member_id))]
        .map((id) => memberNames.get(id) ?? 'Unbekannt')
        .join(', ');

    return new Map(
      allDays.map((day) => {
        const key = format(day, 'yyyy-MM-dd');
        let label = format(day, 'EEEE, d. MMMM yyyy', { locale: de });
        // Ohne bekannte Mitglieder wäre „frei“ geraten.
        if (memberNames.size > 0) {
          const shown = namesOf(blockersForDay.get(key) ?? []);
          const hidden = namesOf(hiddenBlockersForDay.get(key) ?? []);
          if (shown) label += `, belegt: ${shown}`;
          else label += hidden ? ', keine sichtbare Sperre' : ', frei';
          if (hidden) label += `; ausgeblendet und gesperrt: ${hidden}`;
        }
        const titles = bandEventsByDay.get(key)?.map((e) => e.title);
        if (titles) label += `; Termine: ${titles.join(', ')}`;
        return [key, label];
      }),
    );
  }, [allDays, memberNames, blockersForDay, hiddenBlockersForDay, bandEventsByDay]);

  // D-16: ein Tab-Stopp. Gemerkt wird die Zelle samt Monat, sonst bliebe er nach einem
  // Monatswechsel auf einem Nachbartag hängen.
  const monthKey = format(currentMonth, 'yyyy-MM');
  const [activeCell, setActiveCell] = useState<{ month: string; day: string } | null>(null);
  const today = new Date();
  const tabStopKey =
    activeCell?.month === monthKey && dayLabels.has(activeCell.day)
      ? activeCell.day
      : format(isSameMonth(today, currentMonth) ? today : startOfMonth(currentMonth), 'yyyy-MM-dd');
  const cellRefs = useRef(new Map<string, HTMLDivElement>());

  function handleCellKeyDown(e: KeyboardEvent<HTMLDivElement>, day: Date) {
    // Tasten auf einem Streifen gehören dem Streifen.
    if (e.target !== e.currentTarget) return;
    // Mit Strg, Alt oder Meta gehören Pfeile, Pos1 und Ende dem Fenster (Alt+Links: zurück).
    if (e.key !== 'Enter' && e.key !== ' ' && (e.ctrlKey || e.altKey || e.metaKey)) return;
    const index = allDays.indexOf(day);
    const weekStart = index - (index % 7);
    let next: number;
    switch (e.key) {
      case 'Enter':
      case ' ':
        e.preventDefault();
        onDayClick(day);
        return;
      case 'ArrowLeft':
        next = index - 1;
        break;
      case 'ArrowRight':
        next = index + 1;
        break;
      case 'ArrowUp':
        next = index - 7;
        break;
      case 'ArrowDown':
        next = index + 7;
        break;
      case 'Home':
        next = weekStart;
        break;
      case 'End':
        next = weekStart + 6;
        break;
      default:
        return;
    }
    e.preventDefault();
    // Am Rand bleibt der Fokus stehen, der Monat wechselt nicht.
    const target = allDays[next];
    if (target) cellRefs.current.get(format(target, 'yyyy-MM-dd'))?.focus();
  }

  return (
    <div className={cn('flex flex-col h-full', className)}>
      {/* Month navigation */}
      <div className="flex items-center justify-between px-1 pb-2 shrink-0">
        <button
          type="button"
          onClick={onPrevMonth}
          className="p-1.5 rounded hover:bg-accent transition-colors text-muted-foreground hover:text-accent-foreground"
          aria-label="Vorheriger Monat"
        >
          <ChevronLeft size={16} />
        </button>

        <div className="flex items-center gap-2">
          <span className="text-sm font-semibold capitalize">
            {format(currentMonth, 'MMMM yyyy', { locale: de })}
          </span>
          <button
            type="button"
            onClick={onToday}
            className="px-2 py-0.5 text-xs rounded border border-border hover:bg-accent transition-colors text-muted-foreground hover:text-accent-foreground"
          >
            Heute
          </button>
        </div>

        <button
          type="button"
          onClick={onNextMonth}
          className="p-1.5 rounded hover:bg-accent transition-colors text-muted-foreground hover:text-accent-foreground"
          aria-label="Nächster Monat"
        >
          <ChevronRight size={16} />
        </button>
      </div>

      <div
        role="grid"
        aria-label={`Sperrkalender ${format(currentMonth, 'MMMM yyyy', { locale: de })}`}
        className="flex-1 flex flex-col min-h-0"
      >
        {/* Weekday header */}
        <div role="row" className="grid grid-cols-7 border-b border-border shrink-0">
          {WEEKDAYS.map((wd) => (
            <div
              key={wd}
              role="columnheader"
              className="py-1.5 text-center text-xs font-medium text-muted-foreground"
            >
              {wd}
            </div>
          ))}
        </div>

        {/* Day grid */}
        <div
          role="rowgroup"
          className="flex-1 grid min-h-0"
          style={{ gridTemplateRows: `repeat(${weeks.length}, minmax(0, 1fr))` }}
        >
          {weeks.map((week) => (
            <div key={week[0].toISOString()} role="row" className="grid grid-cols-7">
              {week.map((day) => {
                const isCurrentMonth = isSameMonth(day, currentMonth);
                const isTodayDay = isToday(day);
                const dayKey = format(day, 'yyyy-MM-dd');
                const dayBlockers = blockersForDay.get(dayKey) ?? [];
                const dayBandEvents = bandEventsByDay.get(dayKey) ?? [];

                return (
                  <div
                    key={day.toISOString()}
                    ref={(el) => {
                      if (el) cellRefs.current.set(dayKey, el);
                      else cellRefs.current.delete(dayKey);
                    }}
                    role="gridcell"
                    tabIndex={dayKey === tabStopKey ? 0 : -1}
                    aria-label={dayLabels.get(dayKey)}
                    onClick={() => onDayClick(day)}
                    onFocus={(e) => {
                      if (e.target === e.currentTarget) {
                        setActiveCell({ month: monthKey, day: dayKey });
                      }
                    }}
                    onKeyDown={(e) => handleCellKeyDown(e, day)}
                    className={cn(
                      'border-b border-r border-border p-0.5 cursor-pointer',
                      'focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-foreground',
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
                          !isCurrentMonth && 'text-muted-foreground',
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
                        className="text-[9px] leading-tight truncate px-0.5"
                        style={{ color: EVENT_TYPE_COLORS[event.event_type] }}
                        title={`${event.event_type}: ${event.title}`}
                      >
                        {event.title}
                      </div>
                    ))}

                    {/* Blocker strips — Gantt-style */}
                    <div className="flex flex-col gap-px flex-1 min-h-0">
                      {dayBlockers.slice(0, 4).map(({ blocker, start, end }) => {
                        const color = memberColorMap[blocker.member_id] ?? '#6B7280';
                        const startsThisDay = isSameDay(start, day);
                        const endsThisDay = isSameDay(end, day);
                        const memberName = memberNames.get(blocker.member_id) ?? 'Unbekannt';

                        return (
                          <div
                            key={blocker.id}
                            role="button"
                            tabIndex={-1}
                            data-blocker-id={blocker.id}
                            aria-label={
                              blocker.title
                                ? `Sperre für ${memberName}: ${blocker.title}`
                                : `Sperre für ${memberName}`
                            }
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
                                onBlockerClick(blocker, e.currentTarget as HTMLElement, {
                                  keyboard: true,
                                  siblings: [blocker],
                                });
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
    </div>
  );
}
