import { useState, useEffect, useCallback, useMemo, useRef } from 'react';
import { addMonths, subMonths } from 'date-fns';
import { api, type Blocker, type BandEvent, type Member, getMemberColor } from '@/lib/api';
import { useSyncState } from '@/hooks/useSyncState';
import type { BlockerListHandle } from '@/components/blockers/BlockerList';
import { showApiError } from '@/lib/errors';

export type ViewMode = 'calendar' | 'matrix';

export interface UseSperrterminePageReturn {
  // Data
  /** Nach Mitgliedsfilter und „Vergangene ein/aus“ gefiltert, nur für die Liste. */
  blockers: Blocker[];
  /** Ungefiltert, für Matrix und Kalender: Listenfilter machen dort niemanden frei. */
  allBlockers: Blocker[];
  bandEvents: BandEvent[];
  members: Member[];
  loading: boolean;

  // View mode
  viewMode: ViewMode;
  setViewMode: (mode: ViewMode) => void;

  // Month navigation
  currentMonth: Date;

  // Member colors / visibility
  memberColorMap: Record<number, string>;
  visibleMembers: Set<number>;

  // List filters
  includePast: boolean;
  setIncludePast: (value: boolean) => void;
  memberFilter: number | null;
  setMemberFilter: (memberId: number | null) => void;

  // Matrix-specific filters
  matrixRoleFilter: string;
  setMatrixRoleFilter: (value: string) => void;
  matrixTagFilter: string;
  setMatrixTagFilter: (value: string) => void;
  showInactiveMembers: boolean;
  setShowInactiveMembers: (value: boolean) => void;

  // Popup state
  popupBlocker: Blocker | null;
  popupAnchor: HTMLElement | null;

  // Modal state
  modalOpen: boolean;
  editBlocker: Blocker | null;
  modalInitialDate: Date | null;
  modalPrefilledMemberId: number | undefined;

  // Refs
  listRef: React.RefObject<BlockerListHandle | null>;

  // Sync
  triggerFullSync: () => Promise<void>;

  // Derived values
  activeMembers: Member[];
  calendarBlockers: Blocker[];
  uniqueRoles: string[];
  uniqueTags: string[];
  isEmpty: boolean;
  memberName: (memberId: number) => string;

  // Handlers
  loadData: () => Promise<void>;
  handleNewBlocker: () => void;
  handleCalendarDayClick: (date: Date) => void;
  handleMatrixDayClick: (date: Date, memberId: number) => void;
  handleModalOpenChange: (open: boolean) => void;
  handleModalSaved: () => Promise<void>;
  handleBlockerClick: (blocker: Blocker, el: HTMLElement) => void;
  handlePopupClose: () => void;
  handlePopupEdit: (blocker: Blocker) => void;
  handlePopupDelete: (
    blocker: Blocker,
    deleteSeries: boolean,
    allMembers: boolean,
  ) => Promise<void>;
  handlePrevMonth: () => void;
  handleNextMonth: () => void;
  handleToday: () => void;
  handleToggleMember: (memberId: number) => void;
}

