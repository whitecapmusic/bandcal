import { useState, useEffect, useLayoutEffect, useCallback, useMemo, useRef } from 'react';
import { useSearchParams } from 'react-router';
import { isPast } from 'date-fns';
import { toast } from 'sonner';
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
  toIcloudSource,
} from '@/lib/api';
import { useTheme } from '@/hooks/useTheme';
import { reloadKeepingFocus, useReloadAfterSync } from '@/hooks/useReloadAfterSync';
import { showApiError } from '@/lib/errors';
import { STALE_OPEN_AGAIN_TEXT, STALE_TEXT } from '@/lib/sendErrors';
import { loadErrorId } from '@/lib/loadErrorId';
import { clearJumpTarget, useJumpTarget, type JumpTarget } from '@/lib/jumpTarget';
import { isEventHidden as isHiddenNow, useEventHidden } from '@/lib/pendingDeletes';
import { parseLocalISO } from '@/lib/dates';
import type { EventPrefill } from '@/hooks/useEventForm';

export type ViewMode = 'list' | 'calendar' | 'icloud';

export const ALL_STATUSES: EventStatus[] = ['TENTATIVE', 'NEGOTIATING', 'CONFIRMED', 'CANCELLED'];
export const ALL_TYPES: EventType[] = ['Gig', 'Probe', 'Meeting', 'Sonstiges'];

const EVENT_GONE = 'Der Termin wurde nicht gefunden.';
/** Nur nach gelungenem Laden. */
const EVENT_GONE_RELOADED = `${EVENT_GONE} Die Liste wurde neu geladen.`;

