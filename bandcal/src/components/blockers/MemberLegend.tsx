import { type Member } from '@/lib/api';
import { cn } from '@/lib/utils';

interface MemberLegendProps {
  members: Member[];
  memberColorMap: Record<number, string>;
  visibleMembers: Set<number>;
  onToggle: (memberId: number) => void;
}

export function MemberLegend({
  members,
  memberColorMap,
  visibleMembers,
  onToggle,
}: MemberLegendProps) {
  const activeMembers = members.filter((m) => m.active === 1);

  function handleToggleAll() {
    if (visibleMembers.size === activeMembers.length) {
      // All visible → hide all (but we won't actually allow hiding all; keep at least one)
      // Semantically: clicking "Alle" when all visible means nothing to toggle
      activeMembers.forEach((m) => {
        if (visibleMembers.has(m.id)) onToggle(m.id);
      });
    } else {
      // Not all visible → show all
      activeMembers.forEach((m) => {
        if (!visibleMembers.has(m.id)) onToggle(m.id);
      });
    }
  }

  function handleHideAll() {
    activeMembers.forEach((m) => {
      if (visibleMembers.has(m.id)) onToggle(m.id);
    });
  }

  const allVisible = activeMembers.every((m) => visibleMembers.has(m.id));
  const noneVisible = activeMembers.every((m) => !visibleMembers.has(m.id));

  return (
    <div className="flex flex-wrap items-center gap-2 px-1 py-2">
      {/* Bulk buttons */}
      <button
        type="button"
        onClick={handleToggleAll}
        disabled={allVisible}
        aria-pressed={allVisible}
        className={cn(
          'px-2 py-0.5 rounded text-xs font-medium transition-colors',
          allVisible
            ? 'text-muted-foreground/40 cursor-default'
            : 'text-muted-foreground hover:text-accent-foreground hover:bg-accent',
        )}
      >
        Alle
      </button>
      <button
        type="button"
        onClick={handleHideAll}
        disabled={noneVisible}
        aria-pressed={noneVisible}
        className={cn(
          'px-2 py-0.5 rounded text-xs font-medium transition-colors',
          noneVisible
            ? 'text-muted-foreground/40 cursor-default'
            : 'text-muted-foreground hover:text-accent-foreground hover:bg-accent',
        )}
      >
        Keine
      </button>

      <div className="w-px h-4 bg-border" />

      {/* Member badges */}
      {activeMembers.map((member) => {
        const color = memberColorMap[member.id] ?? '#6B7280';
        const isVisible = visibleMembers.has(member.id);

        return (
          <button
            key={member.id}
            type="button"
            onClick={() => onToggle(member.id)}
            aria-pressed={isVisible}
            className={cn(
              'flex items-center gap-1.5 px-2 py-0.5 rounded-full text-xs font-medium',
              'transition-all duration-150 hover:bg-accent/50',
              isVisible ? 'opacity-100 dark:hover:text-accent-foreground' : 'opacity-30',
            )}
            title={isVisible ? `${member.name} ausblenden` : `${member.name} einblenden`}
          >
            <span
              className="w-2 h-2 rounded-full flex-shrink-0"
              style={{ backgroundColor: isVisible ? color : '#6B7280' }}
            />
            <span>{member.name}</span>
          </button>
        );
      })}
    </div>
  );
}
