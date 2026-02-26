import { useMemo } from 'react';
import { format } from 'date-fns';
import { parseLocalISO } from '@/lib/dates';
import { de } from 'date-fns/locale';
import { Check, MapPin, TriangleAlert, Trash2 } from 'lucide-react';
import { toast } from 'sonner';
import { type ICloudEvent, type ICloudChangeInfo } from '@/lib/api';
import { cn } from '@/lib/utils';

interface ImportListViewProps {
  events: ICloudEvent[];
  selectedIds: Set<number>;
  onToggleSelect: (id: number) => void;
  onSelectAll: () => void;
  onDeselectAll: () => void;
  onForwardSingle: (event: ICloudEvent) => void;
  changeMap: Map<number, ICloudChangeInfo>;
}

function formatEventTime(startAt: string, endAt: string): string {
  try {
    const start = parseLocalISO(startAt);
    const end = parseLocalISO(endAt);
    const dayStr = format(start, 'EEEEEE. d. MMM yyyy', { locale: de });
    const startTime = format(start, 'HH:mm');
    const endTime = format(end, 'HH:mm');
    return `${dayStr}, ${startTime} \u2013 ${endTime}`;
  } catch {
    return startAt;
  }
}

export function ImportListView({
  events,
  selectedIds,
  onToggleSelect,
  onSelectAll,
  onDeselectAll,
  onForwardSingle,
  changeMap,
}: ImportListViewProps) {
  const sortedEvents = useMemo(
    () => [...events].sort((a, b) => a.startAt.localeCompare(b.startAt)),
    [events],
  );

  const selectableCount = useMemo(
    () => events.filter((e) => e.forwardedEventId === null).length,
    [events],
  );

  const hasSelection = selectedIds.size > 0;

  return (
    <div className="flex flex-col gap-2">
      {/* Header area with select all / deselect all */}
      {selectableCount > 0 && (
        <div className="flex items-center gap-2 px-1">
          <button
            type="button"
            onClick={hasSelection ? onDeselectAll : onSelectAll}
            className="text-xs font-medium text-primary hover:underline"
          >
            {hasSelection ? 'Auswahl aufheben' : 'Alle auswählen'}
          </button>
          {hasSelection && (
            <span className="text-xs text-muted-foreground">({selectedIds.size} ausgewählt)</span>
          )}
        </div>
      )}

      {/* Event rows */}
      <div className="space-y-1">
        {sortedEvents.map((event) => {
          const isForwarded = event.forwardedEventId !== null;
          const isSelected = selectedIds.has(event.id);

          const changeInfo = changeMap.get(event.id);

          return (
            <div
              key={event.id}
              role="button"
              tabIndex={0}
              className={cn(
                'flex items-center gap-3 px-3 py-2.5 rounded-lg border transition-colors cursor-pointer',
                isForwarded
                  ? 'bg-muted/40 border-border/50 opacity-60 cursor-default'
                  : isSelected
                    ? 'bg-primary/5 border-primary/30'
                    : 'bg-card border-border hover:bg-accent/30',
              )}
              onClick={() => {
                if (isForwarded) {
                  toast.info('Dieser Termin wurde bereits weitergeleitet', { duration: 3000 });
                } else {
                  onForwardSingle(event);
                }
              }}
              onKeyDown={(e) => {
                if (e.key === 'Enter' || e.key === ' ') {
                  e.preventDefault();
                  if (isForwarded) {
                    toast.info('Dieser Termin wurde bereits weitergeleitet', { duration: 3000 });
                  } else {
                    onForwardSingle(event);
                  }
                }
              }}
            >
              {/* Checkbox or forwarded badge */}
              <div className="flex-shrink-0">
                {isForwarded ? (
                  <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-600 text-[10px] font-medium">
                    <Check size={10} />
                    Weitergeleitet
                  </span>
                ) : (
                  <button
                    type="button"
                    onClick={(e) => {
                      e.stopPropagation();
                      onToggleSelect(event.id);
                    }}
                    className={cn(
                      'w-5 h-5 rounded border-2 flex items-center justify-center transition-colors',
                      isSelected
                        ? 'bg-primary border-primary text-primary-foreground'
                        : 'border-border hover:border-primary/50',
                    )}
                    aria-label={isSelected ? 'Abwählen' : 'Auswählen'}
                  >
                    {isSelected && <Check size={12} />}
                  </button>
                )}
              </div>

              {/* Event details */}
              <div className="flex-1 min-w-0">
                <div className="flex items-center gap-2">
                  <span
                    className={cn('text-sm font-semibold truncate', isForwarded && 'line-through')}
                  >
                    {event.title}
                  </span>
                  {/* Change detection badges */}
                  {changeInfo?.changeType === 'modified' && (
                    <span className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400 text-[10px] font-medium flex-shrink-0">
                      <TriangleAlert size={10} />
                      Aenderung erkannt
                    </span>
                  )}
                  {changeInfo?.changeType === 'deleted' && (
                    <span className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full bg-red-500/15 text-red-600 dark:text-red-400 text-[10px] font-medium flex-shrink-0">
                      <Trash2 size={10} />
                      Im Quellkalender geloescht
                    </span>
                  )}
                </div>
                <div className="flex items-center gap-3 mt-0.5">
                  <span className="text-xs text-muted-foreground">
                    {formatEventTime(event.startAt, event.endAt)}
                  </span>
                  {event.location && (
                    <span className="inline-flex items-center gap-0.5 text-xs text-muted-foreground">
                      <MapPin size={10} />
                      {event.location}
                    </span>
                  )}
                </div>
              </div>
            </div>
          );
        })}
      </div>
    </div>
  );
}