/** Nur für die Liste: Ein kaputtes `end_at` gilt nicht als vergangen. */
function hasEnded(event: BandEvent): boolean {
  // [FE-BUG-04 / D-10] Render-Pfad: kaputtes end_at → Event nicht filtern (zeige es).
  try {
    return isPast(parseLocalISO(event.end_at));
  } catch {
    return false;
  }
}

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
  /** Der letzte Ladeversuch ist gescheitert und es gibt nichts anzuzeigen. */
  loadFailed: boolean;
  /** Erst nach dem ersten erfolgreichen Laden ist „leer“ bekannt. */
  hasLoaded: boolean;
  /** Es gibt anzeigbare Termine, auch wenn die Filter alle verbergen. */
  hasEvents: boolean;
  /** Schaltet alle Status, alle Typen und „Vergangene anzeigen“ an. */
  resetFilters: () => void;
  handleRetryLoad: () => Promise<void>;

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
  /** Fester Platz für den Fokus, wenn ein Neuladen das fokussierte Element entfernt. */
  newEventButtonRef: React.RefObject<HTMLButtonElement | null>;

  // Handlers
  /** `null`: Die Terminliste ließ sich nicht laden. */
  loadEvents: () => Promise<BandEvent[] | null>;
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
  /** D-42: Nach einem veralteten „Erneut senden“ den Sendedialog mit frischer Zeile öffnen. */
  handleStaleResend: (eventId: number) => Promise<void>;
  handleRequestCancel: (event: BandEvent) => void;
  handleStatusChange: (id: number, status: EventStatus) => Promise<void>;
  /** Nach gescheiterter Absage. `true`: Termin ist weg, gemeldet und Dialog geschlossen. */
  reportIfGone: (id: number) => Promise<boolean>;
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

  const newEventButtonRef = useRef<HTMLButtonElement>(null);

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

  // D-07: Zum Löschen vorgemerkte Termine fehlen überall; `events` selbst bleibt
  // unverändert, damit „Rückgängig“ ohne Neuladen auskommt.
  const isEventHidden = useEventHidden();
  const visibleEvents = useMemo(
    () => events.filter((e) => !isEventHidden(e)),
    [events, isEventHidden],
  );

  const resetFilters = useCallback(() => {
    setActiveStatuses(new Set(ALL_STATUSES));
    setActiveTypes(new Set(ALL_TYPES));
    setShowPast(true);
  }, []);

  // Apply shared status + type filters; past filter only applies to list view
  const filteredEvents = useMemo(() => {
    return visibleEvents
      .filter((e) => activeStatuses.has(e.status))
      .filter((e) => activeTypes.has(e.event_type))
      .filter((e) => {
        // Calendar/iCloud always shows events for visible period; list hides past by default
        if (view === 'calendar' || view === 'icloud' || showPast) return true;
        return !hasEnded(e);
      })
      .sort((a, b) => a.start_at.localeCompare(b.start_at));
  }, [visibleEvents, activeStatuses, activeTypes, showPast, view]);

  // Counter incremented on every loadEvents() so SendStatusBadge re-fetches even
  // when event.updated_at hasn't changed (e.g. after sending invitation emails)
  const refreshCounterRef = useRef(0);
  const [refreshCounter, setRefreshCounter] = useState(0);

  // Detail popup state
  const [popupEvent, setPopupEvent] = useState<BandEvent | null>(null);
  const [popupAnchor, setPopupAnchor] = useState<HTMLElement | null>(null);

  // Cancel dialog state -- opened when the user picks "Abgesagt" on the status badge
  // (the status itself is only set by the dialog buttons, EVT-06).
  const [cancelDialogEvent, setCancelDialogEvent] = useState<BandEvent | null>(null);

  // Send dialog state -- lifted from EventDetailPopup to avoid Radix-Popover
  // lifecycle race (FEM02 / Plan 260527-ve3).
  const [sendDialogEvent, setSendDialogEvent] = useState<BandEvent | null>(null);

  // [FE-BUG-05 / D-12] Race-Counter für loadEvents — verhindert dass langsamere
  // ältere Calls die UI-State-Setter NACH einem schnelleren neueren Call aufrufen.
  // Separat von refreshCounterRef (Z.157), das eine andere Semantik hat (D-14).
  const loadSeqRef = useRef(0);
  /** Offenes Sprungziel dieser Seite: `null`, sobald ein anderes gilt oder die Seite weg ist. */
  const pendingJumpRef = useRef<JumpTarget | null>(null);
  const [loadFailed, setLoadFailed] = useState(false);
  const [hasLoaded, setHasLoaded] = useState(false);

  const loadEvents = useCallback(async (): Promise<BandEvent[] | null> => {
    // [FE-BUG-05 / D-12] Sequence-Counter: jeder Call kriegt eine eindeutige ID.
    // Wenn nach einem await ein NEUERER Call gestartet wurde, return früh ohne Setter.
    const myId = ++loadSeqRef.current;
    try {
      // [PERF-01] Blocker + Mitglieder brauchen keine Event-IDs -> sofort starten,
      // parallel zu listEvents. Eigene Fehlerisolation pro Call (kein Abbruch der
      // uebrigen Loads); der Toast kommt nur, wenn dieser Load noch der aktuelle ist.
      const listP = api.listEvents();
      // D-23: Gleicher Text heißt gleiche id, eine späte Teilabfrage überschriebe die
      // Hauptmeldung. Sie meldet deshalb erst, wenn die Hauptabfrage entschieden ist,
      // und bei gleichem Text gar nicht.
      const mainErrorId = listP.then(() => null, loadErrorId);
      const reportPart = (context: string) => async (err: unknown) => {
        const id = loadErrorId(err);
        if (id !== (await mainErrorId) && myId === loadSeqRef.current) {
          showApiError(err, context, { id });
        }
        return null;
      };
      const blockersP = api
        .listBlockers(undefined, false)
        .catch(reportPart('Sperrtermine konnten nicht geladen werden'));
      const membersP = api
        .listMembers()
        .catch(reportPart('Mitglieder konnten nicht geladen werden'));

      const list = await listP;
      // Überholt: kein Setter, die geholte Liste gilt trotzdem als Antwort.
      if (myId !== loadSeqRef.current) return list;
      setHasLoaded(true);
      setLoadFailed(false);
      setEvents(list);
      // Ein offenes Popup folgt den neuen Daten und schließt, wenn sein Termin weg ist.
      // Offene Dialoge halten ihre eigene Kopie und bleiben unberührt.
      setPopupEvent((prev) => (prev ? (list.find((e) => e.id === prev.id) ?? null) : null));

      // [PERF-01] Die drei ID-basierten Batch-Loads starten gemeinsam (Latenz = max,
      // nicht Summe). allSettled: ein Fehler bricht die anderen nicht ab. Bei leerer
      // Liste kein Batch-Call mit leerer ID-Liste.
      let map: Record<number, number[]> = {};
      // [D-06a / AUD-008] Ein fehlgeschlagener Batch-Load darf memberMap nie
      // ueberschreiben — sonst loescht das naechste Speichern eines VOELLIG
      // ANDEREN, gerade offenen Events dessen komplette Teilnehmerliste
      // (stiller Datenverlust). Bei Fehlschlag bleibt der bisherige
      // memberMap-State unangetastet (kein setMemberMap weiter unten).
      let batchLoadFailed = false;
      let batchError: PromiseRejectedResult | null = null;
      const cMap = new Map<number, EventConflict[]>();
      let conflictsError: PromiseRejectedResult | null = null;
      let sMap = new Map<number, EventSendStatus>();
      let statusError: PromiseRejectedResult | null = null;

      if (list.length > 0) {
        const ids = list.map((e) => e.id);
        const [membersR, conflictsR, statusR] = await Promise.allSettled([
          api.getEventMembersBatch(ids),
          api.getConflictsForEvents(ids),
          api.getSendStatusesBatch(ids),
        ]);
        if (membersR.status === 'fulfilled') {
          // Tauri JSON serialization gibt string-keys zurück (HashMap<i64, ...> → Record<string, ...>).
          map = Object.fromEntries(Object.entries(membersR.value).map(([k, v]) => [Number(k), v]));
          // Das Backend lässt Termine ohne Mitglieder aus: Nach einem erfolgreichen Batch
          // heißt „kein Eintrag“ deshalb „keine Mitglieder“ (bekannt leer). Fehlt der
          // Eintrag danach (Batch fehlgeschlagen), bleibt er `undefined` = unbekannt.
          for (const e of list) map[e.id] ??= [];
        } else {
          batchLoadFailed = true;
          batchError = membersR;
        }
        // Batch-load conflicts for the listed events. Cancelled events are excluded
        // server-side (BLOCK-09, conflicts.rs), so they never show a conflict.
        if (conflictsR.status === 'fulfilled') {
          // Build Map<eventId, EventConflict[]> for O(1) lookup by event
          for (const conflict of conflictsR.value) {
            const existing = cMap.get(conflict.eventId);
            if (existing) {
              existing.push(conflict);
            } else {
              cMap.set(conflict.eventId, [conflict]);
            }
          }
        } else {
          conflictsError = conflictsR;
        }
        // Batch-load send statuses for all events
        if (statusR.status === 'fulfilled') {
          for (const [idStr, status] of Object.entries(statusR.value)) {
            sMap.set(Number(idStr), status);
          }
        } else {
          statusError = statusR;
          sMap = new Map();
        }
      }

      const [blkrs, mbrs] = await Promise.all([blockersP, membersP]);
      // [PERF-01 / T-05-12] Ein einziger loadSeqRef-Check nach dem gemeinsamen Await:
      // ueberlappende loadEvents-Calls -> nur der neueste setzt State und toastet.
      if (myId !== loadSeqRef.current) return list;

      if (batchError) {
        showApiError(batchError.reason, 'Teilnehmer konnten nicht geladen werden', {
          id: loadErrorId(batchError.reason),
        });
      }
      if (conflictsError) {
        showApiError(conflictsError.reason, 'Konflikte konnten nicht geladen werden', {
          id: loadErrorId(conflictsError.reason),
        });
      }
      if (statusError) {
        showApiError(statusError.reason, 'Sendestatus konnte nicht geladen werden', {
          id: loadErrorId(statusError.reason),
        });
      }

      // [D-06a] Kein unbedingtes setMemberMap mehr — bei Batch-Fehlschlag bleibt
      // der vorherige State erhalten statt mit einer leeren Map ueberschrieben
      // zu werden. Blocker/Members-Laden laeuft bewusst IMMER weiter (kein
      // frueher Return im obigen catch-Block, Landmine L-7).
      if (!batchLoadFailed) {
        setMemberMap(map);
      }
      // Ein gescheiterter Teil-Load lässt den vorherigen Stand stehen.
      if (blkrs) setBlockers(blkrs);
      if (mbrs) setMembers(mbrs);
      if (!conflictsError) setConflictMap(cMap);
      setSendStatusMap(sMap);

      // Increment refreshCounter so SendStatusBadges re-fetch on every reload,
      // including after sending emails (where event.updated_at doesn't change).
      // [FE-BUG-05 / D-14] refreshCounterRef bleibt unangetastet — andere Semantik.
      refreshCounterRef.current += 1;
      setRefreshCounter(refreshCounterRef.current);

      return list;
    } catch (err) {
      if (myId !== loadSeqRef.current) return null;
      setLoadFailed(true);
      // D-26: Nach einem gescheiterten Laden springt kein späteres mehr.
      if (pendingJumpRef.current) clearJumpTarget();
      showApiError(err, 'Termine konnten nicht geladen werden', { id: loadErrorId(err) });
      return null;
    }
  }, []);

  useEffect(() => {
    void loadEvents();
  }, [loadEvents]);

  useReloadAfterSync(loadEvents, () => newEventButtonRef.current);

  // D-26: Treffer führen nach `/events`. Die Kalenderseite ist beim Sprung noch
  // eingehängt und würde das Ziel verbrauchen, bevor sie verschwindet.
  const requestedJump = useJumpTarget('event');
  const jumpTarget = defaultView === 'calendar' ? null : requestedJump;
  const reloadedForRef = useRef<JumpTarget | null>(null);

  useEffect(() => {
    pendingJumpRef.current = jumpTarget;
    return () => {
      pendingJumpRef.current = null;
      // Verlässt der Nutzer die Terminseite vor dem Sprung, bleibt das Ziel nicht liegen. Erst
      // danach prüfen: StrictMode hängt sofort wieder ein und setzt die Ref erneut.
      if (jumpTarget) {
        queueMicrotask(() => {
          if (pendingJumpRef.current !== jumpTarget) clearJumpTarget(jumpTarget);
        });
      }
    };
  }, [jumpTarget]);

  useEffect(() => {
    // Das erste Laden läuft noch.
    if (!jumpTarget || (!hasLoaded && !loadFailed)) return;
    const event = visibleEvents.find((e) => e.id === jumpTarget.id);

    if (!event) {
      // Die Suche lädt frisch, die offene Seite kann älter sein: genau einmal nachladen.
      if (reloadedForRef.current === jumpTarget) return;
      reloadedForRef.current = jumpTarget;
      void loadEvents().then((list) => {
        if (pendingJumpRef.current !== jumpTarget) return;
        // Steht er jetzt da, springt dieser Effekt mit den neuen Daten.
        if (list?.some((e) => e.id === jumpTarget.id && !isHiddenNow(e))) return;
        clearJumpTarget();
        // Ohne Liste hat `loadEvents` den Fehler schon gemeldet.
        if (list) toast.error(EVENT_GONE);
      });
      return;
    }

    // Erst Ansicht und nur die nötigen Filter, gesprungen wird im nächsten Durchlauf.
    if (view !== 'list' || !filteredEvents.includes(event)) {
      setView('list');
      if (!activeStatuses.has(event.status) || !activeTypes.has(event.event_type)) resetFilters();
      else if (hasEnded(event)) setShowPast(true);
      return;
    }

    const row = document.querySelector<HTMLElement>(`[data-list-event-id="${event.id}"]`);
    if (!row) return;
    // Ohne Animation, damit reduzierte Bewegung keine Sonderregel braucht.
    row.scrollIntoView({ block: 'center' });
    row.focus({ preventScroll: true });
    clearJumpTarget();
  }, [
    jumpTarget,
    hasLoaded,
    loadFailed,
    visibleEvents,
    filteredEvents,
    view,
    activeStatuses,
    activeTypes,
    loadEvents,
    resetFilters,
  ]);

  // Das Neuladen kann den Balken neu einhängen (anderer Tag): das offene Popup am neuen
  // verankern. Ohne neuen Balken bleibt es an der letzten Stelle.
  useEffect(() => {
    if (!popupEvent || !popupAnchor || popupAnchor.isConnected) return;
    const bar = document.querySelector<HTMLElement>(`[data-event-id="${popupEvent.id}"]`);
    if (bar) setPopupAnchor(bar);
  }, [popupEvent, popupAnchor]);

  // Handle Strg+N shortcut from AppShell: ?new=true opens new event modal
  useEffect(() => {
    if (searchParams.get('new') === 'true') {
      setEditEvent(null);
      setModalInitialDate(undefined);
      setModalPrefill(null);
      setModalOpen(true);
      setSearchParams({});
    }
  }, [searchParams, setSearchParams]);

  // Bei Erfolg verschwindet der Knopf, den der Fokus trug.
  function handleRetryLoad() {
    return reloadKeepingFocus(loadEvents, () => newEventButtonRef.current);
  }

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

  // D-24: Ob der Termin noch da ist, entscheidet der frisch geladene Bestand, nicht der
  // Fehlertext des Backends.
  async function reportIfGone(id: number): Promise<boolean> {
    const list = await loadEvents();
    if (!list || list.some((e) => e.id === id)) return false;
    setCancelDialogEvent(null);
    toast.error(EVENT_GONE_RELOADED);
    return true;
  }

  async function handleStatusChange(id: number, status: EventStatus) {
    // D-24: Gilt für jeden Status, auch für „Abgesagt“.
    const event = visibleEvents.find((e) => e.id === id);
    if (!event) {
      const list = await loadEvents();
      toast.error(list ? EVENT_GONE_RELOADED : EVENT_GONE);
      return;
    }
    // [EVT-06 / D-05] „Abgesagt“ ist final und kann Mails auslösen: der Status
    // wird NICHT hier gesetzt, sondern erst durch eine Schaltfläche im einen
    // Absage-Dialog (CancelDialog). Hier wird nur der Dialog geöffnet.
    if (status === 'CANCELLED') {
      setCancelDialogEvent(event);
      return;
    }
    try {
      await api.updateEventStatus(id, status);
    } catch (err) {
      if (!(await reportIfGone(id))) showApiError(err, 'Status konnte nicht geändert werden');
      return;
    }
    await loadEvents();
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
  // the badge path in handleStatusChange.
  function handleRequestCancel(event: BandEvent) {
    setPopupEvent(null);
    setPopupAnchor(null);
    setCancelDialogEvent(event);
  }

  // D-42: „Erneut senden“ hält fest, was beim ersten Versand galt. Bis zum Klick kann die Seite
  // weg oder ein Dialog offen sein, beides steht deshalb in Refs.
  const mountedRef = useRef(false);
  const dialogOpenRef = useRef(false);
  useLayoutEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);
  useLayoutEffect(() => {
    dialogOpenRef.current =
      modalOpen || sendDialogEvent !== null || cancelDialogEvent !== null || batchDialogOpen;
  });

  function reportStaleWithAction(eventId: number) {
    toast.warning(STALE_TEXT, {
      duration: Infinity,
      action: { label: 'Sendedialog öffnen', onClick: () => void handleStaleResend(eventId) },
    });
  }

  /** `true`: Jetzt darf kein Dialog aufgehen, gemeldet ist es dann schon. */
  function staleBlocked(eventId: number): boolean {
    if (!mountedRef.current) {
      toast.warning(STALE_OPEN_AGAIN_TEXT, { duration: Infinity });
      return true;
    }
    if (dialogOpenRef.current) {
      reportStaleWithAction(eventId);
      return true;
    }
    return false;
  }

  async function handleStaleResend(eventId: number) {
    if (staleBlocked(eventId)) return;
    const list = await loadEvents();
    // Während des Ladens kann etwas aufgegangen oder die Seite verlassen worden sein.
    if (staleBlocked(eventId)) return;
    const row = list?.find((e) => e.id === eventId && !isHiddenNow(e));
    if (row) handleRequestSend(row);
    else if (list) toast.error(EVENT_GONE_RELOADED);
    else reportStaleWithAction(eventId);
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
      allDay: icloudEvent.allDay === 1,
      icloudEventId: icloudEvent.id,
      source: toIcloudSource(icloudEvent),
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
    // D-22: Ein gezeigter Bestand bleibt bei Fehlern stehen, dann genügt der Toast. Ein
    // leerer zeigt den Ladefehler, bis „Rückgängig“ wieder etwas zum Zeigen bringt.
    loadFailed: loadFailed && visibleEvents.length === 0,
    hasLoaded,
    hasEvents: visibleEvents.length > 0,
    resetFilters,
    handleRetryLoad,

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

    popupEvent: popupEvent && !isEventHidden(popupEvent) ? popupEvent : null,
    popupAnchor,

    cancelDialogEvent,
    setCancelDialogEvent,

    sendDialogEvent,

    refreshCounter,

    importTabRefreshRef,
    newEventButtonRef,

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
    handleStaleResend,
    handleRequestCancel,
    handleStatusChange,
    reportIfGone,
    toggleStatus,
    toggleType,

    handleForwardSingle,
    handleForwardBatch,
    handleImportTabRefresh,
  };
}
