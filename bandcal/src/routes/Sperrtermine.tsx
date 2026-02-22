import { useState, useEffect, useCallback, useRef } from 'react';
import { Plus, RefreshCw } from 'lucide-react';
import { api, type Blocker, type BandEvent, type Member, getMemberColor } from '@/lib/api';
import { useSyncState } from '@/hooks/useSyncState';
import {
  ResizablePanelGroup,
  ResizablePanel,
  ResizableHandle,
} from '@/components/ui/resizable';
import { BlockerCalendar } from '@/components/blockers/BlockerCalendar';
import { MemberLegend } from '@/components/blockers/MemberLegend';
import { BlockerList, type BlockerListHandle } from '@/components/blockers/BlockerList';
import { BlockerModal } from '@/components/blockers/BlockerModal';
import { BlockerDetailPopup } from '@/components/blockers/BlockerDetailPopup';

export default function Sperrtermine() {
  const [blockers, setBlockers] = useState<Blocker[]>([]);
  const [bandEvents, setBandEvents] = useState<BandEvent[]>([]);
  const [members, setMembers] = useState<Member[]>([]);
  const [loading, setLoading] = useState(true);

  // Member color map: member.id -> color
  const [memberColorMap, setMemberColorMap] = useState<Record<number, string>>({});

  // Member legend visibility filter
  const [visibleMembers, setVisibleMembers] = useState<Set<number>>(new Set());

  // List filters
  const [includePast, setIncludePast] = useState(false);
  const [memberFilter, setMemberFilter] = useState<number | null>(null);

  // Detail popup state
  const [popupBlocker, setPopupBlocker] = useState<Blocker | null>(null);
  const [popupAnchor, setPopupAnchor] = useState<HTMLElement | null>(null);

  // Modal state
  const [modalOpen, setModalOpen] = useState(false);
  const [editBlocker, setEditBlocker] = useState<Blocker | null>(null);
  const [modalInitialDate, setModalInitialDate] = useState<Date | null>(null);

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
      console.error('[BandCal] Sperrtermine loadData failed:', err);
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
    setModalOpen(true);
  }

  async function handlePopupDelete(blocker: Blocker, deleteSeries: boolean) {
    try {
      await api.deleteBlocker(blocker.id, deleteSeries);
      setPopupBlocker(null);
      setPopupAnchor(null);
      await loadData();
    } catch (err) {
      console.error('[BandCal] deleteBlocker failed:', err);
    }
  }

  function handleDayClick(date: Date) {
    // Scroll list to this date
    listRef.current?.scrollToDate(date);
    // Open modal with pre-filled date
    setEditBlocker(null);
    setModalInitialDate(date);
    setModalOpen(true);
  }

  function handleNewBlocker() {
    setEditBlocker(null);
    setModalInitialDate(null);
    setModalOpen(true);
  }

  function handleModalOpenChange(open: boolean) {
    setModalOpen(open);
    if (!open) {
      setEditBlocker(null);
      setModalInitialDate(null);
    }
  }

  async function handleModalSaved() {
    await loadData();
  }

  // Blockers filtered for calendar display (apply visibleMembers client-side)
  const calendarBlockers = blockers.filter((b) => visibleMembers.has(b.member_id));

  const memberName = (memberId: number): string => {
    return members.find((m) => m.id === memberId)?.name ?? 'Unbekannt';
  };

  const activeMembers = members.filter((m) => m.active === 1);

  // Empty state: no blockers AND not loading
  const isEmpty = !loading && blockers.length === 0;

  return (
    <div className="flex flex-col h-full overflow-hidden">
      {/* Page header */}
      <div className="flex items-center justify-between px-6 py-4 border-b border-border shrink-0">
        <h1 className="text-2xl font-bold">Sperrtermine</h1>
        <button
          type="button"
          onClick={handleNewBlocker}
          className="inline-flex items-center gap-2 px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
        >
          <Plus size={16} />
          Blocker hinzufuegen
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
      ) : (
        /* Split-pane layout */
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
                  onDayClick={handleDayClick}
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
      )}

      {/* Detail popup */}
      <BlockerDetailPopup
        blocker={popupBlocker}
        memberName={popupBlocker ? memberName(popupBlocker.member_id) : ''}
        memberColor={popupBlocker ? (memberColorMap[popupBlocker.member_id] ?? '#6B7280') : '#6B7280'}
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
      />
    </div>
  );
}
