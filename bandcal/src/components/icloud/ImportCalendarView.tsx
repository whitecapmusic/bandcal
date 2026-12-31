import { useState, useEffect, useMemo, useCallback, useRef } from 'react';
import {
  startOfMonth,
  endOfMonth,
  startOfWeek,
  endOfWeek,
  eachDayOfInterval,
  isSameMonth,
  isToday,
  startOfDay,
  endOfDay,
  format,
  addMonths,
  subMonths,
} from 'date-fns';
import { de } from 'date-fns/locale';
import { ChevronLeft, ChevronRight, Eye, EyeOff, Check, TriangleAlert, Trash2 } from 'lucide-react';
import { toast } from 'sonner';
import {
  api,
  type ICloudEvent,
  type ICloudChangeInfo,
  type BandEvent,
  type Blocker,
  type Member,
  EVENT_TYPE_COLORS,
} from '@/lib/api';
import { cn } from '@/lib/utils';
import { showApiError } from '@/lib/errors';
import { loadErrorId } from '@/lib/loadErrorId';
import { useEventHidden } from '@/lib/pendingDeletes';
import { parseLocalISO } from '@/lib/dates';
import { useReloadAfterSync } from '@/hooks/useReloadAfterSync';

interface ImportCalendarViewProps {
  events: ICloudEvent[];
  selectedIds: Set<number>;
  onToggleSelect: (id: number) => void;
  onForwardSingle: (event: ICloudEvent) => void;
  changeMap: Map<number, ICloudChangeInfo>;
}

const WEEKDAYS = ['Mo', 'Di', 'Mi', 'Do', 'Fr', 'Sa', 'So'];
const MAX_VISIBLE_EVENTS = 3;
const ICLOUD_EVENT_COLOR = '#0EA5E9'; // sky-500 — distinct cyan/blue for iCloud events

function chunkArray<T>(arr: T[], size: number): T[][] {
  const chunks: T[][] = [];
  for (let i = 0; i < arr.length; i += size) {
    chunks.push(arr.slice(i, i + size));
  }
  return chunks;
}

function getICloudEventsForDay(events: ICloudEvent[], day: Date): ICloudEvent[] {
  const dayStart = startOfDay(day);
  const dayEnd = endOfDay(day);
  return events.filter((e) => {
    try {
      const start = parseLocalISO(e.startAt);
      const end = parseLocalISO(e.endAt);
      return start <= dayEnd && end >= dayStart;
    } catch {
      return false;
    }
  });
}

function getBandEventsForDay(events: BandEvent[], day: Date): BandEvent[] {
  const dayStart = startOfDay(day);
  const dayEnd = endOfDay(day);
  return events.filter((e) => {
    try {
      const start = parseLocalISO(e.start_at);
      const end = parseLocalISO(e.end_at);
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
      const start = parseLocalISO(b.start_at);
      const end = parseLocalISO(b.end_at);
      return start <= dayEnd && end >= dayStart;
    } catch {
      return false;
    }
  });
}

