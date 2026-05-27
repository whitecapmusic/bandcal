import { useEffect, useState } from 'react';
import { DatePickerPopover } from '@/components/events/DatePickerPopover';

interface BlockerRecurrenceSectionProps {
  recurrencePattern: '' | 'Weekly' | 'Monthly';
  onRecurrencePatternChange: (pattern: '' | 'Weekly' | 'Monthly') => void;
  recurrenceEndType: 'count' | 'date';
  onRecurrenceEndTypeChange: (type: 'count' | 'date') => void;
  recurrenceCount: number;
  onRecurrenceCountChange: (count: number) => void;
  recurrenceEndDate: Date | null;
  onRecurrenceEndDateChange: (date: Date | null) => void;
}

export function BlockerRecurrenceSection({
  recurrencePattern,
  onRecurrencePatternChange,
  recurrenceEndType,
  onRecurrenceEndTypeChange,
  recurrenceCount,
  onRecurrenceCountChange,
  recurrenceEndDate,
  onRecurrenceEndDateChange,
}: BlockerRecurrenceSectionProps) {
  // Mid-typing-tolerant count input: keep a local string so the user can clear
  // and retype larger numbers ("3" -> "" -> "12") without the clamp snapping
  // to 2 on every keystroke. Clamp + commit upstream onBlur or when a valid
  // in-range number is typed.
  const [countStr, setCountStr] = useState<string>(String(recurrenceCount));
  useEffect(() => {
    setCountStr(String(recurrenceCount));
  }, [recurrenceCount]);

  function commitCount(raw: string) {
    const n = Number(raw);
    if (Number.isFinite(n) && n >= 2 && n <= 52) {
      const clamped = Math.floor(n);
      onRecurrenceCountChange(clamped);
      setCountStr(String(clamped));
    } else {
      // Reset display to the last committed value on invalid blur input.
      setCountStr(String(recurrenceCount));
    }
  }

  return (
    <div className="space-y-3">
      <div className="space-y-1.5">
        <span className="text-sm font-medium">Wiederholung</span>
        <select
          value={recurrencePattern}
          onChange={(e) => onRecurrencePatternChange(e.target.value as '' | 'Weekly' | 'Monthly')}
          aria-label="Wiederholung"
          className="w-full h-9 rounded-md border border-input bg-background px-3 text-sm focus:outline-none focus:ring-1 focus:ring-ring"
        >
          <option value="">Keine</option>
          <option value="Weekly">Wöchentlich</option>
          <option value="Monthly">Monatlich</option>
        </select>
      </div>

      {recurrencePattern && (
        <div className="space-y-2 pl-3 border-l-2 border-border">
          <span className="text-xs font-medium text-muted-foreground">Endet</span>
          <div className="flex items-center gap-3">
            <label className="flex items-center gap-1.5 text-sm cursor-pointer">
              <input
                type="radio"
                name="rec-end"
                checked={recurrenceEndType === 'count'}
                onChange={() => onRecurrenceEndTypeChange('count')}
                style={{ accentColor: 'hsl(var(--primary))' }}
              />
              Anzahl
            </label>
            <label className="flex items-center gap-1.5 text-sm cursor-pointer">
              <input
                type="radio"
                name="rec-end"
                checked={recurrenceEndType === 'date'}
                onChange={() => onRecurrenceEndTypeChange('date')}
                style={{ accentColor: 'hsl(var(--primary))' }}
              />
              Bis Datum
            </label>
          </div>

          {recurrenceEndType === 'count' ? (
            <div className="flex items-center gap-2">
              <input
                type="number"
                min={2}
                max={52}
                value={countStr}
                onChange={(e) => {
                  const next = e.target.value;
                  setCountStr(next);
                  // If the user typed a valid in-range integer, propagate
                  // upstream immediately; otherwise wait for blur.
                  if (next === '') return;
                  const n = Number(next);
                  if (Number.isFinite(n) && n >= 2 && n <= 52) {
                    onRecurrenceCountChange(Math.floor(n));
                  }
                }}
                onBlur={(e) => commitCount(e.target.value)}
                aria-label="Anzahl Wiederholungen"
                className="w-20 h-8 rounded-md border border-input bg-transparent px-2 text-sm focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px]"
              />
              <span className="text-sm text-muted-foreground">Wiederholungen</span>
            </div>
          ) : (
            <DatePickerPopover
              value={recurrenceEndDate}
              onChange={onRecurrenceEndDateChange}
              placeholder="Enddatum der Serie"
              ariaLabel="Bis-Datum"
            />
          )}
        </div>
      )}
    </div>
  );
}
