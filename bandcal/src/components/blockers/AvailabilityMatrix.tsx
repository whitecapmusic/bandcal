import { type KeyboardEvent, useMemo, useRef, useState } from 'react';
import {
  startOfMonth,
  endOfMonth,
  eachDayOfInterval,
  getDate,
  isWeekend,
  isToday,
  isSameDay,
  isSameMonth,
  isBefore,
  isAfter,
  format,
} from 'date-fns';
import { de } from 'date-fns/locale';
import { type Blocker, type Member, parseTags } from '@/lib/api';
import { cn } from '@/lib/utils';
import { parseLocalISO } from '@/lib/dates';

/** Drittes Argument von onBlockerClick, nur beim Öffnen per Tastatur (D-14). */
export interface BlockerClickOptions {
  keyboard: boolean;
  /** alle Sperren des Tages, die geöffnete eingeschlossen */
  siblings: Blocker[];
}

interface AvailabilityMatrixProps {
  members: Member[];
  blockers: Blocker[];
  currentMonth: Date;
  onBlockerClick: (blocker: Blocker, anchorEl: HTMLElement, opts?: BlockerClickOptions) => void;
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
  /** geparste, nicht auf den Monat gekappte Grenzen der Sperre */
  start: Date;
  end: Date;
}

/** Sperre mit einmal geparsten Grenzen (je Änderung der Sperrliste, nicht je Monat). */
interface ParsedBlocker {
  blocker: Blocker;
  start: Date;
  end: Date;
}

/** Parst start/end jeder Sperre genau einmal; kaputte ISO-Strings fallen heraus. */
function parseBlockers(blockers: Blocker[]): ParsedBlocker[] {
  const parsed: ParsedBlocker[] = [];
  for (const blocker of blockers) {
    try {
      parsed.push({
        blocker,
        start: parseLocalISO(blocker.start_at),
        end: parseLocalISO(blocker.end_at),
      });
    } catch {
      // kaputtes Datum: weder Balken noch Ansage
    }
  }
  return parsed;
}

