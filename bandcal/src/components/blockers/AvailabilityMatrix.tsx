import { useMemo } from 'react';
import {
  startOfMonth,
  endOfMonth,
  eachDayOfInterval,
  getDate,
  isWeekend,
  isToday,
  isBefore,
  isAfter,
  format,
} from 'date-fns';
import { de } from 'date-fns/locale';
import { type Blocker, type Member, parseTags } from '@/lib/api';
import { cn } from '@/lib/utils';
import { parseLocalISO } from '@/lib/dates';

interface AvailabilityMatrixProps {
  members: Member[];
  blockers: Blocker[];
  currentMonth: Date;
  onBlockerClick: (blocker: Blocker, anchorEl: HTMLElement) => void;
  onDayClick: (date: Date, memberId: number) => void;
  roleFilter?: string;
  tagFilter?: string;
  showInactive?: boolean;
}

interface BlockerSegment {
  blocker: Blocker;
  /** 1-based day within month where segment starts (clamped to month) */
  startDay: number;
  /** number of day cells this segment spans */
  span: number;
  /** true if the blocker's actual start is within this month */
  blockerStartsThisMonth: boolean;
  /** true if the blocker's actual end is within this month */
  blockerEndsThisMonth: boolean;
}

/** Compute blocker segments for a member within the given month */
function getMemberSegments(
  memberBlockers: Blocker[],
  monthStart: Date,
  monthEnd: Date,
  daysInMonth: number,
): BlockerSegment[] {
  const segments: BlockerSegment[] = [];

  for (const blocker of memberBlockers) {
    let blockerStart: Date;
    let blockerEnd: Date;
    try {
      blockerStart = parseLocalISO(blocker.start_at);
      blockerEnd = parseLocalISO(blocker.end_at);
    } catch {
      continue;
    }

    // Skip if blocker doesn't overlap with this month at all
    if (isAfter(blockerStart, monthEnd) || isBefore(blockerEnd, monthStart)) {
      continue;
    }

    // Clamp to month boundaries
    const segStart = isBefore(blockerStart, monthStart) ? monthStart : blockerStart;
    const segEnd = isAfter(blockerEnd, monthEnd) ? monthEnd : blockerEnd;

    const startDay = getDate(segStart);
    const endDay = getDate(segEnd);
    const span = Math.max(1, endDay - startDay + 1);

    segments.push({
      blocker,
      startDay,
      span: Math.min(span, daysInMonth - startDay + 1),
      blockerStartsThisMonth: !isBefore(blockerStart, monthStart),
      blockerEndsThisMonth: !isAfter(blockerEnd, monthEnd),
    });
  }

  return segments;
}

/** Group segments into rows so overlapping ones don't visually collide */
function stackSegments(segments: BlockerSegment[]): BlockerSegment[][] {
  const rows: Array<{ endDay: number; segments: BlockerSegment[] }> = [];

  for (const seg of segments) {
    // Find first row where this segment fits (no overlap)
    let placed = false;
    for (const row of rows) {
      if (seg.startDay > row.endDay) {
        row.segments.push(seg);
        row.endDay = seg.startDay + seg.span - 1;
        placed = true;
        break;
      }
    }
    if (!placed) {
      rows.push({
        endDay: seg.startDay + seg.span - 1,
        segments: [seg],
      });
    }
  }

  return rows.map((r) => r.segments);
}

