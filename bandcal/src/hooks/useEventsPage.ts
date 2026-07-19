import { useState, useEffect, useCallback, useMemo, useRef } from 'react';
import { useSearchParams } from 'react-router';
import { isPast } from 'date-fns';
import {
  api,
  type BandEvent,
  type ICloudEvent,
  type Blocker,
  type Member,
  type EventStatus,
  type EventType,
  type EventConflict,
  type EventSendStatus,
} from '@/lib/api';
import { useTheme } from '@/hooks/useTheme';
import { showApiError } from '@/lib/errors';
import { parseLocalISO } from '@/lib/dates';
import type { EventPrefill } from '@/hooks/useEventForm';

export type ViewMode = 'list' | 'calendar' | 'icloud';

export const ALL_STATUSES: EventStatus[] = ['TENTATIVE', 'NEGOTIATING', 'CONFIRMED', 'CANCELLED'];
export const ALL_TYPES: EventType[] = ['Gig', 'Probe', 'Meeting', 'Sonstiges'];

export interface UseEventsPageParams {
  defaultView?: 'list' | 'calendar';
}

export interface UseEventsPageReturn {
  // Data
  events: BandEvent[];
  filteredEvents: BandEvent[];
  memberMap: Record<number, number[]>;
  conflictMap: Map<number, EventConflict[]>;
  sendStatusMap: Map<number, EventSendStatus>;
  blockers: Blocker[];
  members: Member[];

  // Modal state
  editEvent: BandEvent | null;
  modalOpen: boolean;
  modalInitialDate: Date | undefined;
  modalPrefill: EventPrefill | null;

  // Batch forward dialog
  batchDialogOpen: boolean;
  setBatchDialogOpen: (open: boolean) => void;
  batchEvents: ICloudEvent[];
  setBatchEvents: (events: ICloudEvent[]) => void;

  // View + filters
  view: ViewMode;
  setView: (view: ViewMode) => void;
  activeStatuses: Set<EventStatus>;
  activeTypes: Set<EventType>;
  showPast: boolean;
  setShowPast: React.Dispatch<React.SetStateAction<boolean>>;
  isDark: boolean;

  // Popup
  popupEvent: BandEvent | null;
  popupAnchor: HTMLElement | null;

  // Cancel dialog
  cancelDialogEvent: BandEvent | null;
  setCancelDialogEvent: (event: BandEvent | null) => void;

  // Send dialog
  sendDialogEvent: BandEvent | null;

  // Refresh
  refreshCounter: number;

  // Ref
  importTabRefreshRef: React.MutableRefObject<(() => void) | null>;

  // Handlers
  loadEvents: () => Promise<BandEvent[]>;
  handleNewEvent: () => void;
  handleEdit: (event: BandEvent) => void;
  handleModalOpenChange: (open: boolean) => void;
  handleSaved: () => Promise<void>;
  handleCalendarDayClick: (date: Date) => void;
  handleCalendarEventClick: (event: BandEvent, el: HTMLElement) => void;
  handlePopupClose: () => void;
  handlePopupEdit: (event: BandEvent) => void;
  handleRequestSend: (event: BandEvent) => void;
  handleSendDialogClose: () => void;
  handleRequestCancel: (event: BandEvent) => void;
  handleStatusChange: (id: number, status: EventStatus) => Promise<void>;
  toggleStatus: (status: EventStatus) => void;
  toggleType: (type: EventType) => void;

  // iCloud forward handlers (used by ImportTab inline callbacks)
  handleForwardSingle: (icloudEvent: ICloudEvent) => void;
  handleForwardBatch: (selectedEvents: ICloudEvent[]) => void;
  handleImportTabRefresh: (refreshFn: () => void) => void;
}

