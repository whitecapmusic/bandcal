import { useState, useEffect, useCallback, useMemo, useRef } from 'react';
import { addMonths, isSameMonth, subMonths } from 'date-fns';
import { toast } from 'sonner';
import { api, type Blocker, type BandEvent, type Member, getMemberColor } from '@/lib/api';
import { useSyncState } from '@/hooks/useSyncState';
import type { BlockerListHandle } from '@/components/blockers/BlockerList';
import type { BlockerClickOptions } from '@/components/blockers/AvailabilityMatrix';
import { showApiError } from '@/lib/errors';
import { loadErrorId } from '@/lib/loadErrorId';
import { useEventHidden } from '@/lib/pendingDeletes';
import { reloadKeepingFocus } from '@/hooks/useReloadAfterSync';
import { offerBlockerUndo } from '@/lib/blockerUndo';
import { clearJumpTarget, useJumpTarget, type JumpTarget } from '@/lib/jumpTarget';
import { parseLocalISO } from '@/lib/dates';

export type ViewMode = 'calendar' | 'matrix';

const BLOCKER_GONE = 'Der Sperrtermin wurde nicht gefunden.';

export interface UseSperrterminePageReturn {
  // Data
  /** Nach Mitgliedsfilter und „Vergangene ein/aus“ gefiltert, nur für die Liste. */
  blockers: Blocker[];
  /** Ungefiltert, für Matrix und Kalender: Listenfilter machen dort niemanden frei. */
  allBlockers: Blocker[];
  bandEvents: BandEvent[];
  members: Member[];
  /** Noch kein Ladevorgang abgeschlossen. */
  loading: boolean;
  /** Der letzte Versuch ist gescheitert und es steht gar kein Sperrtermin da. */
  loadFailed: boolean;
  /** Der letzte Versuch ist gescheitert, auch wenn ein früherer Bestand stehen bleibt. */
  lastLoadFailed: boolean;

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
  popupByKeyboard: boolean;
  /** `key` für das Popup: wechselt, wenn ein offenes Popup den Fokus übernehmen soll. */
  popupInstance: number;
  /** Nur bei mehreren Sperren am Tag, `index` ab 1. */
  popupPosition: { index: number; total: number } | undefined;

  // Modal state
  modalOpen: boolean;
  editBlocker: Blocker | null;
  modalInitialDate: Date | null;
  modalPrefilledMemberId: number | undefined;

  // Refs
  listRef: React.RefObject<BlockerListHandle | null>;
  newBlockerButtonRef: React.RefObject<HTMLButtonElement | null>;

  // Sync
  triggerFullSync: () => Promise<void>;

  // Derived values
  activeMembers: Member[];
  uniqueRoles: string[];
  uniqueTags: string[];
  isEmpty: boolean;
  memberName: (memberId: number) => string;