/** Compute blocker segments for a member within the given month */
function getMemberSegments(
  memberBlockers: ParsedBlocker[],
  monthStart: Date,
  monthEnd: Date,
  daysInMonth: number,
): BlockerSegment[] {
  const segments: BlockerSegment[] = [];

  for (const { blocker, start: blockerStart, end: blockerEnd } of memberBlockers) {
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
      start: blockerStart,
      end: blockerEnd,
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

/** Uhrzeit einer Teilzeit-Sperre, soweit sie an diesem Tag beginnt oder endet. */
function timeHint(seg: BlockerSegment, day: Date): string {
  if (seg.blocker.all_day === 1) return '';
  const from = isSameDay(day, seg.start) ? format(seg.start, 'HH:mm') : '';
  const to = isSameDay(day, seg.end) ? format(seg.end, 'HH:mm') : '';
  if (from && to) return `${from} bis ${to} Uhr`;
  if (from) return `ab ${from} Uhr`;
  if (to) return `bis ${to} Uhr`;
  return '';
}

/** Ansage einer Tageszelle aus denselben Segmenten, aus denen die Balken entstehen (D-13). */
function dayLabel(memberName: string, day: Date, segments: BlockerSegment[]): string {
  const base = `${memberName}, ${format(day, 'd. MMMM yyyy', { locale: de })}`;
  if (segments.length === 0) return `${base}, frei`;

  const describe = (title: string, seg: BlockerSegment) =>
    [title, timeHint(seg, day)].filter(Boolean).join(', ');

  if (segments.length === 1) {
    const [seg] = segments;
    const title = seg.blocker.title;
    return `${base}, ${describe(title ? `belegt: ${title}` : 'belegt', seg)}`;
  }

  const list = segments.map((seg) => describe(seg.blocker.title || 'ohne Titel', seg));
  return `${base}, belegt, ${segments.length} Sperren: ${list.join('; ')}`;
}

/** Ansage eines Balkens: Mitglied, sichtbarer Zeitraum im Monat, Titel. */
function barLabel(memberName: string, seg: BlockerSegment, month: Date): string {
  const first = new Date(month.getFullYear(), month.getMonth(), seg.startDay);
  const last = new Date(month.getFullYear(), month.getMonth(), seg.startDay + seg.span - 1);
  const title = seg.blocker.title ? `: ${seg.blocker.title}` : '';
  return seg.span === 1
    ? `Sperre für ${memberName} am ${format(first, 'd. MMMM yyyy', { locale: de })}${title}`
    : `Sperre für ${memberName} vom ${format(first, 'd. MMMM', { locale: de })} bis ${format(last, 'd. MMMM yyyy', { locale: de })}${title}`;
}

/** Was eine Tageszelle zeigt und ansagt. */
interface DayInfo {
  label: string;
  /** Sperren des Tages, von oben nach unten */
  segments: BlockerSegment[];
  /** Balken, die in dieser Zelle beginnen */
  bars: Array<{ seg: BlockerSegment; rowIdx: number; label: string }>;
}

interface MemberGridRow {
  member: Member;
  rowHeight: number;
  days: DayInfo[];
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
    const map = new Map<number, ParsedBlocker[]>();
    for (const entry of parseBlockers(blockers)) {
      const list = map.get(entry.blocker.member_id) ?? [];
      list.push(entry);
      map.set(entry.blocker.member_id, list);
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

  // Zellen und Ansagen je Mitglied und Tag, nicht bei jedem Rendern neu
  const gridRows = useMemo<MemberGridRow[]>(
    () =>
      filteredMembers.map((member) => {
        const stackedRows = memberSegments.get(member.id) ?? [];
        const placed = stackedRows.flatMap((rowSegs, rowIdx) =>
          rowSegs.map((seg) => ({ seg, rowIdx })),
        );
        return {
          member,
          // Row height: base 32px + 18px per extra stacked row
          rowHeight: Math.max(32, 32 + (stackedRows.length - 1) * 18),
          days: days.map((day) => {
            const dayNum = getDate(day);
            const segments = placed
              .map(({ seg }) => seg)
              .filter((seg) => seg.startDay <= dayNum && dayNum < seg.startDay + seg.span);
            return {
              label: dayLabel(member.name, day, segments),
              segments,
              bars: placed
                .filter(({ seg }) => seg.startDay === dayNum)
                .map(({ seg, rowIdx }) => ({
                  seg,
                  rowIdx,
                  label: barLabel(member.name, seg, day),
                })),
            };
          }),
        };
      }),
    [filteredMembers, memberSegments, days],
  );

  // Ein Tab-Stopp für das ganze Grid, beim Rendern aus dem State abgeleitet: Ist das Mitglied
  // weggefiltert, gilt das erste sichtbare; der Tag wird auf die Monatslänge gekappt.
  const [tabStop, setTabStop] = useState<{ memberId: number; day: number } | null>(null);
  const cellRefs = useRef(new Map<string, HTMLDivElement>());
  const today = new Date();
  const tabStopMemberId = (
    filteredMembers.find((m) => m.id === tabStop?.memberId) ?? filteredMembers[0]
  )?.id;
  const tabStopDay = Math.min(
    tabStop?.day ?? (isSameMonth(today, currentMonth) ? getDate(today) : 1),
    daysInMonth,
  );

  function openNewBlocker(day: number, memberId: number) {
    onDayClick(new Date(currentMonth.getFullYear(), currentMonth.getMonth(), day), memberId);
  }

  // Fokus wird nur hier bewegt, nie in einem Effekt: Monatsknöpfe und Filter behalten ihn.
  function handleCellKeyDown(
    e: KeyboardEvent<HTMLDivElement>,
    rowIndex: number,
    day: number,
    segments: BlockerSegment[],
  ) {
    // Balken behandeln ihre Tasten selbst; Alt und Meta gehören dem Fenster
    if (e.target !== e.currentTarget || e.altKey || e.metaKey) return;

    const lastRow = gridRows.length - 1;
    let row = rowIndex;
    let col = day;
    switch (e.key) {
      case 'ArrowLeft':
        col = Math.max(1, day - 1);
        break;
      case 'ArrowRight':
        col = Math.min(daysInMonth, day + 1);
        break;
      case 'ArrowUp':
        row = Math.max(0, rowIndex - 1);
        break;
      case 'ArrowDown':
        row = Math.min(lastRow, rowIndex + 1);
        break;
      case 'Home':
        col = 1;
        if (e.ctrlKey) row = 0;
        break;
      case 'End':
        col = daysInMonth;
        if (e.ctrlKey) row = lastRow;
        break;
      case 'Enter':
      case ' ': {
        e.preventDefault();
        const siblings = segments.map((seg) => seg.blocker);
        if (siblings.length === 0) {
          openNewBlocker(day, gridRows[rowIndex].member.id);
        } else {
          onBlockerClick(siblings[0], e.currentTarget, { keyboard: true, siblings });
        }
        return;
      }
      default:
        return;
    }
    e.preventDefault();
    const memberId = gridRows[row].member.id;
    setTabStop({ memberId, day: col });
    cellRefs.current.get(`${memberId}-${col}`)?.focus();
  }

  // Grid column template: first col for member names, then 1fr per day
  const gridTemplateColumns = `120px repeat(${daysInMonth}, minmax(0, 1fr))`;
  const monthTitle = format(currentMonth, 'MMMM yyyy', { locale: de });
  const hasGrid = gridRows.length > 0;

  return (
    <div className="overflow-x-auto w-full">
      <div style={{ minWidth: `${120 + daysInMonth * 20}px` }}>
        {/* Month label */}
        <div className="px-2 pb-1 text-xs font-semibold text-muted-foreground capitalize">
          {monthTitle}
        </div>

        {/* Ohne passende Mitglieder gibt es kein Grid, nur Kopf und Hinweis */}
        <div
          role={hasGrid ? 'grid' : undefined}
          aria-label={hasGrid ? `Verfügbarkeit ${monthTitle}` : undefined}
        >
          {/* Header row: day numbers */}
          <div
            role={hasGrid ? 'row' : undefined}
            className="grid border-b border-border"
            style={{ gridTemplateColumns }}
          >
            {/* Empty cell for member name column */}
            <div role={hasGrid ? 'columnheader' : undefined} className="h-8">
              {hasGrid && <span className="sr-only">Mitglied</span>}
            </div>

            {/* Day number cells */}
            {days.map((day) => {
              const dayNum = getDate(day);
              const weekend = isWeekend(day);
              const todayDay = isToday(day);

              return (
                <div
                  key={dayNum}
                  role={hasGrid ? 'columnheader' : undefined}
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
          {gridRows.map(({ member, rowHeight, days: dayInfos }, rowIndex) => (
            <div
              key={member.id}
              role="row"
              className="grid border-b border-border/60 hover:bg-accent/5 transition-colors group"
              style={{ gridTemplateColumns, minHeight: `${rowHeight}px` }}
            >
              {/* Member name cell */}
              <div
                role="rowheader"
                className={cn(
                  'flex items-center px-2 py-1 border-r border-border/40 shrink-0',
                  member.active === 0 && 'opacity-50',
                )}
                style={{ gridColumn: 1, gridRow: 1 }}
                title={member.name}
              >
                <span className="text-xs font-medium truncate max-w-[108px]">{member.name}</span>
              </div>

              {/* Day cells: feste Spalte je Tag (D-15), Balken in der Zelle ihres Starttags */}
              {days.map((day, index) => {
                const dayNum = getDate(day);
                const weekend = isWeekend(day);
                const todayDay = isToday(day);
                const info = dayInfos[index];

                return (
                  <div
                    key={dayNum}
                    role="gridcell"
                    ref={(el) => {
                      const key = `${member.id}-${dayNum}`;
                      if (el) cellRefs.current.set(key, el);
                      else cellRefs.current.delete(key);
                    }}
                    tabIndex={member.id === tabStopMemberId && dayNum === tabStopDay ? 0 : -1}
                    aria-label={info.label}
                    className={cn(
                      'relative border-l border-border/30 cursor-pointer',
                      'hover:bg-accent/20 transition-colors',
                      // innen liegende Kontur: Mint hätte hell unter 3:1, ein Ring läge unter dem Balken
                      'focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-foreground',
                      weekend && 'bg-muted/30',
                      todayDay && 'bg-primary/5',
                    )}
                    style={{ gridColumn: dayNum + 1, gridRow: 1, minHeight: `${rowHeight}px` }}
                    onClick={() => openNewBlocker(dayNum, member.id)}
                    onFocus={(e) => {
                      if (e.target === e.currentTarget) {
                        setTabStop({ memberId: member.id, day: dayNum });
                      }
                    }}
                    onKeyDown={(e) => handleCellKeyDown(e, rowIndex, dayNum, info.segments)}
                  >
                    {info.bars.map(({ seg, rowIdx, label }) => (
                      <div
                        key={`${seg.blocker.id}-${rowIdx}`}
                        role="button"
                        tabIndex={-1}
                        data-blocker-id={seg.blocker.id}
                        aria-label={label}
                        className={cn(
                          // z-10: sonst übermalen die folgenden Zellen den Balken
                          'absolute z-10 h-4 cursor-pointer',
                          'transition-opacity hover:opacity-80',
                          seg.blockerStartsThisMonth && seg.blockerEndsThisMonth && 'rounded-full',
                          seg.blockerStartsThisMonth &&
                            !seg.blockerEndsThisMonth &&
                            'rounded-l-full',
                          !seg.blockerStartsThisMonth &&
                            seg.blockerEndsThisMonth &&
                            'rounded-r-full',
                        )}
                        style={{
                          // Zelle hat 1px border-l: ergibt 2px Abstand links und rechts
                          left: '1px',
                          width: `calc(${seg.span * 100}% + ${seg.span - 4}px)`,
                          top: `${rowIdx * 18 + 7}px`,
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
                            onBlockerClick(seg.blocker, e.currentTarget as HTMLElement, {
                              keyboard: true,
                              siblings: [seg.blocker],
                            });
                          }
                        }}
                      />
                    ))}
                  </div>
                );
              })}
            </div>
          ))}
        </div>

        {!hasGrid && (
          <div className="py-8 text-center text-sm text-muted-foreground">
            Keine Mitglieder entsprechen dem Filter.
          </div>
        )}
      </div>
    </div>
  );
}
