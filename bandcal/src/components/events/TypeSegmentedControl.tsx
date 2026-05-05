import { EVENT_TYPE_COLORS, EVENT_TYPE_LABELS, type EventType } from '@/lib/api';
import { cn } from '@/lib/utils';

const EVENT_TYPES: EventType[] = ['Gig', 'Probe', 'Meeting', 'Sonstiges'];

interface TypeSegmentedControlProps {
  value: EventType | null;
  onChange: (type: EventType) => void;
  enabledTypes?: string[];
}

export function TypeSegmentedControl({ value, onChange, enabledTypes }: TypeSegmentedControlProps) {
  // Filter types: show enabled types + always show the currently selected type (for editing events with disabled types)
  const visibleTypes = enabledTypes
    ? EVENT_TYPES.filter((t) => enabledTypes.includes(t.toLowerCase()) || t === value)
    : EVENT_TYPES;

  return (
    <div role="group" aria-label="Termin-Typ" className="flex">
      {visibleTypes.map((type, index) => {
        const isSelected = value === type;
        const isFirst = index === 0;
        const isLast = index === visibleTypes.length - 1;

        return (
          <button
            key={type}
            type="button"
            aria-pressed={isSelected}
            onClick={() => onChange(type)}
            className={cn(
              'flex-1 py-1.5 px-3 text-sm font-medium transition-colors border border-border -ml-px first:ml-0',
              isFirst && 'rounded-l-md',
              isLast && 'rounded-r-md',
              isSelected
                ? 'text-white border-transparent'
                : 'bg-muted text-muted-foreground hover:text-foreground',
            )}
            style={
              isSelected
                ? { backgroundColor: EVENT_TYPE_COLORS[type], borderColor: EVENT_TYPE_COLORS[type] }
                : ({ '--hover-color': EVENT_TYPE_COLORS[type] } as React.CSSProperties)
            }
          >
            {EVENT_TYPE_LABELS[type]}
          </button>
        );
      })}
    </div>
  );
}
