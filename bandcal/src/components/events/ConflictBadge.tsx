import { TriangleAlert } from 'lucide-react';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';

interface ConflictEntry {
  memberName: string;
  blockerTitle?: string;
}

interface ConflictBadgeProps {
  /** List of conflicts to display. Component renders nothing when empty. */
  conflicts: ConflictEntry[];
  /**
   * compact=true  — calendar cells: icon + number only, small size
   * compact=false — lists/dashboard: icon + German label text (default)
   */
  compact?: boolean;
}

/**
 * Reusable conflict warning badge.
 *
 * Renders a TriangleAlert icon in amber with a conflict count.
 * Wraps the badge in a Tooltip that lists "MemberName – BlockerTitle" for
 * each conflict on hover.
 *
 * Returns null when conflicts array is empty.
 */
export function ConflictBadge({ conflicts, compact = false }: ConflictBadgeProps) {
  if (conflicts.length === 0) return null;

  const count = conflicts.length;

  // Build tooltip content: one line per conflict
  const tooltipLines = conflicts.map((c) =>
    c.blockerTitle ? `${c.memberName} – ${c.blockerTitle}` : c.memberName,
  );

  // Label text for full mode (compact mode shows icon + number only)
  const labelText = (() => {
    if (compact) return null;
    if (count === 1) return conflicts[0].memberName;
    if (count === 2) return conflicts.map((c) => c.memberName).join(', ');
    return `${count} blockiert`;
  })();

  const wrapperLabel =
    count === 1
      ? `Konflikt: ${tooltipLines[0]}`
      : `${count} Konflikte: ${tooltipLines.join('; ')}`;

  return (
    <TooltipProvider>
      <Tooltip>
        <TooltipTrigger asChild>
          <span
            className="inline-flex items-center gap-1 cursor-default select-none"
            style={{ color: '#EAB308' }}
            aria-label={wrapperLabel}
          >
            <TriangleAlert className={compact ? 'size-3.5' : 'size-4'} aria-hidden="true" />
            {compact ? (
              <span className="text-xs font-medium">{count}</span>
            ) : (
              <span className="text-xs font-medium">{labelText}</span>
            )}
          </span>
        </TooltipTrigger>
        <TooltipContent>
          <ul className="space-y-0.5">
            {tooltipLines.map((line, i) => (
              <li key={i}>{line}</li>
            ))}
          </ul>
        </TooltipContent>
      </Tooltip>
    </TooltipProvider>
  );
}
