import { useState, useEffect, useCallback, useRef } from 'react';
import { Plus, RefreshCw, CalendarDays, LayoutGrid } from 'lucide-react';
import { addMonths, subMonths, format } from 'date-fns';
import { de } from 'date-fns/locale';
import { ChevronLeft, ChevronRight } from 'lucide-react';
import { api, type Blocker, type BandEvent, type Member, getMemberColor } from '@/lib/api';
import { useSyncState } from '@/hooks/useSyncState';
import { ResizablePanelGroup, ResizablePanel, ResizableHandle } from '@/components/ui/resizable';
import { BlockerCalendar } from '@/components/blockers/BlockerCalendar';
import { MemberLegend } from '@/components/blockers/MemberLegend';
import { BlockerList, type BlockerListHandle } from '@/components/blockers/BlockerList';
import { BlockerModal } from '@/components/blockers/BlockerModal';
import { BlockerDetailPopup } from '@/components/blockers/BlockerDetailPopup';
import { AvailabilityMatrix } from '@/components/blockers/AvailabilityMatrix';
import { cn } from '@/lib/utils';
import { showApiError } from '@/lib/errors';

type ViewMode = 'calendar' | 'matrix';

export default function Sperrtermine() {
  const [blockers, setBlockers] = useState<Blocker[]>([]);
  const [bandEvents, setBandEvents] = useState<BandEvent[]>([]);
  const [members, setMembers] = useState<Member[]>([]);
  const [loading, setLoading] = useState(true);

  // View mode toggle
  const [viewMode, setViewMode] = useState<ViewMode>('calendar');

  // Shared month navigation (used by both calendar and matrix views)
  const [currentMonth, setCurrentMonth] = useState<Date>(new Date());

  // Member color map: member.id -> color
  const [memberColorMap, setMemberColorMap] = useState<Record<number, string>>({});

  // Member legend visibility filter
  const [visibleMembers, setVisibleMembers] = useState<Set<number>>(new Set());

  // List filters
  const [includePast, setIncludePast] = useState(false);
  const [memberFilter, setMemberFilter] = useState<number | null>(null);

  // Matrix-specific filters
  const [matrixRoleFilter, setMatrixRoleFilter] = useState<string>('');
  const [matrixTagFilter, setMatrixTagFilter] = useState<string>('');
  const [showInactiveMembers, setShowInactiveMembers] = useState(false);

  // Detail popup state
  const [popupBlocker, setPopupBlocker] = useState<Blocker | null>(null);
  const [popupAnchor, setPopupAnchor] = useState<HTMLElement | null>(null);

  // Modal state
  const [modalOpen, setModalOpen] = useState(false);
  const [editBlocker, setEditBlocker] = useState<Blocker | null>(null);
  const [modalInitialDate, setModalInitialDate] = useState<Date | null>(null);
  const [modalPrefilledMemberId, setModalPrefilledMemberId] = useState<number | undefined>(
    undefined,
  );

  const listRef = useRef<BlockerListHandle>(null);
  const { triggerSync } = useSyncState();

  const loadData = useCallback(async () => {
    try {
      const [blockerList, eventList, memberList] = await Promise.all([
        api.listBlockers(memberFilter ?? undefined, includePast),
        api.listEvents(),
        api.listMembers(),
      ]);

      // Build color map
      const colorMap: Record<number, string> = {};
      const activeMembers = memberList.filter((m) => m.active === 1);
      activeMembers.forEach((m, i) => {
        colorMap[m.id] = getMemberColor(i);
      });

      setBlockers(blockerList);
      setBandEvents(eventList);
      setMembers(memberList);
      setMemberColorMap(colorMap);

      // Initialize visibleMembers with all active members (only on first load)
      setVisibleMembers((prev) => {
        if (prev.size === 0) {
          return new Set(activeMembers.map((m) => m.id));
        }
        // Keep existing visibility state (don't override user's legend toggles)
        return prev;
      });
    } catch (err) {
      showApiError(err, 'Sperrtermine konnten nicht geladen werden');
    } finally {
      setLoading(false);
    }
  }, [memberFilter, includePast]);

  useEffect(() => {
    void loadData();
  }, [loadData]);

  function handleToggleMember(memberId: number) {
    setVisibleMembers((prev) => {
      const next = new Set(prev);
      if (next.has(memberId)) {
        next.delete(memberId);
      } else {
        next.add(memberId);
      }
      return next;
    });
  }

  function handleBlockerClick(blocker: Blocker, el: HTMLElement) {
    setPopupBlocker(blocker);
    setPopupAnchor(el);
  }

  function handlePopupClose() {
    setPopupBlocker(null);
    setPopupAnchor(null);
  }

  function handlePopupEdit(blocker: Blocker) {
    setPopupBlocker(null);
    setPopupAnchor(null);
    setEditBlocker(blocker);
    setModalInitialDate(null);
    setModalPrefilledMemberId(undefined);
    setModalOpen(true);
  }

  async function handlePopupDelete(blocker: Blocker, deleteSeries: boolean) {
    try {
      await api.deleteBlocker(blocker.id, deleteSeries);
      setPopupBlocker(null);
      setPopupAnchor(null);
      await loadData();
    } catch (err) {
      showApiError(err, 'Blocker konnte nicht geloescht werden');
    }
  }

  /** Calendar view: day click just pre-fills date (no member pre-selection) */
  function handleCalendarDayClick(date: Date) {
    // Scroll list to this date
    listRef.current?.scrollToDate(date);
    // Open modal with pre-filled date
    setEditBlocker(null);
    setModalInitialDate(date);
    setModalPrefilledMemberId(undefined);
    setModalOpen(true);
  }

  /** Matrix view: day click pre-fills both date AND member */
  function handleMatrixDayClick(date: Date, memberId: number) {
    setEditBlocker(null);
    setModalInitialDate(date);
    setModalPrefilledMemberId(memberId);
    setModalOpen(true);
  }

  function handleNewBlocker() {
    setEditBlocker(null);
    setModalInitialDate(null);
    setModalPrefilledMemberId(undefined);
    setModalOpen(true);
  }

  function handleModalOpenChange(open: boolean) {
    setModalOpen(open);
    if (!open) {
      setEditBlocker(null);
      setModalInitialDate(null);
      setModalPrefilledMemberId(undefined);
    }
  }

  async function handleModalSaved() {
    await loadData();
  }

  // Month navigation handlers (shared between calendar and matrix)
  function handlePrevMonth() {
    setCurrentMonth((prev) => subMonths(prev, 1));
  }

  function handleNextMonth() {
    setCurrentMonth((prev) => addMonths(prev, 1));
  }

  function handleToday() {
    setCurrentMonth(new Date());
  }

  // Blockers filtered for calendar display (apply visibleMembers client-side)
  const calendarBlockers = blockers.filter((b) => visibleMembers.has(b.member_id));

  const memberName = (memberId: number): string => {
    return members.find((m) => m.id === memberId)?.name ?? 'Unbekannt';
  };

  const activeMembers = members.filter((m) => m.active === 1);

  // Collect unique roles and tags for filter dropdowns
  const uniqueRoles = Array.from(new Set(members.map((m) => m.role))).sort();
  const uniqueTags = Array.from(
    new Set(
      members.flatMap((m) => {
        try {
          return JSON.parse(m.tags ?? '[]') as string[];
        } catch {
          return [];
        }
      }),
    ),
  ).sort();

  // Empty state: no blockers AND not loading
  const isEmpty = !loading && blockers.length === 0;

  return (
    <div className="flex flex-col h-full overflow-hidden">
      {/* Page header */}
      <div className="flex items-center justify-between px-6 py-4 border-b border-border shrink-0">
        <div className="flex items-center gap-3">
          <h1 className="text-2xl font-bold">Sperrtermine</h1>

          {/* View mode toggle (segmented control) */}
          <div className="flex items-center rounded-md border border-border bg-muted p-0.5 gap-0.5">
            <button
              type="button"
              onClick={() => setViewMode('calendar')}
              className={cn(
                'inline-flex items-center gap-1.5 px-3 py-1.5 rounded text-sm font-medium transition-colors',
                viewMode === 'calendar'
                  ? 'bg-background text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <CalendarDays size={14} />
              Kalender
            </button>
            <button
              type="button"
              onClick={() => setViewMode('matrix')}
              className={cn(
                'inline-flex items-center gap-1.5 px-3 py-1.5 rounded text-sm font-medium transition-colors',
                viewMode === 'matrix'
                  ? 'bg-background text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <LayoutGrid size={14} />
              Matrix
            </button>
          </div>
        </div>

        <button
          type="button"
          onClick={handleNewBlocker}
          className="inline-flex items-center gap-2 px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
        >
          <Plus size={16} />
          Blocker hinzufügen
        </button>
      </div>

      {/* Empty state */}
      {isEmpty ? (
        <div className="flex-1 flex flex-col items-center justify-center gap-4 text-muted-foreground">
          <p className="text-base">
            Noch keine Sperrtermine. Feeds synchen, um Blocker zu importieren.
          </p>
          <button
            type="button"
            onClick={() => void triggerSync()}
            className="inline-flex items-center gap-2 px-5 py-2.5 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
          >
            <RefreshCw size={16} />
            Feeds synchen
          </button>
        </div>
      ) : viewMode === 'calendar' ? (
        /* Calendar view: existing split-pane layout */
        <ResizablePanelGroup orientation="horizontal" className="flex-1 min-h-0">
          {/* Left panel: Calendar + Legend */}
          <ResizablePanel defaultSize={60} minSize={40}>
            <div className="flex flex-col h-full overflow-hidden">
              <div className="flex-1 min-h-0 p-3 overflow-hidden">
                <BlockerCalendar
                  blockers={calendarBlockers}
                  bandEvents={bandEvents}
                  memberColorMap={memberColorMap}
                  visibleMembers={visibleMembers}
                  onBlockerClick={handleBlockerClick}
                  onDayClick={handleCalendarDayClick}
                  className="h-full"
                />
              </div>
              {/* Member legend below calendar */}
              <div className="border-t border-border px-3 pb-2 shrink-0">
                <MemberLegend
                  members={activeMembers}
                  memberColorMap={memberColorMap}
                  visibleMembers={visibleMembers}
                  onToggle={handleToggleMember}
                />
              </div>
            </div>
          </ResizablePanel>

          <ResizableHandle withHandle />

          {/* Right panel: Blocker list */}
          <ResizablePanel defaultSize={40} minSize={25}>
            <BlockerList
              ref={listRef}
              blockers={blockers}
              members={members}
              memberColorMap={memberColorMap}
              memberFilter={memberFilter}
              onMemberFilterChange={setMemberFilter}
              includePast={includePast}
              onIncludePastChange={setIncludePast}
              onBlockerClick={handleBlockerClick}
              onDeleted={() => void loadData()}
            />
          </ResizablePanel>
        </ResizablePanelGroup>
      ) : (
        /* Matrix view: full-width availability matrix */
        <div className="flex-1 flex flex-col min-h-0 overflow-hidden">
          {/* Matrix toolbar: month nav + filters */}
          <div className="flex flex-wrap items-center gap-3 px-4 py-2 border-b border-border shrink-0">
            {/* Month navigation */}
            <div className="flex items-center gap-1">
              <button
                type="button"
                onClick={handlePrevMonth}
                className="p-1.5 rounded hover:bg-accent transition-colors text-muted-foreground hover:text-foreground"
                aria-label="Vorheriger Monat"
              >
                <ChevronLeft size={16} />
              </button>
              <span className="text-sm font-semibold capitalize min-w-[110px] text-center">
                {format(currentMonth, 'MMMM yyyy', { locale: de })}
              </span>
              <button
                type="button"
                onClick={handleNextMonth}
                className="p-1.5 rounded hover:bg-accent transition-colors text-muted-foreground hover:text-foreground"
                aria-label="Nächster Monat"
              >
                <ChevronRight size={16} />
              </button>
              <button
                type="button"
                onClick={handleToday}
                className="px-2 py-0.5 text-xs rounded border border-border hover:bg-accent transition-colors text-muted-foreground hover:text-foreground ml-1"
              >
                Heute
              </button>
            </div>

            {/* Separator */}
            <div className="h-5 w-px bg-border" />

            {/* Role filter */}
            <div className="flex items-center gap-1.5">
              <label
                htmlFor="matrix-role-filter"
                className="text-xs text-muted-foreground font-medium"
              >
                Rolle:
              </label>
              <select
                id="matrix-role-filter"
                value={matrixRoleFilter}
                onChange={(e) => setMatrixRoleFilter(e.target.value)}
                className="h-7 text-xs rounded border border-input bg-background px-2 focus:outline-none focus:ring-1 focus:ring-ring"
              >
                <option value="">Alle</option>
                {uniqueRoles.map((r) => (
                  <option key={r} value={r}>
                    {r}
                  </option>
                ))}
              </select>
            </div>

            {/* Tag filter */}
            {uniqueTags.length > 0 && (
              <div className="flex items-center gap-1.5">
                <label
                  htmlFor="matrix-tag-filter"
                  className="text-xs text-muted-foreground font-medium"
                >
                  Tag:
                </label>
                <select
                  id="matrix-tag-filter"
                  value={matrixTagFilter}
                  onChange={(e) => setMatrixTagFilter(e.target.value)}
                  className="h-7 text-xs rounded border border-input bg-background px-2 focus:outline-none focus:ring-1 focus:ring-ring"
                >
                  <option value="">Alle</option>
                  {uniqueTags.map((t) => (
                    <option key={t} value={t}>
                      {t}
                    </option>
                  ))}
                </select>
              </div>
            )}

            {/* Separator */}
            <div className="h-5 w-px bg-border" />

            {/* Show inactive toggle */}
            <label className="flex items-center gap-1.5 text-xs text-muted-foreground cursor-pointer select-none">
              <input
                type="checkbox"
                checked={showInactiveMembers}
                onChange={(e) => setShowInactiveMembers(e.target.checked)}
                className="rounded"
                style={{ accentColor: 'hsl(var(--primary))' }}
              />
              Deaktivierte anzeigen
            </label>
          </div>

          {/* Matrix content (scrollable) */}
          <div className="flex-1 overflow-auto p-3">
            <AvailabilityMatrix
              members={members}
              blockers={blockers}
              currentMonth={currentMonth}
              onBlockerClick={handleBlockerClick}
              onDayClick={handleMatrixDayClick}
              roleFilter={matrixRoleFilter || undefined}
              tagFilter={matrixTagFilter || undefined}
              showInactive={showInactiveMembers}
            />
          </div>
        </div>
      )}

      {/* Detail popup (shared between views) */}
      <BlockerDetailPopup
        blocker={popupBlocker}
        memberName={popupBlocker ? memberName(popupBlocker.member_id) : ''}
        memberColor={
          popupBlocker ? (memberColorMap[popupBlocker.member_id] ?? '#6B7280') : '#6B7280'
        }
        anchorEl={popupAnchor}
        onClose={handlePopupClose}
        onEdit={handlePopupEdit}
        onDelete={handlePopupDelete}
      />

      {/* Create/Edit modal */}
      <BlockerModal
        open={modalOpen}
        onOpenChange={handleModalOpenChange}
        editBlocker={editBlocker}
        initialDate={modalInitialDate}
        members={activeMembers}
        onSaved={handleModalSaved}
        prefilledMemberId={modalPrefilledMemberId}
      />
    </div>
  );
}