  // Handlers
  loadData: () => Promise<void>;
  handleRetryLoad: () => Promise<void>;
  handleNewBlocker: () => void;
  handleCalendarDayClick: (date: Date) => void;
  handleMatrixDayClick: (date: Date, memberId: number) => void;
  handleModalOpenChange: (open: boolean) => void;
  handleModalSaved: () => Promise<void>;
  handleBlockerClick: (blocker: Blocker, el: HTMLElement, opts?: BlockerClickOptions) => void;
  handlePopupClose: () => void;
  handleShowNext: () => void;
  handlePopupEdit: (blocker: Blocker) => void;
  handleListEdit: (blocker: Blocker) => void;
  getReturnTarget: () => HTMLElement | null;
  getModalReturnTarget: () => HTMLElement | null;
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

/** Läuft im zweiten Frame, also nach dem React-Commit der neuen Daten. */
function afterCommit(run: () => void) {
  requestAnimationFrame(() => {
    requestAnimationFrame(run);
  });
}

// „Rückgängig“ überlebt Filterwechsel und Seitenwechsel. Es muss mit dem Filter von jetzt
// und auf der Seite von jetzt laden, nicht mit dem Stand beim Löschen.
let mountedLoad: (() => Promise<void>) | null = null;

function reloadMountedPage(): Promise<void> {
  return mountedLoad?.() ?? Promise.resolve();
}

export function useSperrterminePage(): UseSperrterminePageReturn {
  const [blockers, setBlockers] = useState<Blocker[]>([]);
  const [allBlockers, setAllBlockers] = useState<Blocker[]>([]);
  const [bandEvents, setBandEvents] = useState<BandEvent[]>([]);
  const [members, setMembers] = useState<Member[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadFailed, setLoadFailed] = useState(false);
  // Nur der erste Erfolg macht alle aktiven Mitglieder in der Legende sichtbar.
  const hasLoadedRef = useRef(false);
  // Mit welchen Listenfiltern `blockers` geladen wurde.
  const [loadedFilter, setLoadedFilter] = useState<{
    memberFilter: number | null;
    includePast: boolean;
  } | null>(null);
  /** Offenes Sprungziel dieser Seite, `null`, sobald die Seite weg ist. */
  const pendingJumpRef = useRef<JumpTarget | null>(null);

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
  const [popupSiblings, setPopupSiblings] = useState<Blocker[]>([]);
  const [popupByKeyboard, setPopupByKeyboard] = useState(false);
  const [popupInstance, setPopupInstance] = useState(0);

  // D-22: Ziel für den Fokus. Gesetzt nur beim Öffnen per Tastatur, jeder Mausweg leert es.
  const returnFocusRef = useRef<HTMLElement | null>(null);
  // Ersatzziel Kopf-Knopf: nicht, wenn der laufende Weg mit einem Maus-Popup begann.
  const headerFallbackRef = useRef(true);
  // Aktueller Stand für Rückrufe, die erst nach dem Neuladen laufen.
  const openPopupRef = useRef<{ id: number; byKeyboard: boolean } | null>(null);
  openPopupRef.current = popupBlocker && { id: popupBlocker.id, byKeyboard: popupByKeyboard };
  const newBlockerButtonRef = useRef<HTMLButtonElement>(null);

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
  const { isSyncing, triggerFullSync: triggerFullSyncNoNotify } = useSyncState();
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

      const firstLoad = !hasLoadedRef.current;
      hasLoadedRef.current = true;
      setLoadFailed(false);
      setBlockers(blockerList);
      setLoadedFilter({ memberFilter, includePast });
      setAllBlockers(allBlockerList);
      // Ein offenes Popup folgt den neuen Daten und schließt, wenn seine Sperre weg ist.
      // Der Bearbeitungsdialog bleibt, er hält seine eigene Kopie.
      const byId = new Map(allBlockerList.map((b) => [b.id, b]));
      setPopupBlocker((prev) => (prev ? (byId.get(prev.id) ?? null) : null));
      setPopupSiblings((prev) => prev.flatMap((b) => byId.get(b.id) ?? []));
      setBandEvents(eventList);
      setMembers(memberList);
      setMemberColorMap(colorMap);

      // Initialize visibleMembers with all active members (only on first load,
      // „Keine“ in der Legende ist auch eine leere Menge und bleibt);
      // otherwise intersect with current active IDs so deleted members do not
      // linger in the visibility set.
      const activeIds = new Set(activeMbrs.map((m) => m.id));
      setVisibleMembers((prev) => {
        if (firstLoad) return new Set(activeIds);
        const next = new Set<number>();
        for (const id of prev) if (activeIds.has(id)) next.add(id);
        return next;
      });
    } catch (err) {
      if (myGen !== loadGenRef.current) return;
      setLoadFailed(true);
      // D-26: Nach einem gescheiterten Laden springt kein späteres mehr.
      if (pendingJumpRef.current) clearJumpTarget(pendingJumpRef.current);
      showApiError(err, 'Sperrtermine konnten nicht geladen werden', { id: loadErrorId(err) });
    } finally {
      if (myGen === loadGenRef.current) {
        setLoading(false);
      }
    }
  }, [memberFilter, includePast]);

  useEffect(() => {
    void loadData();
  }, [loadData]);

  useEffect(() => {
    mountedLoad = loadData;
    return () => {
      if (mountedLoad === loadData) mountedLoad = null;
    };
  }, [loadData]);

  // Ein Sync kann Sperren importiert haben, auch ein abgebrochener oder gescheiterter:
  // bei jedem Ende neu laden. Das erste Laden übernimmt der Effekt oben.
  const wasSyncingRef = useRef(isSyncing);
  useEffect(() => {
    if (wasSyncingRef.current && !isSyncing) {
      // Nimmt das Neuladen das fokussierte Element weg, geht der Fokus an den Kopf-Knopf.
      // `body` bleibt immer eingehängt: Lag der Fokus dort, springt nichts.
      const focused = document.activeElement;
      const hadPopup = openPopupRef.current !== null;
      void loadData().then(() => {
        afterCommit(() => {
          const open = openPopupRef.current;
          // Ein Balken wird neu eingehängt, wenn er die Stapelzeile oder den Starttag wechselt:
          // das Popup am neuen verankern. Ohne neuen Balken bleibt der alte Anker, ohne
          // Anker wäre das Popup zu.
          if (open) {
            const bar = document.querySelector<HTMLElement>(`[data-blocker-id="${open.id}"]`);
            setPopupAnchor((anchor) => (anchor?.isConnected ? anchor : (bar ?? anchor)));
          }
          if (!focused || focused.isConnected || document.activeElement !== document.body) return;
          // Fokus außerhalb würde ein offenes Popup schließen. Per Maus geöffnet bleibt er
          // deshalb, wo er ist. Per Tastatur geöffnet hat es nur den fokussierten Knopf
          // verloren, neu eingehängt nimmt es ihn wieder auf.
          // Schließt das Neuladen ein offenes Popup, gilt dessen Ziel: Radix gibt den Fokus
          // nicht sicher vor diesem Frame dorthin zurück.
          if (!open) {
            const target = hadPopup ? returnFocusRef.current : null;
            (target?.isConnected ? target : newBlockerButtonRef.current)?.focus();
          } else if (open.byKeyboard) setPopupInstance((n) => n + 1);
        });
      });
    }
    wasSyncingRef.current = isSyncing;
  }, [isSyncing, loadData]);

  // Bei Erfolg verschwindet der Knopf, den der Fokus trug.
  // Stabil, damit memo(BlockerList) auch mit Ladefehler greift.
  const handleRetryLoad = useCallback(
    () => reloadKeepingFocus(loadData, () => newBlockerButtonRef.current),
    [loadData],
  );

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

  const getReturnTarget = useCallback(() => {
    const target = returnFocusRef.current;
    return target?.isConnected ? target : null;
  }, []);

  const getModalReturnTarget = useCallback(
    () => getReturnTarget() ?? (headerFallbackRef.current ? newBlockerButtonRef.current : null),
    [getReturnTarget],
  );

  // Nach einer Datenänderung kann das fokussierte Element verschwunden sein. Erst der zweite
  // Frame liegt sicher hinter dem React-Commit, vorher ist das alte Element noch da.
  const restoreLostFocus = useCallback(() => {
    afterCommit(() => {
      if (document.activeElement === document.body) getModalReturnTarget()?.focus();
    });
  }, [getModalReturnTarget]);

  function handleBlockerClick(blocker: Blocker, el: HTMLElement, opts?: BlockerClickOptions) {
    const byKeyboard = opts?.keyboard ?? false;
    // Per Maus geöffnet, dann Enter auf dem Balken: Radix setzt den Fokus nur beim Einhängen
    // hinein, deshalb das Popup neu einhängen.
    if (byKeyboard && popupBlocker) setPopupInstance((n) => n + 1);
    setPopupBlocker(blocker);
    setPopupAnchor(el);
    setPopupSiblings(opts?.siblings ?? []);
    setPopupByKeyboard(byKeyboard);
    // Ein Balken verschwindet beim Löschen, seine Tageszelle bleibt.
    returnFocusRef.current = byKeyboard
      ? (el.closest<HTMLElement>('[role="gridcell"]') ?? el)
      : null;
    headerFallbackRef.current = byKeyboard;
  }

  const popupPosition =
    popupBlocker && popupSiblings.length > 1
      ? {
          index: popupSiblings.findIndex((b) => b.id === popupBlocker.id) + 1,
          total: popupSiblings.length,
        }
      : undefined;

  function handleShowNext() {
    if (!popupBlocker || popupSiblings.length === 0) return;
    const current = popupSiblings.findIndex((b) => b.id === popupBlocker.id);
    setPopupBlocker(popupSiblings[(current + 1) % popupSiblings.length]);
  }

  function handlePopupClose() {
    setPopupBlocker(null);
    setPopupAnchor(null);
  }

  // Alle Wege in den Dialog laufen hier durch. „page“ (Kopf, Tag, Liste) vergisst ein früheres
  // Ziel, aus dem Popup bleibt stehen, was beim Öffnen des Popups gemerkt wurde (D-22).
  // PERF-04: stabile Identitaet (nur Refs und State-Setter), damit memo(BlockerList) greift.
  const openModal = useCallback(
    (from: 'popup' | 'page', blocker: Blocker | null, date: Date | null, memberId?: number) => {
      if (from === 'page') {
        returnFocusRef.current = null;
        headerFallbackRef.current = true;
      }
      setEditBlocker(blocker);
      setModalInitialDate(date);
      setModalPrefilledMemberId(memberId);
      setModalOpen(true);
    },
    [],
  );

  const closePopup = useCallback(() => {
    setPopupBlocker(null);
    setPopupAnchor(null);
  }, []);

  const handlePopupEdit = useCallback(
    (blocker: Blocker) => {
      closePopup();
      openModal('popup', blocker, null);
    },
    [closePopup, openModal],
  );

  const handleListEdit = useCallback(
    (blocker: Blocker) => {
      closePopup();
      openModal('page', blocker, null);
    },
    [closePopup, openModal],
  );

  async function handlePopupDelete(blocker: Blocker, deleteSeries: boolean, allMembers: boolean) {
    try {
      const rows = await api.deleteBlocker(blocker.id, deleteSeries, allMembers);
      const memberNames = new Map(members.map((m) => [m.id, m.name]));
      offerBlockerUndo(rows, memberNames, () => void reloadMountedPage());
      setPopupBlocker(null);
      setPopupAnchor(null);
      await loadData();
      if (returnFocusRef.current) restoreLostFocus();
    } catch (err) {
      showApiError(err, 'Blocker konnte nicht gelöscht werden');
    }
  }

  /** Calendar view: day click just pre-fills date (no member pre-selection) */
  function handleCalendarDayClick(date: Date) {
    // Scroll list to this date
    listRef.current?.scrollToDate(date);
    // Open modal with pre-filled date
    openModal('page', null, date);
  }

  /** Matrix view: day click pre-fills both date AND member */
  function handleMatrixDayClick(date: Date, memberId: number) {
    openModal('page', null, date, memberId);
  }

  function handleNewBlocker() {
    openModal('page', null, null);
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
    restoreLostFocus();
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

  // D-26: Sprung von einem Suchtreffer zur Zeile.
  const jumpTarget = useJumpTarget('blocker');
  /** Je Ziel wird höchstens einmal nachgeladen. `seen` ist der Bestand von davor. */
  const jumpReloadRef = useRef<{ target: JumpTarget; seen: Blocker[] } | null>(null);

  useEffect(() => {
    pendingJumpRef.current = jumpTarget;
    return () => {
      pendingJumpRef.current = null;
      // Verlässt der Nutzer die Seite vor dem Sprung, bleibt das Ziel nicht liegen. Erst danach
      // prüfen: StrictMode hängt sofort wieder ein und setzt die Ref erneut.
      if (jumpTarget) {
        queueMicrotask(() => {
          if (pendingJumpRef.current !== jumpTarget) clearJumpTarget(jumpTarget);
        });
      }
    };
  }, [jumpTarget]);

  useEffect(() => {
    // Das erste Laden läuft noch.
    if (!jumpTarget || loading) return;
    const blocker = allBlockers.find((b) => b.id === jumpTarget.id);

    function giveUp() {
      clearJumpTarget();
      toast.error(BLOCKER_GONE);
    }

    // Die Suche lädt frisch, die offene Seite kann älter sein.
    if (!blocker || loadFailed) {
      const requested = jumpReloadRef.current;
      if (requested?.target !== jumpTarget) {
        jumpReloadRef.current = { target: jumpTarget, seen: allBlockers };
        void loadData();
      } else if (!blocker && requested.seen !== allBlockers) {
        // Ein neuerer Bestand ist da. Ein gescheitertes Laden hat das Ziel schon gelöscht.
        giveUp();
      }
      return;
    }

    // Nach einem Filterwechsel gehört `blockers` kurz noch zum alten Filter.
    if (loadedFilter?.memberFilter !== memberFilter || loadedFilter.includePast !== includePast) {
      return;
    }

    // Die Liste gibt es nur in der Kalenderansicht.
    if (viewMode !== 'calendar') {
      setViewMode('calendar');
      return;
    }

    if (!blockers.some((b) => b.id === blocker.id)) {
      if (memberFilter !== null && memberFilter !== blocker.member_id) {
        setMemberFilter(null);
        return;
      }
      // Was vergangen ist, entscheidet das Backend, nicht die Uhr hier.
      if (!includePast) {
        setIncludePast(true);
        return;
      }
    }

    if (!listRef.current?.revealBlocker(blocker.id)) {
      giveUp();
      return;
    }
    // Eine Zeile gibt es nur bei lesbarem Datum.
    const start = parseLocalISO(blocker.start_at);
    setCurrentMonth((prev) => (isSameMonth(prev, start) ? prev : start));
    clearJumpTarget();
  }, [
    jumpTarget,
    loading,
    loadFailed,
    loadedFilter,
    allBlockers,
    blockers,
    memberFilter,
    includePast,
    viewMode,
    loadData,
  ]);

  // D-07: Zum Löschen vorgemerkte Termine fehlen im Kalender; `bandEvents` selbst bleibt
  // unverändert, damit „Rückgängig“ ohne Neuladen auskommt.
  const isEventHidden = useEventHidden();
  const visibleBandEvents = useMemo(
    () => bandEvents.filter((e) => !isEventHidden(e)),
    [bandEvents, isEventHidden],
  );

  // Derived values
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
  // Ohne geladene Daten ist „keine Sperre“ nicht bekannt, dann gilt loadFailed.
  const isEmpty = !loading && !loadFailed && allBlockers.length === 0;

  const memberName = useCallback(
    (memberId: number): string => {
      return members.find((m) => m.id === memberId)?.name ?? 'Unbekannt';
    },
    [members],
  );

  return {
    blockers,
    allBlockers,
    bandEvents: visibleBandEvents,
    members,
    loading,
    // D-22, D-38: Die ganze Seite nur, wenn weder Kalender noch Liste etwas haben.
    loadFailed: loadFailed && allBlockers.length === 0,
    lastLoadFailed: loadFailed,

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
    popupByKeyboard,
    popupInstance,
    popupPosition,

    modalOpen,
    editBlocker,
    modalInitialDate,
    modalPrefilledMemberId,

    listRef,
    newBlockerButtonRef,

    triggerFullSync,

    activeMembers,
    uniqueRoles,
    uniqueTags,
    isEmpty,
    memberName,

    loadData: reloadMountedPage,
    handleRetryLoad,
    handleNewBlocker,
    handleCalendarDayClick,
    handleMatrixDayClick,
    handleModalOpenChange,
    handleModalSaved,
    handleBlockerClick,
    handlePopupClose,
    handleShowNext,
    handlePopupEdit,
    handleListEdit,
    getReturnTarget,
    getModalReturnTarget,
    handlePopupDelete,
    handlePrevMonth,
    handleNextMonth,
    handleToday,
    handleToggleMember,
  };
}