export function AvailabilityMatrix({
  members,
  blockers,
  currentMonth,
  onBlockerClick,
  onDayClick,
  roleFilter,
  tagFilter,
  showInactive = false,
}: AvailabilityMatrixProps) {
  const monthStart = startOfMonth(currentMonth);
  const monthEnd = endOfMonth(currentMonth);
  const days = useMemo(
    () => eachDayOfInterval({ start: monthStart, end: monthEnd }),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [currentMonth],
  );
  const daysInMonth = days.length;

  // Filter members
  const filteredMembers = useMemo(() => {
    let result = members;

    // Hide inactive unless showInactive is true
    if (!showInactive) {
      result = result.filter((m) => m.active === 1);
    }

    // Role filter
    if (roleFilter) {
      result = result.filter((m) => m.role === roleFilter);
    }

    // Tag filter
    if (tagFilter) {
      result = result.filter((m) => parseTags(m.tags).includes(tagFilter));
    }

    return result;
  }, [members, showInactive, roleFilter, tagFilter]);

  // Pre-group blockers by member id for fast lookup
  const blockersByMember = useMemo(() => {
    const map = new Map<number, Blocker[]>();
    for (const b of blockers) {
      const list = map.get(b.member_id) ?? [];
      list.push(b);
      map.set(b.member_id, list);
    }
    return map;
  }, [blockers]);

  // Build segments per member
  const memberSegments = useMemo(() => {
    const result = new Map<number, BlockerSegment[][]>();
    for (const member of filteredMembers) {
      const memberBlockers = blockersByMember.get(member.id) ?? [];
      const segments = getMemberSegments(memberBlockers, monthStart, monthEnd, daysInMonth);
      result.set(member.id, stackSegments(segments));
    }
    return result;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [filteredMembers, blockersByMember, currentMonth]);

  // Grid column template: first col for member names, then 1fr per day
  const gridTemplateColumns = `120px repeat(${daysInMonth}, minmax(0, 1fr))`;

  return (
    <div className="overflow-x-auto w-full">
      <div style={{ minWidth: `${120 + daysInMonth * 20}px` }}>
        {/* Month label */}
        <div className="px-2 pb-1 text-xs font-semibold text-muted-foreground capitalize">
          {format(currentMonth, 'MMMM yyyy', { locale: de })}
        </div>

        {/* Header row: day numbers */}
        <div className="grid border-b border-border" style={{ gridTemplateColumns }}>
          {/* Empty cell for member name column */}
          <div className="h-8" />

          {/* Day number cells */}
          {days.map((day) => {
            const dayNum = getDate(day);
            const weekend = isWeekend(day);
            const todayDay = isToday(day);

            return (
              <div
                key={dayNum}
                className={cn(
                  'h-8 flex items-center justify-center text-[10px] font-medium border-l border-border/40',
                  weekend && 'bg-muted/50',
                  todayDay && 'bg-primary/10',
                )}
              >
                <span
                  className={cn(
                    'w-5 h-5 flex items-center justify-center rounded-full leading-none',
                    todayDay && 'bg-primary text-primary-foreground',
                    !todayDay && 'text-muted-foreground',
                  )}
                >
                  {dayNum}
                </span>
              </div>
            );
          })}
        </div>

        {/* Member rows */}
        {filteredMembers.length === 0 ? (
          <div className="py-8 text-center text-sm text-muted-foreground">
            Keine Mitglieder entsprechen dem Filter.
          </div>
        ) : (
          filteredMembers.map((member) => {
            const stackedRows = memberSegments.get(member.id) ?? [];
            // Row height: base 32px + 18px per extra stacked row
            const rowHeight = Math.max(32, 32 + (stackedRows.length - 1) * 18);

            return (
              <div
                key={member.id}
                className="grid border-b border-border/60 hover:bg-accent/5 transition-colors group"
                style={{ gridTemplateColumns, minHeight: `${rowHeight}px` }}
              >
                {/* Member name cell */}
                <div
                  className={cn(
                    'flex items-center px-2 py-1 border-r border-border/40 shrink-0',
                    member.active === 0 && 'opacity-50',
                  )}
                  title={member.name}
                >
                  <span className="text-xs font-medium truncate max-w-[108px]">{member.name}</span>
                </div>

                {/* Day cells (used as click targets for empty days) */}
                {days.map((day) => {
                  const dayNum = getDate(day);
                  const weekend = isWeekend(day);
                  const todayDay = isToday(day);

                  return (
                    <div
                      key={dayNum}
                      role="button"
                      tabIndex={0}
                      aria-label={`${member.name}, ${format(day, 'd. MMMM yyyy', { locale: de })}, frei`}
                      className={cn(
                        'relative border-l border-border/30 cursor-pointer',
                        'hover:bg-accent/20 transition-colors',
                        weekend && 'bg-muted/30',
                        todayDay && 'bg-primary/5',
                      )}
                      style={{ minHeight: `${rowHeight}px` }}
                      onClick={() =>
                        onDayClick(
                          new Date(currentMonth.getFullYear(), currentMonth.getMonth(), dayNum),
                          member.id,
                        )
                      }
                      onKeyDown={(e) => {
                        if (e.key === 'Enter' || e.key === ' ') {
                          e.preventDefault();
                          onDayClick(
                            new Date(currentMonth.getFullYear(), currentMonth.getMonth(), dayNum),
                            member.id,
                          );
                        }
                      }}
                    />
                  );
                })}

                {/* Blocker bars — rendered as absolute overlay strips using grid-column positioning */}
                {/* We use a second absolutely-positioned layer that spans all day columns */}
                {stackedRows.length > 0 && (
                  <div
                    className="col-start-2 row-start-1 pointer-events-none"
                    style={{
                      // span all day columns
                      gridColumn: `2 / span ${daysInMonth}`,
                      position: 'relative',
                      minHeight: `${rowHeight}px`,
                    }}
                  >
                    {stackedRows.map((rowSegs, rowIdx) =>
                      rowSegs.map((seg) => {
                        // Calculate left/width as percentage of total day columns
                        const leftPct = ((seg.startDay - 1) / daysInMonth) * 100;
                        const widthPct = (seg.span / daysInMonth) * 100;
                        const topPx = rowIdx * 18 + 7; // vertical offset per stacked row

                        // Compute date range for aria-label
                        const rangeStart = new Date(
                          currentMonth.getFullYear(),
                          currentMonth.getMonth(),
                          seg.startDay,
                        );
                        const rangeEnd = new Date(
                          currentMonth.getFullYear(),
                          currentMonth.getMonth(),
                          seg.startDay + seg.span - 1,
                        );
                        const blockerAriaLabel =
                          seg.span === 1
                            ? `Sperre für ${member.name} am ${format(rangeStart, 'd. MMMM yyyy', { locale: de })}${seg.blocker.title ? `: ${seg.blocker.title}` : ''}`
                            : `Sperre für ${member.name} vom ${format(rangeStart, 'd. MMMM', { locale: de })} bis ${format(rangeEnd, 'd. MMMM yyyy', { locale: de })}${seg.blocker.title ? `: ${seg.blocker.title}` : ''}`;

                        return (
                          <div
                            key={`${seg.blocker.id}-${rowIdx}`}
                            role="button"
                            tabIndex={0}
                            aria-label={blockerAriaLabel}
                            className={cn(
                              'absolute h-4 cursor-pointer pointer-events-auto',
                              'transition-opacity hover:opacity-80',
                              seg.blockerStartsThisMonth &&
                                seg.blockerEndsThisMonth &&
                                'rounded-full',
                              seg.blockerStartsThisMonth &&
                                !seg.blockerEndsThisMonth &&
                                'rounded-l-full',
                              !seg.blockerStartsThisMonth &&
                                seg.blockerEndsThisMonth &&
                                'rounded-r-full',
                            )}
                            style={{
                              left: `calc(${leftPct}% + 2px)`,
                              width: `calc(${widthPct}% - 4px)`,
                              top: `${topPx}px`,
                              backgroundColor: '#DC2626',
                              opacity: 0.4,
                            }}
                            title={seg.blocker.title}
                            onClick={(e) => {
                              e.stopPropagation();
                              // Temporarily increase opacity for visual feedback
                              const el = e.currentTarget as HTMLElement;
                              el.style.opacity = '0.7';
                              setTimeout(() => {
                                el.style.opacity = '0.4';
                              }, 300);
                              onBlockerClick(seg.blocker, el);
                            }}
                            onKeyDown={(e) => {
                              if (e.key === 'Enter' || e.key === ' ') {
                                e.preventDefault();
                                e.stopPropagation();
                                onBlockerClick(seg.blocker, e.currentTarget as HTMLElement);
                              }
                            }}
                          />
                        );
                      }),
                    )}
                  </div>
                )}
              </div>
            );
          })
        )}
      </div>
    </div>
  );
}
