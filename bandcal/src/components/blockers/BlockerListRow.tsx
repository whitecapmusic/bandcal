import { memo, useMemo, useState } from 'react';
import { format, isSameDay } from 'date-fns';
import { parseLocalISO } from '@/lib/dates';
import { de } from 'date-fns/locale';
import { Rss, PenLine, Lock, ChevronDown, ChevronUp } from 'lucide-react';
import { type Blocker } from '@/lib/api';
import { cn } from '@/lib/utils';

interface BlockerListRowProps {
  blocker: Blocker;
  memberName: string;
  memberColor: string;
  onEdit: (blocker: Blocker) => void;
  onDelete: (blocker: Blocker) => void;
  /** Wechselt der Wert, klappt die Zeile auf. */
  revealToken?: number;
}

function formatDateRange(startIso: string, endIso: string): string {
  try {
    const start = parseLocalISO(startIso);
    const end = parseLocalISO(endIso);
    if (isSameDay(start, end)) {
      return format(start, 'dd.MM.yyyy', { locale: de });
    }
    return `${format(start, 'dd.MM.', { locale: de })} \u2013 ${format(end, 'dd.MM.yyyy', { locale: de })}`;
  } catch {
    return startIso;
  }
}

export const BlockerListRow = memo(function BlockerListRow({
  blocker,
  memberName,
  memberColor,
  onEdit,
  onDelete,
  revealToken,
}: BlockerListRowProps) {
  const [expanded, setExpanded] = useState(false);
  // Nur ein Wechsel zählt: Eine neu eingehängte Zeile klappt nicht von selbst auf.
  const [seenToken, setSeenToken] = useState(revealToken);
  if (revealToken !== seenToken) {
    setSeenToken(revealToken);
    if (revealToken !== undefined) setExpanded(true);
  }
  const isManual = blocker.source === 'manual';
  const isDeletable = blocker.deletable === 1;
  const dateRange = useMemo(
    () => formatDateRange(blocker.start_at, blocker.end_at),
    [blocker.start_at, blocker.end_at],
  );
  const detailId = `blocker-detail-${blocker.id}`;

  return (
    <div
      data-list-blocker-id={blocker.id}
      className={cn(
        'border-b border-border last:border-0 transition-colors',
        expanded ? 'bg-accent/5' : 'hover:bg-accent/5',
      )}
    >
      {/* Compact view */}
      <button
        type="button"
        onClick={() => setExpanded((prev) => !prev)}
        onKeyDown={(e) => {
          // Das Enter, das den Suchtreffer wählt, kann noch gehalten sein.
          if (e.repeat && e.key === 'Enter') e.preventDefault();
        }}
        aria-expanded={expanded}
        aria-controls={detailId}
        className="w-full flex items-center gap-2 px-3 py-2 text-left"
      >
        {/* Member color dot */}
        <span
          className="w-2.5 h-2.5 rounded-full flex-shrink-0"
          style={{ backgroundColor: memberColor }}
        />

        {/* Member name */}
        <span className="text-xs font-medium text-muted-foreground w-20 truncate flex-shrink-0">
          {memberName}
        </span>

        {/* Title */}
        <span className="text-sm flex-1 truncate">{blocker.title}</span>

        {/* Date range */}
        <span className="text-xs text-muted-foreground flex-shrink-0">{dateRange}</span>

        {/* All-day badge */}
        {blocker.all_day === 1 && (
          <span className="text-[10px] px-1.5 py-0.5 rounded-full bg-muted text-muted-foreground flex-shrink-0">
            ganztägig
          </span>
        )}

        {/* Source icon */}
        <span
          className="flex-shrink-0 text-muted-foreground"
          title={isManual ? 'Manuell' : 'Feed-Import'}
        >
          {isManual ? <PenLine size={12} /> : <Rss size={12} />}
        </span>

        {/* Expand toggle */}
        <span className="flex-shrink-0 text-muted-foreground">
          {expanded ? <ChevronUp size={14} /> : <ChevronDown size={14} />}
        </span>
      </button>

      {/* Expanded detail */}
      {expanded && (
        <div id={detailId} className="px-3 pb-3 pt-1 space-y-2">
          {/* Title (if truncated) */}
          {blocker.title.length > 30 && <p className="text-sm font-medium">{blocker.title}</p>}

          {/* Note */}
          {blocker.note && <p className="text-xs text-muted-foreground">{blocker.note}</p>}

          {/* Feed source info */}
          {!isManual && blocker.feed_uid && (
            <div className="flex items-center gap-1.5 text-xs text-muted-foreground">
              <Lock size={11} />
              <span>
                {isDeletable
                  ? 'Aus einem früheren Feed importiert — wird von keinem Sync mehr verwaltet, kann gelöscht werden'
                  : 'Importiert aus Feed — nur über Feed-Sync aktualisierbar'}
              </span>
            </div>
          )}

          {/* Actions (deletable: manuell ODER Legacy-Feed ohne Herkunft, Runde 5) */}
          {isDeletable && (
            <div className="flex items-center gap-2 pt-1">
              {isManual && (
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    onEdit(blocker);
                  }}
                  className="px-2.5 py-1 text-xs rounded border border-border hover:bg-accent hover:text-accent-foreground transition-colors"
                >
                  Bearbeiten
                </button>
              )}
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  onDelete(blocker);
                }}
                className="px-2.5 py-1 text-xs rounded border border-destructive/40 text-destructive hover:bg-destructive/10 transition-colors"
              >
                Löschen
              </button>
            </div>
          )}
        </div>
      )}
    </div>
  );
});