export function useEventsPage({ defaultView }: UseEventsPageParams = {}): UseEventsPageReturn {
  const [events, setEvents] = useState<BandEvent[]>([]);
  const [memberMap, setMemberMap] = useState<Record<number, number[]>>({});
  const [conflictMap, setConflictMap] = useState<Map<number, EventConflict[]>>(new Map());
  const [sendStatusMap, setSendStatusMap] = useState<Map<number, EventSendStatus>>(new Map());
  const [blockers, setBlockers] = useState<Blocker[]>([]);
  const [members, setMembers] = useState<Member[]>([]);
  const [editEvent, setEditEvent] = useState<BandEvent | null>(null);
  const [modalOpen, setModalOpen] = useState(false);
  const [modalInitialDate, setModalInitialDate] = useState<Date | undefined>(undefined);
  const [modalPrefill, setModalPrefill] = useState<EventPrefill | null>(null);

  // Batch forward dialog state
  const [batchDialogOpen, setBatchDialogOpen] = useState(false);
  const [batchEvents, setBatchEvents] = useState<ICloudEvent[]>([]);

  // Ref to ImportTab's refresh function
  const importTabRefreshRef = useRef<(() => void) | null>(null);
  const [view, setView] = useState<ViewMode>(defaultView ?? 'list');
  const [searchParams, setSearchParams] = useSearchParams();

  // Shared filter state (applied to both list and calendar views)
  const [activeStatuses, setActiveStatuses] = useState<Set<EventStatus>>(
    new Set(['TENTATIVE', 'NEGOTIATING', 'CONFIRMED', 'CANCELLED']),
  );
  const [activeTypes, setActiveTypes] = useState<Set<EventType>>(new Set(ALL_TYPES));
  const [showPast, setShowPast] = useState(false);
  const { theme } = useTheme();
  const isDark = theme === 'dark';

  function toggleStatus(status: EventStatus) {
    setActiveStatuses((prev) => {
      const next = new Set(prev);
      if (next.has(status)) next.delete(status);
      else next.add(status);
      return next;
    });
  }

  function toggleType(type: EventType) {
    setActiveTypes((prev) => {
      const next = new Set(prev);
      if (next.has(type)) next.delete(type);
      else next.add(type);
      return next;
    });
  }

  // Apply shared status + type filters; past filter only applies to list view
  const filteredEvents = useMemo(() => {
    return events
      .filter((e) => activeStatuses.has(e.status))
      .filter((e) => activeTypes.has(e.event_type))
      .filter((e) => {
        // Calendar/iCloud always shows events for visible period; list hides past by default
        if (view === 'calendar' || view === 'icloud' || showPast) return true;
        // [FE-BUG-04 / D-10] Render-Pfad: kaputtes end_at → Event nicht filtern (zeige es).
        try {
          return !isPast(parseLocalISO(e.end_at));
        } catch {
          return true;
        }
      })
      .sort((a, b) => a.start_at.localeCompare(b.start_at));
  }, [events, activeStatuses, activeTypes, showPast, view]);

  // Counter incremented on every loadEvents() so SendStatusBadge re-fetches even
  // when event.updated_at hasn't changed (e.g. after sending invitation emails)
  const refreshCounterRef = useRef(0);
  const [refreshCounter, setRefreshCounter] = useState(0);

  // Detail popup state
  const [popupEvent, setPopupEvent] = useState<BandEvent | null>(null);
  const [popupAnchor, setPopupAnchor] = useState<HTMLElement | null>(null);

  // Cancel dialog state -- shown automatically when status changes to CANCELLED
  const [cancelDialogEvent, setCancelDialogEvent] = useState<BandEvent | null>(null);

  // Send dialog state -- lifted from EventDetailPopup to avoid Radix-Popover
  // lifecycle race (FEM02 / Plan 260527-ve3).
  const [sendDialogEvent, setSendDialogEvent] = useState<BandEvent | null>(null);

  // [FE-BUG-05 / D-12] Race-Counter für loadEvents — verhindert dass langsamere
  // ältere Calls die UI-State-Setter NACH einem schnelleren neueren Call aufrufen.
  // Separat von refreshCounterRef (Z.157), das eine andere Semantik hat (D-14).
  const loadSeqRef = useRef(0);

  const loadEvents = useCallback(async (): Promise<BandEvent[]> => {
    // [FE-BUG-05 / D-12] Sequence-Counter: jeder Call kriegt eine eindeutige ID.
    // Wenn nach einem await ein NEUERER Call gestartet wurde, return früh ohne Setter.
    const myId = ++loadSeqRef.current;
    try {
      const list = await api.listEvents();
      if (myId !== loadSeqRef.current) return [];
      setEvents(list);

      // Load member IDs per event in ONE batch call (FE-PERF-03 / D-14),
      // plus blockers + members in parallel.
      let map: Record<number, number[]> = {};
      // [D-06a / AUD-008] Ein fehlgeschlagener Batch-Load darf memberMap nie
      // ueberschreiben — sonst loescht das naechste Speichern eines VOELLIG
      // ANDEREN, gerade offenen Events dessen komplette Teilnehmerliste
      // (stiller Datenverlust). Bei Fehlschlag bleibt der bisherige
      // memberMap-State unangetastet (kein setMemberMap weiter unten).
      let batchLoadFailed = false;
      if (list.length > 0) {
        try {
          const ids = list.map((e) => e.id);
          const record = await api.getEventMembersBatch(ids);
          if (myId !== loadSeqRef.current) return [];
          // Tauri JSON serialization gibt string-keys zurück (HashMap<i64, ...> → Record<string, ...>).
          map = Object.fromEntries(Object.entries(record).map(([k, v]) => [Number(k), v]));
        } catch (err) {
          if (myId !== loadSeqRef.current) return [];
          batchLoadFailed = true;
          showApiError(err, 'Teilnehmer konnten nicht geladen werden');
        }
      }
      const [blkrs, mbrs] = await Promise.all([
        api.listBlockers(undefined, false).catch((err) => {
          showApiError(err, 'Sperrtermine konnten nicht geladen werden');
          return [] as Blocker[];
        }),
        api.listMembers().catch((err) => {
          showApiError(err, 'Mitglieder konnten nicht geladen werden');
          return [] as Member[];
        }),
      ]);
      if (myId !== loadSeqRef.current) return [];
      // [D-06a] Kein unbedingtes setMemberMap mehr — bei Batch-Fehlschlag bleibt
      // der vorherige State erhalten statt mit einer leeren Map ueberschrieben
      // zu werden. Blocker/Members-Laden laeuft bewusst IMMER weiter (kein
      // frueher Return im obigen catch-Block, Landmine L-7).
      if (!batchLoadFailed) {
        setMemberMap(map);
      }
      setBlockers(blkrs);
      setMembers(mbrs);

      // Batch-load conflicts for ALL events (including past and cancelled per design decision)
      if (list.length > 0) {
        try {
          const eventIds = list.map((e) => e.id);
          const allConflicts = await api.getConflictsForEvents(eventIds);
          if (myId !== loadSeqRef.current) return [];
          // Build Map<eventId, EventConflict[]> for O(1) lookup by event
          const cMap = new Map<number, EventConflict[]>();
          for (const conflict of allConflicts) {
            const existing = cMap.get(conflict.eventId);
            if (existing) {
              existing.push(conflict);
            } else {
              cMap.set(conflict.eventId, [conflict]);
            }
          }
          setConflictMap(cMap);
        } catch (err) {
          showApiError(err, 'Konflikte konnten nicht geladen werden');
          setConflictMap(new Map());
        }
      } else {
        setConflictMap(new Map());
      }

      // Batch-load send statuses for all events
      if (list.length > 0) {
        try {
          const eventIds = list.map((e) => e.id);
          const statusRecord = await api.getSendStatusesBatch(eventIds);
          if (myId !== loadSeqRef.current) return [];
          const sMap = new Map<number, EventSendStatus>();
          for (const [idStr, status] of Object.entries(statusRecord)) {
            sMap.set(Number(idStr), status);
          }
          setSendStatusMap(sMap);
        } catch (err) {
          showApiError(err, 'Sendestatus konnte nicht geladen werden');
          setSendStatusMap(new Map());
        }
      } else {
        setSendStatusMap(new Map());
      }

      // Increment refreshCounter so SendStatusBadges re-fetch on every reload,
      // including after sending emails (where event.updated_at doesn't change).
      // [FE-BUG-05 / D-14] refreshCounterRef bleibt unangetastet — andere Semantik.
      refreshCounterRef.current += 1;
      setRefreshCounter(refreshCounterRef.current);

      return list;
    } catch (err) {
      if (myId !== loadSeqRef.current) return [];
      showApiError(err, 'Termine konnten nicht geladen werden');
      return [];
    }
  }, []);

  useEffect(() => {
    void loadEvents();
  }, [loadEvents]);

  // Handle Ctrl+N shortcut from AppShell: ?new=true opens new event modal
  useEffect(() => {
    if (searchParams.get('new') === 'true') {
      setEditEvent(null);
      setModalInitialDate(undefined);
      setModalPrefill(null);
      setModalOpen(true);
      setSearchParams({});
    }
  }, [searchParams, setSearchParams]);

  function handleNewEvent() {
    setEditEvent(null);
    setModalInitialDate(undefined);
    setModalPrefill(null);
    setModalOpen(true);
  }

  function handleEdit(event: BandEvent) {
    setEditEvent(event);
    setModalInitialDate(undefined);
    setModalPrefill(null);
    setModalOpen(true);
  }

  async function handleStatusChange(id: number, status: EventStatus) {
    // Capture the event from current state BEFORE the reload — if loadEvents()
    // is preempted (race) or the event disappears from the filtered list, the
    // cancel-prompt would otherwise be silently swallowed.
    const eventBeforeReload = events.find((e) => e.id === id) ?? null;
    try {
      await api.updateEventStatus(id, status);
      const updatedEvents = await loadEvents();

      // Prompt to send cancel emails immediately when an event is marked cancelled
      if (status === 'CANCELLED') {
        const cancelledEvent = updatedEvents.find((e) => e.id === id) ?? eventBeforeReload;
        if (cancelledEvent) {
          setCancelDialogEvent(cancelledEvent);
        }
      }
    } catch (err) {
      showApiError(err, 'Status konnte nicht geaendert werden');
    }
  }

  async function handleSaved() {
    await loadEvents();
  }

  function handleModalOpenChange(open: boolean) {
    setModalOpen(open);
    if (!open) {
      setEditEvent(null);
      setModalInitialDate(undefined);
      setModalPrefill(null);
    }
  }

  // Calendar: clicking empty day opens create modal with date pre-filled
  function handleCalendarDayClick(date: Date) {
    setEditEvent(null);
    setModalPrefill(null);
    // Pre-fill date at 19:00
    const d = new Date(date);
    d.setHours(19, 0, 0, 0);
    setModalInitialDate(d);
    setModalOpen(true);
  }

  // Calendar: clicking event bar opens detail popup
  function handleCalendarEventClick(event: BandEvent, el: HTMLElement) {
    setPopupEvent(event);
    setPopupAnchor(el);
  }

  function handlePopupClose() {
    setPopupEvent(null);
    setPopupAnchor(null);
  }

  function handlePopupEdit(event: BandEvent) {
    setPopupEvent(null);
    setPopupAnchor(null);
    handleEdit(event);
  }

  // FEM02: Calendar-Popover triggers SendDialog via parent. Popup is closed
  // BEFORE the dialog opens so the Radix Popover onFocusOutside cascade can't
  // unmount the dialog (root cause of the lifecycle race).
  function handleRequestSend(event: BandEvent) {
    setPopupEvent(null);
    setPopupAnchor(null);
    setSendDialogEvent(event);
  }

  function handleSendDialogClose() {
    setSendDialogEvent(null);
  }

  // FEM02: Calendar-Popover triggers CancelDialog via parent (same pattern as
  // handleRequestSend). Converges on the same cancelDialogEvent state used by
  // the status-auto-cancel path in handleStatusChange.
  function handleRequestCancel(event: BandEvent) {
    setPopupEvent(null);
    setPopupAnchor(null);
    setCancelDialogEvent(event);
  }

  // iCloud: forward single event to EventModal with pre-fill
  function handleForwardSingle(icloudEvent: ICloudEvent) {
    setEditEvent(null);
    setModalInitialDate(undefined);
    setModalPrefill({
      title: icloudEvent.title,
      startAt: icloudEvent.startAt,
      endAt: icloudEvent.endAt,
      location: icloudEvent.location ?? '',
      description: icloudEvent.description ?? '',
      icloudEventId: icloudEvent.id,
    });
    setModalOpen(true);
  }

  // iCloud: forward batch of events
  function handleForwardBatch(selectedEvents: ICloudEvent[]) {
    setBatchEvents(selectedEvents);
    setBatchDialogOpen(true);
  }

  // iCloud: register refresh function from ImportTab
  function handleImportTabRefresh(refreshFn: () => void) {
    importTabRefreshRef.current = refreshFn;
  }

  return {
    events,
    filteredEvents,
    memberMap,
    conflictMap,
    sendStatusMap,
    blockers,
    members,

    editEvent,
    modalOpen,
    modalInitialDate,
    modalPrefill,

    batchDialogOpen,
    setBatchDialogOpen,
    batchEvents,
    setBatchEvents,

    view,
    setView,
    activeStatuses,
    activeTypes,
    showPast,
    setShowPast,
    isDark,

    popupEvent,
    popupAnchor,

    cancelDialogEvent,
    setCancelDialogEvent,

    sendDialogEvent,

    refreshCounter,

    importTabRefreshRef,

    loadEvents,
    handleNewEvent,
    handleEdit,
    handleModalOpenChange,
    handleSaved,
    handleCalendarDayClick,
    handleCalendarEventClick,
    handlePopupClose,
    handlePopupEdit,
    handleRequestSend,
    handleSendDialogClose,
    handleRequestCancel,
    handleStatusChange,
    toggleStatus,
    toggleType,

    handleForwardSingle,
    handleForwardBatch,
    handleImportTabRefresh,
  };
}