export function ImportCalendarView({
  events,
  selectedIds,
  onToggleSelect,
  onForwardSingle,
  changeMap,
}: ImportCalendarViewProps) {
  const [currentDate, setCurrentDate] = useState<Date>(new Date());
  const [showBandCal, setShowBandCal] = useState(true);
  const [showBlockers, setShowBlockers] = useState(true);

  // Overlay data
  const [bandEvents, setBandEvents] = useState<BandEvent[]>([]);
  const [blockers, setBlockers] = useState<Blocker[]>([]);
  const [members, setMembers] = useState<Member[]>([]);

  // D-40: Gerade gelöschte Termine fehlen auch im Überblick.
  const isEventHidden = useEventHidden();
  const visibleBandEvents = bandEvents.filter((e) => !isEventHidden(e));

  // Mount guard and generation counter: no setState after unmount, and only the
  // newest load writes the overlay.
  const isMountedRef = useRef(true);
  const loadGenRef = useRef(0);

  const loadOverlayData = useCallback(async () => {
    const myGen = ++loadGenRef.current;
    try {
      const [evts, blkrs, mbrs] = await Promise.all([
        api.listEvents(),
        api.listBlockers(undefined, true),
        api.listMembers(),
      ]);
      if (!isMountedRef.current || myGen !== loadGenRef.current) return;
      setBandEvents(evts);
      setBlockers(blkrs);
      setMembers(mbrs);
    } catch (err) {
      if (!isMountedRef.current || myGen !== loadGenRef.current) return;
      showApiError(err, 'Kalender-Overlay konnte nicht geladen werden', { id: loadErrorId(err) });
    }
  }, []);

  useEffect(() => {
    isMountedRef.current = true;
    void loadOverlayData();
    return () => {
      isMountedRef.current = false;
    };
  }, [loadOverlayData]);

  // Die Overlays haben nichts Fokussierbares, den Fokus regelt der ImportTab.
  useReloadAfterSync(loadOverlayData, () => null);

  // Build member name map for blocker labels
  const memberNameMap = useMemo(() => {
    const map = new Map<number, string>();
    for (const m of members) {
      map.set(m.id, m.name);
    }
    return map;
  }, [members]);

  // Calendar grid setup — memoized so 6+ date-fns calls + the chunk pass
  // do not rerun on every parent re-render (events/blockers updates).
  const weeks = useMemo(() => {
    const monthStart = startOfMonth(currentDate);
    const monthEnd = endOfMonth(currentDate);
    const calStart = startOfWeek(monthStart, { weekStartsOn: 1 });
    const calEnd = endOfWeek(monthEnd, { weekStartsOn: 1 });
    const allDays = eachDayOfInterval({ start: calStart, end: calEnd });
    return chunkArray(allDays, 7);
  }, [currentDate]);

  const periodLabel = format(currentDate, 'MMMM yyyy', { locale: de });

  function handlePrev() {
    setCurrentDate((prev) => subMonths(prev, 1));
  }

  function handleNext() {
    setCurrentDate((prev) => addMonths(prev, 1));
  }

  function handleToday() {
    setCurrentDate(new Date());
  }

  return (
    <div className="flex flex-col flex-1 min-h-0 border border-border rounded-lg overflow-hidden">
      {/* Calendar header */}
      <div className="flex items-center justify-between px-4 py-2 border-b border-border bg-card flex-shrink-0 flex-wrap gap-2">
        {/* Left: Heute + navigation arrows */}
        <div className="flex items-center gap-1">
          <button
            type="button"
            onClick={handleToday}
            className="px-3 py-1 text-sm rounded-md border border-border hover:bg-accent hover:text-accent-foreground transition-colors font-medium"
          >
            Heute
          </button>
          <button
            type="button"
            onClick={handlePrev}
            className="p-1.5 rounded-md hover:bg-accent transition-colors text-muted-foreground hover:text-accent-foreground"
            aria-label="Zurück"
          >
            <ChevronLeft size={16} />
          </button>
          <button
            type="button"
            onClick={handleNext}
            className="p-1.5 rounded-md hover:bg-accent transition-colors text-muted-foreground hover:text-accent-foreground"
            aria-label="Vor"
          >
            <ChevronRight size={16} />
          </button>
        </div>

        {/* Center: Period label */}
        <span className="text-sm font-semibold capitalize">{periodLabel}</span>

        {/* Right: Overlay toggles */}
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => setShowBandCal((prev) => !prev)}
            aria-pressed={showBandCal}
            className={cn(
              'inline-flex items-center gap-1.5 px-2.5 py-1 rounded-md text-xs font-medium transition-colors border',
              showBandCal
                ? 'bg-primary/10 text-primary border-primary/30'
                : 'text-muted-foreground border-border hover:border-muted-foreground',
            )}
          >
            {showBandCal ? <Eye size={12} /> : <EyeOff size={12} />}
            BandCal-Termine
          </button>
          <button
            type="button"
            onClick={() => setShowBlockers((prev) => !prev)}
            aria-pressed={showBlockers}
            className={cn(
              'inline-flex items-center gap-1.5 px-2.5 py-1 rounded-md text-xs font-medium transition-colors border',
              showBlockers
                ? 'bg-red-500/10 text-red-500 border-red-500/30'
                : 'text-muted-foreground border-border hover:border-muted-foreground',
            )}
          >
            {showBlockers ? <Eye size={12} /> : <EyeOff size={12} />}
            Blocker
          </button>
        </div>
      </div>

      {/* Weekday header */}
      <div className="grid grid-cols-7 border-b border-border">
        {WEEKDAYS.map((wd) => (
          <div key={wd} className="py-2 text-center text-xs font-medium text-muted-foreground">
            {wd}
          </div>
        ))}
      </div>

      {/* Day grid */}
      <div
        className="flex-1 grid"
        style={{ gridTemplateRows: `repeat(${weeks.length}, minmax(100px, 1fr))` }}
      >
        {weeks.map((week) => (
          <div key={week[0].toISOString()} className="grid grid-cols-7">
            {week.map((day) => {
              const isCurrentMonth = isSameMonth(day, currentDate);
              const isTodayDay = isToday(day);
              const dayICloudEvents = getICloudEventsForDay(events, day);
              const dayBandEvents = showBandCal ? getBandEventsForDay(visibleBandEvents, day) : [];
              const dayBlockers = showBlockers ? getBlockersForDay(blockers, day) : [];

              // Unique blocker member names for this day
              const blockerMembers =
                dayBlockers.length > 0
                  ? [...new Set(dayBlockers.map((b) => memberNameMap.get(b.member_id) ?? '?'))]
                  : [];

              const visibleICloud = dayICloudEvents.slice(0, MAX_VISIBLE_EVENTS);
              const hiddenCount = dayICloudEvents.length - visibleICloud.length;

              return (
                <div
                  key={day.toISOString()}
                  className={cn(
                    'border-b border-r border-border p-1',
                    'flex flex-col gap-0.5 min-h-[100px] relative',
                    !isCurrentMonth && 'bg-muted/30',
                  )}
                >
                  {/* Day number */}
                  <div className="flex items-center justify-center w-full mb-0.5">
                    <span
                      className={cn(
                        'text-xs font-medium w-6 h-6 flex items-center justify-center rounded-full',
                        !isCurrentMonth && 'text-muted-foreground',
                        isCurrentMonth && !isTodayDay && 'text-foreground',
                        isTodayDay && 'bg-primary text-primary-foreground ring-2 ring-primary',
                      )}
                    >
                      {format(day, 'd')}
                    </span>
                  </div>

                  {/* Blocker bars (red, semi-transparent) — topmost layer */}
                  {blockerMembers.length > 0 && (
                    <div className="flex flex-col gap-px mb-0.5">
                      {blockerMembers.map((name) => (
                        <div
                          key={name}
                          className="h-2 rounded-sm"
                          style={{ backgroundColor: '#DC2626', opacity: 0.35 }}
                          title={`Blocker: ${name}`}
                        />
                      ))}
                    </div>
                  )}

                  {/* BandCal events overlay (semi-transparent background) */}
                  {dayBandEvents.length > 0 && (
                    <div className="flex flex-col gap-0.5 mb-0.5">
                      {dayBandEvents.slice(0, 2).map((be) => (
                        <div
                          key={be.id}
                          className="px-1 py-0.5 rounded-sm text-[10px] truncate"
                          style={{
                            backgroundColor: EVENT_TYPE_COLORS[be.event_type] + '40',
                            color: EVENT_TYPE_COLORS[be.event_type],
                            opacity: 0.4,
                          }}
                          title={`BandCal: ${be.title}`}
                        >
                          {be.title}
                        </div>
                      ))}
                    </div>
                  )}

                  {/* iCloud events (primary content) */}
                  <div className="flex flex-col gap-0.5 flex-1 min-h-0">
                    {visibleICloud.map((event) => {
                      const isForwarded = event.forwardedEventId !== null;
                      const isSelected = selectedIds.has(event.id);
                      const eventChangeInfo = changeMap.get(event.id);

                      return (
                        <div
                          key={event.id}
                          role="button"
                          tabIndex={0}
                          onClick={(e) => {
                            e.stopPropagation();
                            if (isForwarded) {
                              toast.info('Dieser Termin wurde bereits weitergeleitet', {
                                duration: 3000,
                              });
                            } else {
                              onForwardSingle(event);
                            }
                          }}
                          onKeyDown={(e) => {
                            // Nur eigene Tasten, die Auswahlbox darin bedient sich selbst.
                            if (e.target !== e.currentTarget) return;
                            if (e.key === 'Enter' || e.key === ' ') {
                              // Sonst trifft die Taste den Knopf im Dialog, der dabei den
                              // Fokus nimmt, und schließt ihn sofort wieder.
                              e.preventDefault();
                              e.stopPropagation();
                              if (isForwarded) {
                                toast.info('Dieser Termin wurde bereits weitergeleitet', {
                                  duration: 3000,
                                });
                              } else {
                                onForwardSingle(event);
                              }
                            }
                          }}
                          className={cn(
                            'relative px-1 py-0.5 rounded-sm cursor-pointer select-none',
                            'min-w-0 w-full overflow-hidden flex items-center gap-0.5',
                            'transition-[filter] hover:brightness-110',
                            isForwarded && 'opacity-40 cursor-default',
                          )}
                          style={{
                            backgroundColor: isForwarded ? '#9CA3AF80' : ICLOUD_EVENT_COLOR + 'D9',
                          }}
                          title={event.title}
                        >
                          {/* Checkbox overlay for batch select */}
                          {!isForwarded && (
                            <button
                              type="button"
                              onClick={(e) => {
                                e.stopPropagation();
                                onToggleSelect(event.id);
                              }}
                              className={cn(
                                'w-3.5 h-3.5 rounded-sm border flex-shrink-0 flex items-center justify-center',
                                isSelected
                                  ? 'bg-primary border-primary text-primary-foreground'
                                  : 'border-white/60 hover:border-white',
                              )}
                              aria-label={isSelected ? 'Abwählen' : 'Auswählen'}
                            >
                              {isSelected && <Check size={8} />}
                            </button>
                          )}
                          <span
                            className={cn(
                              'text-white text-xs leading-tight truncate flex-1 min-w-0',
                              isForwarded && 'line-through',
                            )}
                          >
                            {event.title}
                          </span>
                          {/* Change detection icon overlay */}
                          {eventChangeInfo?.changeType === 'modified' && (
                            <span title="Änderung erkannt" className="flex-shrink-0">
                              <TriangleAlert size={10} className="text-amber-300" />
                            </span>
                          )}
                          {eventChangeInfo?.changeType === 'deleted' && (
                            <span title="Im Quellkalender gelöscht" className="flex-shrink-0">
                              <Trash2 size={10} className="text-red-300" />
                            </span>
                          )}
                        </div>
                      );
                    })}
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
