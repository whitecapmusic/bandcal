import { useState } from 'react';
import { ChevronLeft, ChevronRight } from 'lucide-react';
import {
  format,
  addMonths,
  subMonths,
  addWeeks,
  subWeeks,
  addYears,
  subYears,
  startOfWeek,
  endOfWeek,
  getYear,
} from 'date-fns';
import { de } from 'date-fns/locale';
import { type BandEvent, type Blocker, type Member, type EventConflict } from '@/lib/api';
import { CalendarMonth } from './CalendarMonth';
import { CalendarWeek } from './CalendarWeek';
import { CalendarYear } from './CalendarYear';
import { cn } from '@/lib/utils';

type ViewMode = 'month' | 'week' | 'year';

interface CalendarViewProps {
  events: BandEvent[];
  onDayClick: (date: Date) => void;
  onEventClick: (event: BandEvent, el: HTMLElement) => void;
  onMonthClick?: (date: Date) => void;
  /** Map of eventId -> EventConflict[] passed down to month/week views for conflict indicators */
  conflictMap?: Map<number, EventConflict[]>;
  /** Blocker data for rendering member availability bars */
  blockers?: Blocker[];
  /** Member data for resolving blocker member names */
  members?: Member[];
}

function getPeriodLabel(viewMode: ViewMode, currentDate: Date): string {
  if (viewMode === 'month') {
    return format(currentDate, 'MMMM yyyy', { locale: de });
  }
  if (viewMode === 'week') {
    const weekStart = startOfWeek(currentDate, { weekStartsOn: 1 });
    const weekEnd = endOfWeek(currentDate, { weekStartsOn: 1 });
    const startStr = format(weekStart, 'd. MMM', { locale: de });
    const endStr = format(weekEnd, 'd. MMM yyyy', { locale: de });
    return `${startStr} – ${endStr}`;
  }
  // year
  return String(getYear(currentDate));
}

function navigate(viewMode: ViewMode, currentDate: Date, direction: 'prev' | 'next'): Date {
  const fn = direction === 'prev';
  if (viewMode === 'month') return fn ? subMonths(currentDate, 1) : addMonths(currentDate, 1);
  if (viewMode === 'week') return fn ? subWeeks(currentDate, 1) : addWeeks(currentDate, 1);
  return fn ? subYears(currentDate, 1) : addYears(currentDate, 1);
}

const VIEW_LABELS: Record<ViewMode, string> = {
  week: 'Woche',
  month: 'Monat',
  year: 'Jahr',
};
const VIEW_ORDER: ViewMode[] = ['week', 'month', 'year'];

export function CalendarView({
  events,
  onDayClick,
  onEventClick,
  conflictMap,
  blockers,
  members,
}: CalendarViewProps) {
  const [viewMode, setViewMode] = useState<ViewMode>('month');
  const [currentDate, setCurrentDate] = useState<Date>(new Date());
  const [focusedDate, setFocusedDate] = useState<Date>(new Date());

  function handleMonthChangeFromKeyboard(newDate: Date) {
    setCurrentDate(newDate);
    setFocusedDate(newDate);
  }

  function handleToday() {
    const today = new Date();
    setCurrentDate(today);
    setFocusedDate(today);
  }

  function handlePrev() {
    setCurrentDate((prev) => navigate(viewMode, prev, 'prev'));
  }

  function handleNext() {
    setCurrentDate((prev) => navigate(viewMode, prev, 'next'));
  }

  function handleMonthClick(date: Date) {
    setCurrentDate(date);
    setViewMode('month');
  }

  const periodLabel = getPeriodLabel(viewMode, currentDate);

  return (
    <div className="flex flex-col flex-1 min-h-0 border border-border rounded-lg overflow-hidden">
      {/* Calendar header */}
      <div className="flex items-center justify-between px-4 py-2 border-b border-border bg-card flex-shrink-0">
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

        {/* Right: View toggle segmented control */}
        <div
          role="group"
          aria-label="Kalenderansicht"
          className="flex items-center gap-0.5 bg-muted rounded-md p-0.5"
        >
          {VIEW_ORDER.map((mode) => (
            <button
              key={mode}
              type="button"
              onClick={() => setViewMode(mode)}
              aria-pressed={viewMode === mode}
              className={cn(
                'px-3 py-1 text-xs font-medium rounded-sm transition-colors',
                viewMode === mode
                  ? 'bg-card text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              {VIEW_LABELS[mode]}
            </button>
          ))}
        </div>
      </div>

      {/* Calendar content */}
      <div className="flex-1 min-h-0 flex flex-col">
        {viewMode === 'month' && (
          <CalendarMonth
            currentDate={currentDate}
            focusedDate={focusedDate}
            onFocusedDateChange={setFocusedDate}
            onMonthChange={handleMonthChangeFromKeyboard}
            events={events}
            onDayClick={onDayClick}
            onEventClick={onEventClick}
            conflictMap={conflictMap}
            blockers={blockers}
            members={members}
          />
        )}
        {viewMode === 'week' && (
          <CalendarWeek
            currentDate={currentDate}
            events={events}
            onSlotClick={onDayClick}
            onEventClick={onEventClick}
            conflictMap={conflictMap}
            blockers={blockers}
            members={members}
          />
        )}
        {viewMode === 'year' && (
          <CalendarYear
            year={getYear(currentDate)}
            events={events}
            onMonthClick={handleMonthClick}
          />
        )}
      </div>
    </div>
  );
}
