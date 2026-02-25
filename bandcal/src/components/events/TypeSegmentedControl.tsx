import { EVENT_TYPE_COLORS, EVENT_TYPE_LABELS, type EventType } from '@/lib/api';
import { cn } from '@/lib/utils';

const EVENT_TYPES: EventType[] = ['Gig', 'Probe', 'Meeting', 'Sonstiges'];

interface TypeSegmentedControlProps {
  value: EventType | null;
  onChange: (type: EventType) => void;
}

export function TypeSegmentedControl({ value, onChange }: TypeSegmentedControlProps) {
  return (
    <div className="flex">
      {EVENT_TYPES.map((type, index) => {
        const isSelected = value === type;
        const isFirst = index === 0;
        const isLast = index === EVENT_TYPES.length - 1;

        return (
          <button
            key={type}
            type="button"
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