export function useSperrterminePage(): UseSperrterminePageReturn {
  const [blockers, setBlockers] = useState<Blocker[]>([]);
  const [allBlockers, setAllBlockers] = useState<Blocker[]>([]);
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
  // D-07: der Sperrtermine-Sync-Button ist ein Sync ohne Mailversand --
  // notify=true bleibt exklusiv dem Header-Bestaetigungsdialog vorbehalten.
  const { triggerFullSync: triggerFullSyncNoNotify } = useSyncState();
  const triggerFullSync = useCallback(
    () => triggerFullSyncNoNotify(false),
    [triggerFullSyncNoNotify],
  );

  // Generation counter for loadData race protection. Rapid filter changes
  // would otherwise let the last-resolving call win — even if the user has
  // since moved on. Bump on entry, ignore the result if it has been bumped
  // again before we finished.
  const loadGenRef = useRef(0);

  const loadData = useCallback(async () => {
    const myGen = ++loadGenRef.current;
    try {
      // Beide Sperrlisten im selben Ladevorgang, damit sie immer zum selben Stand gehören.
      const [blockerList, allBlockerList, eventList, memberList] = await Promise.all([
        api.listBlockers(memberFilter ?? undefined, includePast),
        api.listBlockers(undefined, true),
        api.listEvents(),
        api.listMembers(),
      ]);

      if (myGen !== loadGenRef.current) return; // stale result, discard

      // Build color map
      const colorMap: Record<number, string> = {};
      const activeMbrs = memberList.filter((m) => m.active === 1);
      activeMbrs.forEach((m, i) => {
        colorMap[m.id] = getMemberColor(i);
      });

      setBlockers(blockerList);
      setAllBlockers(allBlockerList);
      setBandEvents(eventList);
      setMembers(memberList);
      setMemberColorMap(colorMap);

      // Initialize visibleMembers with all active members (only on first load);
      // otherwise intersect with current active IDs so deleted members do not
      // linger in the visibility set.
      const activeIds = new Set(activeMbrs.map((m) => m.id));
      setVisibleMembers((prev) => {
        if (prev.size === 0) return new Set(activeIds);
        const next = new Set<number>();
        for (const id of prev) if (activeIds.has(id)) next.add(id);
        return next;
      });
    } catch (err) {
      if (myGen !== loadGenRef.current) return;
      showApiError(err, 'Sperrtermine konnten nicht geladen werden');
    } finally {
      if (myGen === loadGenRef.current) {
        setLoading(false);
      }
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

  // PERF-04: stabile Identitaet (nur State-Setter), damit memo(BlockerList) beim Monatswechsel greift.
  const handlePopupEdit = useCallback((blocker: Blocker) => {
    setPopupBlocker(null);
    setPopupAnchor(null);
    setEditBlocker(blocker);
    setModalInitialDate(null);
    setModalPrefilledMemberId(undefined);
    setModalOpen(true);
  }, []);

  async function handlePopupDelete(blocker: Blocker, deleteSeries: boolean, allMembers: boolean) {
    try {
      await api.deleteBlocker(blocker.id, deleteSeries, allMembers);
      setPopupBlocker(null);
      setPopupAnchor(null);
      await loadData();
    } catch (err) {
      showApiError(err, 'Blocker konnte nicht gelöscht werden');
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

  // Derived values
  const calendarBlockers = useMemo(
    () => allBlockers.filter((b) => visibleMembers.has(b.member_id)),
    [allBlockers, visibleMembers],
  );

  const activeMembers = useMemo(() => members.filter((m) => m.active === 1), [members]);

  const uniqueRoles = useMemo(
    () => Array.from(new Set(members.map((m) => m.role).filter(Boolean))).sort(),
    [members],
  );

  const uniqueTags = useMemo(
    () =>
      Array.from(
        new Set(
          members.flatMap((m) => {
            try {
              return JSON.parse(m.tags ?? '[]') as string[];
            } catch {
              return [];
            }
          }),
        ),
      ).sort(),
    [members],
  );

  // Globaler Empty-State nur, wenn es gar keine Sperre gibt, auch keine vergangene.
  // Er hängt an der vollständigen Liste: Ein Listenfilter ohne Treffer blendet so das
  // Layout samt Filter-Select nicht aus, BlockerList zeigt dann intern
  // "Keine Sperrtermine gefunden.".
  const isEmpty = !loading && allBlockers.length === 0;

  const memberName = useCallback(
    (memberId: number): string => {
      return members.find((m) => m.id === memberId)?.name ?? 'Unbekannt';
    },
    [members],
  );

  return {
    blockers,
    allBlockers,
    bandEvents,
    members,
    loading,

    viewMode,
    setViewMode,

    currentMonth,

    memberColorMap,
    visibleMembers,

    includePast,
    setIncludePast,
    memberFilter,
    setMemberFilter,

    matrixRoleFilter,
    setMatrixRoleFilter,
    matrixTagFilter,
    setMatrixTagFilter,
    showInactiveMembers,
    setShowInactiveMembers,

    popupBlocker,
    popupAnchor,

    modalOpen,
    editBlocker,
    modalInitialDate,
    modalPrefilledMemberId,

    listRef,

    triggerFullSync,

    activeMembers,
    calendarBlockers,
    uniqueRoles,
    uniqueTags,
    isEmpty,
    memberName,

    loadData,
    handleNewBlocker,
    handleCalendarDayClick,
    handleMatrixDayClick,
    handleModalOpenChange,
    handleModalSaved,
    handleBlockerClick,
    handlePopupClose,
    handlePopupEdit,
    handlePopupDelete,
    handlePrevMonth,
    handleNextMonth,
    handleToday,
    handleToggleMember,
  };
}
