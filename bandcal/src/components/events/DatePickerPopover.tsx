import { useState } from 'react';
import { Popover } from 'radix-ui';
import { Calendar, ChevronLeft, ChevronRight } from 'lucide-react';
import {
  format,
  addDays,
  addMonths,
  subMonths,
  startOfMonth,
  endOfMonth,
  startOfWeek,
  endOfWeek,
  eachDayOfInterval,
  isSameMonth,
  isSameDay,
  isToday,
} from 'date-fns';
import { de } from 'date-fns/locale';
import { cn } from '@/lib/utils';

interface DatePickerPopoverProps {
  value: Date | null;
  onChange: (date: Date) => void;
  placeholder?: string;
  ariaLabel?: string;
}

export function DatePickerPopover({
  value,
  onChange,
  placeholder = 'Datum wählen',
  ariaLabel,
}: DatePickerPopoverProps) {
  const [open, setOpen] = useState(false);
  const [viewMonth, setViewMonth] = useState<Date>(value ?? new Date());
  const [focusedDay, setFocusedDay] = useState<Date>(value ?? new Date());

  const monthStart = startOfMonth(viewMonth);
  const monthEnd = endOfMonth(viewMonth);
  const calStart = startOfWeek(monthStart, { weekStartsOn: 1 });
  const calEnd = endOfWeek(monthEnd, { weekStartsOn: 1 });
  const days = eachDayOfInterval({ start: calStart, end: calEnd });

  const weeks: Date[][] = [];
  for (let i = 0; i < days.length; i += 7) {
    weeks.push(days.slice(i, i + 7));
  }

  const weekdays = ['Mo', 'Di', 'Mi', 'Do', 'Fr', 'Sa', 'So'];

  function handleDayClick(day: Date) {
    onChange(day);
    setOpen(false);
  }

  function handlePrevMonth() {
    setViewMonth((prev) => subMonths(prev, 1));
  }

  function handleNextMonth() {
    setViewMonth((prev) => addMonths(prev, 1));
  }

  function handleGridKeyDown(e: React.KeyboardEvent<HTMLDivElement>) {
    let next: Date | null = null;
    switch (e.key) {
      case 'ArrowLeft':
        next = addDays(focusedDay, -1);
        break;
      case 'ArrowRight':
        next = addDays(focusedDay, 1);
        break;
      case 'ArrowUp':
        next = addDays(focusedDay, -7);
        break;
      case 'ArrowDown':
        next = addDays(focusedDay, 7);
        break;
      case 'Home':
        next = startOfWeek(focusedDay, { weekStartsOn: 1 });
        break;
      case 'End':
        next = endOfWeek(focusedDay, { weekStartsOn: 1 });
        break;
    }
    if (next) {
      e.preventDefault();
      setFocusedDay(next);
      if (!isSameMonth(next, viewMonth)) {
        setViewMonth(startOfMonth(next));
      }
    }
  }

  // When popover opens, sync view + focus to selected value
  function handleOpenChange(newOpen: boolean) {
    if (newOpen) {
      const anchor = value ?? new Date();
      setViewMonth(anchor);
      setFocusedDay(anchor);
    }
    setOpen(newOpen);
  }

  return (
    <Popover.Root open={open} onOpenChange={handleOpenChange}>
      <Popover.Trigger asChild>
        <button
          type="button"
          aria-label={ariaLabel}
          className={cn(
            'flex items-center justify-between w-full h-9 px-3 rounded-md border border-input bg-transparent text-sm',
            'hover:border-ring/50 focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px] transition-colors',
            !value && 'text-muted-foreground',
          )}
        >
          <span>{value ? format(value, 'dd.MM.yyyy', { locale: de }) : placeholder}</span>
          <Calendar size={14} className="text-muted-foreground flex-shrink-0" />
        </button>
      </Popover.Trigger>

      <Popover.Portal>
        <Popover.Content
          className="z-[100] w-[280px] rounded-md border border-border bg-popover text-popover-foreground shadow-lg p-3"
          align="start"
          sideOffset={4}
          avoidCollisions
        >
          {/* Month navigation header */}
          <div className="flex items-center justify-between mb-3">
            <button
              type="button"
              onClick={handlePrevMonth}
              className="p-1 rounded hover:bg-accent hover:text-accent-foreground transition-colors"
              aria-label="Vorheriger Monat"
            >
              <ChevronLeft size={14} />
            </button>
            <span className="text-sm font-medium">
              {format(viewMonth, 'MMMM yyyy', { locale: de })}
            </span>
            <button
              type="button"
              onClick={handleNextMonth}
              className="p-1 rounded hover:bg-accent hover:text-accent-foreground transition-colors"
              aria-label="Nächster Monat"
            >
              <ChevronRight size={14} />
            </button>
          </div>

          {/* Weekday header */}
          <div role="row" className="grid grid-cols-7 mb-1">
            {weekdays.map((wd) => (
              <div
                key={wd}
                role="columnheader"
                className="text-center text-xs font-medium text-muted-foreground py-1"
              >
                {wd}
              </div>
            ))}
          </div>

          {/* Day grid */}
          <div
            role="grid"
            aria-label="Datum wählen"
            tabIndex={-1}
            onKeyDown={handleGridKeyDown}
            className="grid grid-cols-7 gap-y-0.5"
          >
            {weeks.map((week, weekIdx) => (
              <div key={weekIdx} role="row" className="contents">
                {week.map((day) => {
                  const isCurrentMonth = isSameMonth(day, viewMonth);
                  const isSelected = value ? isSameDay(day, value) : false;
                  const isTodayDay = isToday(day);
                  const isFocused = isSameDay(day, focusedDay);

                  return (
                    <div key={day.toISOString()} role="gridcell" aria-selected={isSelected}>
                      <button
                        type="button"
                        tabIndex={isFocused ? 0 : -1}
                        aria-label={format(day, 'EEEE, d. MMMM yyyy', { locale: de })}
                        onClick={() => handleDayClick(day)}
                        onFocus={() => setFocusedDay(day)}
                        className={cn(
                          'h-8 w-full text-xs rounded transition-colors',
                          !isCurrentMonth && 'text-muted-foreground',
                          isCurrentMonth &&
                            !isSelected &&
                            'hover:bg-accent hover:text-accent-foreground',
                          isTodayDay && !isSelected && 'ring-1 ring-primary',
                          isSelected && 'bg-primary text-primary-foreground',
                        )}
                      >
                        {format(day, 'd')}
                      </button>
                    </div>
                  );
                })}
              </div>
            ))}
          </div>
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  );
}
