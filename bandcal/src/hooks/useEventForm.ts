import { useState, useEffect, useLayoutEffect, useRef, useCallback } from 'react';
import { format, addDays } from 'date-fns';
import {
  api,
  type BandEvent,
  type EventType,
  type EventStatus,
  type EventSendStatus,
  type ConflictInfo,
  type ICloudSource,
  EVENT_TYPE_COLORS,
} from '@/lib/api';
import { useConflicts } from '@/hooks/useConflicts';
import { useModalForm } from '@/hooks/useModalForm';
import { toast } from 'sonner';
import { showApiError } from '@/lib/errors';
import { sendErrorText } from '@/lib/sendErrors';
import { scheduleEventDelete } from '@/lib/pendingDeletes';
import { parseLocalISO, parseTimeFromISO, buildLocalISO } from '@/lib/dates';

const SOURCE_GONE_TEXT = 'Den iCloud-Termin gibt es nicht mehr. Es wurde nichts angelegt.';

/** Pre-fill data from an iCloud event for the forward flow */
export interface EventPrefill {
  title: string;
  startAt: string;
  endAt: string;
  location: string;
  description: string;
  /** D-30: ganztägige iCloud-Termine bleiben es; ihr Ende ist schon inklusiv (23:59:59). */
  allDay: boolean;
  icloudEventId: number;
  /** D-25: der Quellstand beim Öffnen, unbearbeitet. */
  source: ICloudSource;
}

/** Welcher Knopf gespeichert hat; „Meinen behalten“ wiederholt genau ihn. */
type SaveIntent = 'save' | 'send';

/** Der gespeicherte Termin ist nicht mehr der, den der Dialog kennt (D-14). */
export interface SaveConflict {
  sequence: number;
  status: EventStatus;
  intent: SaveIntent;
}

/** Die iCloud-Quelle ist nicht mehr die gesehene, es wurde nichts angelegt (D-26). */
export interface SourceConflict {
  /** Der Stand, gegen den gerade angelegt werden sollte. */
  seen: ICloudSource;
  current: ICloudSource;
}

export interface UseEventFormParams {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  event?: BandEvent | null;
  eventMemberIds?: number[];
  onSaved: () => void;
  initialDate?: Date;
  prefill?: EventPrefill | null;
}

export interface UseEventFormReturn {
  // Derived
  isEdit: boolean;
  accentColor: string;

  // Form state
  eventType: EventType | null;
  setEventType: (t: EventType | null) => void;
  title: string;
  setTitle: (v: string) => void;
  startDate: Date | null;
  setStartDate: (d: Date | null) => void;
  startTime: string;
  setStartTime: (t: string) => void;
  endDate: Date | null;
  setEndDate: (d: Date | null) => void;
  endTime: string;
  setEndTime: (t: string) => void;
  location: string;
  setLocation: (v: string) => void;
  description: string;
  setDescription: (v: string) => void;
  managerNotes: string;
  setManagerNotes: (v: string) => void;
  recipientIds: number[];
  setRecipientIds: (ids: number[]) => void;
  originalRecipientIds: number[];
  /** false = Teilnehmerkreis unbekannt (Laden fehlgeschlagen/ausstehend), nicht „leer“. */
  recipientsLoaded: boolean;

  // Ungespeicherte Änderungen (D-11, D-12)
  isDirty: boolean;
  /** Alle speicherbaren Felder als Zeichenkette, Gegenstück zu `markPristine`. */
  currentSnapshot: () => string;
  /** Macht den übergebenen (ohne Argument: den aktuellen) Stand zum Vergleichsstand. */
  markPristine: (snapshot?: string) => void;

  // All-day toggle
  allDay: boolean;
  setAllDay: (v: boolean) => void;

  // Validation
  titleError: string | null;
  setTitleError: (e: string | null) => void;

  // Save flow (from useModalForm)
  saving: boolean;
  saveError: string | null;
  setSaveError: (e: string | null) => void;

  // Dialog states
  deleteConfirmOpen: boolean;
  setDeleteConfirmOpen: (v: boolean) => void;
  isDeleting: boolean;
  sendDialogOpen: boolean;
  setSendDialogOpen: (v: boolean) => void;
  cancelDialogOpen: boolean;
  setCancelDialogOpen: (v: boolean) => void;
  sendStatus: EventSendStatus | null;
  /**
   * `sendStatus`, sofern die letzte Abfrage geantwortet hat, sonst null = unbekannt. Für
   * den Absage-Dialog; `sendStatus` selbst beschriftet nur den Sendeknopf.
   */
  knownSendStatus: EventSendStatus | null;
  /**
   * Drives the delete-confirmation dialog wording. True means the dialog shows
   * the "absagen und löschen" variant. Fail-safe: when the open-effect status
   * fetch has not yet resolved (or failed), this is `true` so the dialog never
   * tells the user "Löschen" while a CANCEL is actually about to fire.
   * Always `false` for a cancelled event: `handleDelete` never cancels it again.
   */
  deleteIsCancelAndDelete: boolean;
  /**
   * Warum sich ein abgesagter Termin nicht löschen lässt: `invited` = er hat jemanden
   * erreicht, `unknown` = der Versandstand fehlt. null = keine Sperre.
   */
  cancelledDeleteBlock: 'invited' | 'unknown' | null;

  // Conflicts
  conflicts: ConflictInfo[];

  /** Offene Wahl nach einem Speichern, das nichts geschrieben hat. */
  conflict: SaveConflict | null;
  /** Der neue Stand wird gerade gelesen. */
  loadingFresh: boolean;
  dismissConflict: () => void;
  /** Ersetzt Formular und Ausgangsstand durch die frische Zeile. */
  handleLoadFresh: () => Promise<void>;
  /** Speichert die Eingaben über den Stand aus dem Konflikt, wie zuvor gewählt. */
  handleKeepMine: () => Promise<void>;

  /** Offene Wahl nach einem Weiterleiten, dessen iCloud-Quelle sich geändert hat. */
  sourceConflict: SourceConflict | null;
  dismissSourceConflict: () => void;
  /** Übernimmt die Felder der neuen Quelle, ohne zu speichern. */
  handleLoadSource: () => void;
  /** Legt mit den Eingaben an; die neue Quelle ist jetzt der Vergleichsstand (D-27). */
  handleKeepOverSource: () => Promise<void>;

  // Actions
  handleSave: () => Promise<void>;
  /** Speichert und öffnet dann den Sendedialog mit dem gespeicherten Stand (D-13). */
  handleSaveAndSend: () => Promise<void>;
  /** Öffnet den Sendedialog ohne zu speichern. */
  handleOpenSend: () => Promise<void>;
  /** Nach einem Versand aus dem Sendedialog. */
  handleSent: () => void;
  handleDelete: () => Promise<void>;

  // Enabled event types from settings
  enabledTypes: string[];

  /** Die Prop, nach „Speichern und senden“ der neu gelesene Termin. */
  event: BandEvent | null | undefined;
  // Props pass-through for JSX
  prefill: EventPrefill | null | undefined;
  onSaved: () => void;
  onOpenChange: (open: boolean) => void;
}

export const CANCELLED_DELETE_TEXT =
  'Abgesagte Termine bleiben als Nachweis erhalten und können nicht gelöscht werden';
/** Anfang der Ablehnung von `delete_event` für einen Termin, der jemanden erreicht hat. */
const ALREADY_SENT_PREFIX = 'Termin wurde bereits versendet';
const GONE_TEXT =
  'Der Termin wurde inzwischen gelöscht. Deine Eingaben sind noch da, sie lassen sich hier aber nicht mehr speichern.';
const TYPED_MEANWHILE_TEXT =
  'Termin gespeichert. Du hast inzwischen weitergeschrieben, bitte noch einmal „Speichern und senden“ wählen.';

function getDefaultDate(): Date {
  return addDays(new Date(), 1);
}

/** Die speicherbaren Felder ohne Teilnehmer. */
interface FormFields {
  eventType: EventType | null;
  title: string;
  startDate: Date | null;
  startTime: string;
  endDate: Date | null;
  endTime: string;
  location: string;
  description: string;
  managerNotes: string;
  allDay: boolean;
}

/** `recipients === null`: Teilnehmer noch unbekannt, sie werden nicht verglichen. */
interface Baseline {
  fields: string;
  recipients: string | null;
}

function fieldsKey(f: FormFields): string {
  const day = (d: Date | null) => (d ? format(d, 'yyyy-MM-dd') : null);
  return JSON.stringify([
    f.eventType,
    f.title,
    day(f.startDate),
    f.startTime,
    day(f.endDate),
    f.endTime,
    f.location,
    f.description,
    f.managerNotes,
    f.allDay,
  ]);
}

function recipientsKey(ids: number[]): string {
  return JSON.stringify([...ids].sort((a, b) => a - b));
}

/** D-38: Erfolgsmeldung nach dem Speichern, mit Hinweis auf übersprungene Teilnehmer. */
function toastSaved(skippedCount: number) {
  if (skippedCount === 0) {
    toast.success('Termin gespeichert');
    return;
  }
  const verb = skippedCount === 1 ? 'wurde' : 'wurden';
  toast.warning('Termin gespeichert', {
    description: `${skippedCount} Teilnehmer gibt es nicht mehr und ${verb} nicht übernommen.`,
    duration: Infinity,
  });
}

/** [FE-BUG-04 / W2] parseTimeFromISO wirft bei korruptem Wert — Form-Init darf daran nicht crashen. */
function timeOrDefault(iso: string, fallback: string, source: string): string {
  try {
    return parseTimeFromISO(iso);
  } catch (err) {
    console.warn(`[useEventForm] parseTimeFromISO(${source}) failed, using default`, err);
    return fallback;
  }
}

/** Die Vorbelegung aus iCloud als Formular, beim Öffnen und bei „Neuen Stand laden“. */
function prefillFields(prefill: EventPrefill): FormFields {
  return {
    eventType: null,
    title: prefill.title,
    startDate: parseLocalISO(prefill.startAt),
    startTime: timeOrDefault(prefill.startAt, '19:00', 'prefill.startAt'),
    endDate: parseLocalISO(prefill.endAt),
    endTime: timeOrDefault(prefill.endAt, '22:00', 'prefill.endAt'),
    location: prefill.location,
    description: prefill.description,
    managerNotes: '',
    allDay: prefill.allDay,
  };
}

function eventFields(event: BandEvent): FormFields {
  return {
    eventType: event.event_type,
    title: event.title,
    startDate: parseLocalISO(event.start_at),
    startTime: timeOrDefault(event.start_at, '19:00', 'event.start_at'),
    endDate: parseLocalISO(event.end_at),
    endTime: timeOrDefault(event.end_at, '22:00', 'event.end_at'),
    location: event.location ?? '',
    description: event.description ?? '',
    managerNotes: event.manager_notes ?? '',
    allDay: event.all_day === 1,
  };
}

/** Liest den Termin neu; null, wenn das scheitert oder er fehlt. */
async function readEvent(event: BandEvent): Promise<BandEvent | null> {
  try {
    const rows = await api.listEvents();
    return rows.find((r) => r.id === event.id && r.uid === event.uid) ?? null;
  } catch (err) {
    console.warn('[useEventForm] listEvents failed', err);
    return null;
  }
}

/**
 * Weiche zwischen hartem Löschen und "Absagen und löschen" (D-19). `has_sent_request` heißt:
 * Eine Einladung hat jemanden erreicht oder möglicherweise erreicht, auch ein inzwischen
 * ausgetragenes Mitglied (D-22). Dann lehnt das Backend das harte Löschen ab. `last_sent_at`
 * zählt nicht: Es ist der letzte Versuch an ein aktuelles Mitglied, auch ein gescheiterter.
 */
function wasInvited(status: EventSendStatus | null | undefined): boolean {
  return !!status && status.has_sent_request;
}

export function useEventForm(params: UseEventFormParams): UseEventFormReturn {
  const { open, onOpenChange, event, eventMemberIds, onSaved, initialDate, prefill } = params;

  const isEdit = !!event;

  // Form fields
  const [eventType, setEventType] = useState<EventType | null>('Gig');
  const [title, setTitle] = useState('');
  const [startDate, setStartDate] = useState<Date | null>(null);
  const [startTime, setStartTime] = useState('19:00');
  const [endDate, setEndDate] = useState<Date | null>(null);
  const [endTime, setEndTime] = useState('21:00');
  const [location, setLocation] = useState('');
  const [description, setDescription] = useState('');
  const [managerNotes, setManagerNotes] = useState('');
  const [recipientIds, setRecipientIds] = useState<number[]>([]);
  const [originalRecipientIds, setOriginalRecipientIds] = useState<number[]>([]);
  const [allDay, setAllDay] = useState(true);

  const [titleError, setTitleError] = useState<string | null>(null);

  // Delete confirmation dialog
  const [deleteConfirmOpen, setDeleteConfirmOpen] = useState(false);
  const statusRequestRef = useRef(0);
  const [isDeleting, setIsDeleting] = useState(false);
  // Synchronous in-flight guard. setState is batched, so a rapid double-click
  // can let two handleDelete() calls both observe isDeleting === false.
  // The ref is read+written synchronously, so the second call returns early.
  const deletingRef = useRef(false);

  // Send / cancel dialogs (edit mode only)
  const [sendDialogOpen, setSendDialogOpen] = useState(false);
  const [cancelDialogOpen, setCancelDialogOpen] = useState(false);

  // Send status for button label (edit mode only)
  const [sendStatus, setSendStatus] = useState<EventSendStatus | null>(null);
  // True once the open-effect status fetch has resolved SUCCESSFULLY.
  // Stays false while the fetch is in flight AND on fetch failure, so that
  // "unknown" status reads fail-safe (possibly-sent) for dialog wording.
  const [sendStatusLoaded, setSendStatusLoaded] = useState(false);

  // [D-06c / AUD-008] True once the current event's participant list is
  // KNOWN — either passed in directly via eventMemberIds, or authoritatively
  // reloaded via api.getEventMembers(). Stays false while unresolved or on
  // reload failure, so handleSubmit can refuse to save with an unverified
  // (possibly empty) recipient list — "unknown" must never be treated as
  // "no recipients".
  const [recipientsLoaded, setRecipientsLoaded] = useState(false);

  // Weiterleiten: iCloud-Id und gesehener Quellstand gehören zusammen. Ref, weil „Meinen
  // behalten“ den Stand ändert und im selben Zug speichert.
  const forwardFromRef = useRef<EventPrefill | null>(null);

  // Enabled event types from settings
  const [enabledTypes, setEnabledTypes] = useState<string[]>(['gig']);

  // Nach „Speichern und senden“ neu gelesen, `row: null` = Neuladen gescheitert. Gilt nur,
  // solange die Prop dieselbe ist. Die Prop selbst bleibt der Auslöser des Öffnen-Effekts,
  // sonst baute er das Formular neu (G6).
  const [reloaded, setReloaded] = useState<{ source: BandEvent; row: BandEvent | null } | null>(
    null,
  );
  const reloadedHere = reloaded && reloaded.source === event ? reloaded : null;
  const currentEvent = reloadedHere?.row ?? event;
  // Neu bei jedem Öffnen, Schließen und Terminwechsel: ältere Antworten gehören nicht mehr her.
  const formRunRef = useRef<object>({});
  // `uid` des gerade offenen Termins, für Aufrufe aus einem früheren Render.
  const openUidRef = useRef<string | null>(null);

  // Worauf sich das nächste Speichern bezieht (D-14). Getrennt von `event` und nie aus
  // einer Nachladung nach dem Speichern: Die kann eine fremde Änderung enthalten (G6).
  const baseRef = useRef<{ sequence: number; status: EventStatus } | null>(null);
  const intentRef = useRef<SaveIntent>('save');
  const [conflict, setConflict] = useState<SaveConflict | null>(null);
  if (!open && conflict) setConflict(null);
  const [sourceConflict, setSourceConflict] = useState<SourceConflict | null>(null);
  if (!open && sourceConflict) setSourceConflict(null);
  // „Einladung senden“ liest nach gescheitertem Neuladen erst nach; solange ist gesperrt.
  const [openingSend, setOpeningSend] = useState(false);
  const openingSendRef = useRef(false);
  const [loadingFresh, setLoadingFresh] = useState(false);
  const loadingFreshRef = useRef(false);

  const [baseline, setBaseline] = useState<Baseline | null>(null);
  // Neu/Weiterleiten: true, solange listMembers offen ist. Speichern legte sonst einen
  // Termin ohne Teilnehmer an.
  const membersPendingRef = useRef(false);
  // D-38: vom Backend übersprungene Teilnehmer des laufenden Speicherns.
  const skippedRef = useRef<number[]>([]);

  const currentFields = fieldsKey({
    eventType,
    title,
    startDate,
    startTime,
    endDate,
    endTime,
    location,
    description,
    managerNotes,
    allDay,
  });
  const currentRecipients = recipientsKey(recipientIds);
  const isDirty =
    open &&
    baseline !== null &&
    (currentFields !== baseline.fields ||
      (baseline.recipients !== null && currentRecipients !== baseline.recipients));

  function currentSnapshot(): string {
    return JSON.stringify({ fields: currentFields, recipients: currentRecipients });
  }

  function markPristine(snapshot: string = currentSnapshot()) {
    setBaseline(JSON.parse(snapshot) as Baseline);
  }

  // Der Stand des letzten Renders, für Vergleiche nach einem `await`.
  const snapshotRef = useRef('');
  useLayoutEffect(() => {
    snapshotRef.current = currentSnapshot();
  });

  // Save flow via useModalForm
  const { saving, saveError, setSaveError, handleSubmit, submitWith } = useModalForm({
    onSubmit: async () => {
      // Vor dem ersten `await` festgehalten.
      const intent = intentRef.current;
      const run = formRunRef.current;
      skippedRef.current = [];
      if (!isEdit && membersPendingRef.current) {
        throw new Error('Teilnehmer werden noch geladen, bitte gleich noch einmal speichern');
      }
      // Validation
      if (!eventType) {
        throw new Error('Bitte einen Termin-Typ auswählen');
      }
      if (!title.trim()) {
        setTitleError('Pflichtfeld');
        throw new Error('Pflichtfeld');
      }
      if (!startDate || !endDate) {
        throw new Error('Start- und Enddatum sind erforderlich');
      }

      let startAt: string;
      let endAt: string;

      if (allDay) {
        // All-day: start at midnight, end at 23:59:59 (inclusive day)
        startAt = format(startDate, 'yyyy-MM-dd') + 'T00:00:00.000Z';
        endAt = format(endDate, 'yyyy-MM-dd') + 'T23:59:59.000Z';
      } else {
        startAt = buildLocalISO(startDate, startTime);
        endAt = buildLocalISO(endDate, endTime);
      }

      // All-day: block end date strictly before start date (same-day is valid)
      if (allDay && endDate < startDate) {
        throw new Error('Enddatum muss nach dem Startdatum liegen');
      }
      if (!allDay) {
        // [D-15/D-37] Beim Bearbeiten zählt der gespeicherte Termin: hat er keine Dauer,
        // darf er ohne Dauer bleiben, auch verschoben.
        const zeroDurationAllowed = currentEvent
          ? currentEvent.start_at === currentEvent.end_at
          : forwardFromRef.current !== null;
        if (zeroDurationAllowed) {
          // [D-13] iCloud-Forward: Termine ohne Dauer sind erlaubt, abgelehnt wird nur
          // end < start (Parität zu Batch-Forward und Backend validate_event_input).
          if (endAt < startAt) {
            throw new Error('Ende darf nicht vor dem Beginn liegen');
          }
        } else if (endAt <= startAt) {
          // Eigener Termin: Ende muss strikt nach dem Beginn liegen
          throw new Error('Enddatum muss nach dem Startdatum liegen');
        }
      }

      if (currentEvent) {
        // [D-06c / AUD-008] Der Teilnehmerkreis ist unbekannt (weder direkt
        // uebergeben noch autoritativ nachgeladen) -- Speichern wuerde
        // event_members mit einer unverifizierten (moeglicherweise leeren)
        // Liste ueberschreiben. Blockiert, BEVOR api.updateEvent aufgerufen
        // wird; ein seltener Doppel-Fehlschlag (Batch + Einzel-Reload) ist
        // die Alternative zum stillen Datenverlust und strikt vorzuziehen.
        if (!recipientsLoaded) {
          throw new Error(
            'Teilnehmer konnten nicht geladen werden — bitte Dialog schließen und erneut öffnen',
          );
        }
        // H-12: CANCELLED is final — never push edits to a cancelled event.
        // The Save button is disabled for CANCELLED events; this is the guard
        // behind it (defense in depth, also guards programmatic/race paths).
        if (currentEvent.status === 'CANCELLED') {
          throw new Error('Abgesagte Termine können nicht mehr bearbeitet werden');
        }
        const base = baseRef.current ?? currentEvent;
        const outcome = await api.updateEvent(
          currentEvent.id,
          title.trim(),
          startAt,
          endAt,
          location.trim() || null,
          description.trim() || null,
          managerNotes.trim() || null,
          allDay,
          eventType,
          base.status,
          recipientIds,
          base.sequence,
        );
        if (outcome.kind === 'saved') skippedRef.current = outcome.skippedMemberIds;
        // Inzwischen ist ein anderes Formular offen: Ausgangsstand, Wahl und Fehlertext sind
        // seine. `saved` läuft trotzdem in den Erfolg, beim einfachen „Speichern“ schließt
        // der den Dialog samt dem neuen Formular.
        if (run !== formRunRef.current) {
          if (outcome.kind === 'saved') return;
          toast.warning('Nicht gespeichert: Der Termin wurde inzwischen geändert oder gelöscht.');
          return false;
        }
        if (outcome.kind === 'conflict') {
          setConflict({ sequence: outcome.sequence, status: outcome.status, intent });
          return false;
        }
        if (outcome.kind === 'gone') {
          setSaveError(GONE_TEXT);
          onSaved();
          return false;
        }
        baseRef.current = { sequence: outcome.sequence, status: base.status };
      } else if (forwardFromRef.current !== null) {
        const { icloudEventId, source } = forwardFromRef.current;
        // [D-23] Weiterleiten: Anlegen und Verknuepfen in einer Transaktion,
        // der Status (Option) kommt aus dem Backend.
        const outcome = await api.createEventFromIcloud(
          icloudEventId,
          title.trim(),
          startAt,
          endAt,
          location.trim() || null,
          description.trim() || null,
          managerNotes.trim() || null,
          allDay,
          eventType,
          recipientIds,
          source,
        );
        if (outcome.kind === 'created') skippedRef.current = outcome.skippedMemberIds;
        // Wie beim Speichern oben: der Fehlertext gehört nicht in ein inzwischen anderes Formular.
        if (run !== formRunRef.current) {
          if (outcome.kind === 'created') return;
          toast.warning(
            'Nicht gespeichert: Der iCloud-Termin wurde inzwischen geändert oder gelöscht.',
          );
          return false;
        }
        if (outcome.kind === 'sourceChanged') {
          setSourceConflict({ seen: source, current: outcome.current });
          return false;
        }
        if (outcome.kind === 'sourceGone') {
          setSaveError(SOURCE_GONE_TEXT);
          onSaved();
          return false;
        }
      } else {
        const created = await api.createEvent(
          title.trim(),
          startAt,
          endAt,
          location.trim() || null,
          description.trim() || null,
          managerNotes.trim() || null,
          allDay,
          eventType,
          'TENTATIVE' as EventStatus,
          recipientIds,
        );
        skippedRef.current = created.skippedMemberIds;
      }
    },
    onSuccess: () => {
      toastSaved(skippedRef.current.length);
      onSaved();
      onOpenChange(false);
    },
    errorContext: 'Termin konnte nicht gespeichert werden',
  });

  // [EVT-03] eventMemberIds is read via ref inside the open effect instead of
  // being a dependency: the parent derives it from memberMap[event.id], which
  // gets a new array identity on every background reload. As a dependency it
  // re-ran initForm and wiped what the user was typing. Declared BEFORE the
  // open effect so the ref is current when initForm runs.
  const eventMemberIdsRef = useRef(eventMemberIds);
  useEffect(() => {
    eventMemberIdsRef.current = eventMemberIds;
  });

  // Setzt die Felder und baut daraus den Vergleichsstand, nicht aus dem State: sonst
  // zählte während des Ladens Getipptes als Ausgangsstand (D-12).
  const applyFields = useCallback((f: FormFields, knownRecipients: number[] | null) => {
    setEventType(f.eventType);
    setTitle(f.title);
    setStartDate(f.startDate);
    setStartTime(f.startTime);
    setEndDate(f.endDate);
    setEndTime(f.endTime);
    setLocation(f.location);
    setDescription(f.description);
    setManagerNotes(f.managerNotes);
    setAllDay(f.allDay);
    setBaseline({
      fields: fieldsKey(f),
      recipients: knownRecipients && recipientsKey(knownRecipients),
    });
  }, []);

  const applyRecipients = useCallback((ids: number[]) => {
    setRecipientIds(ids);
    setOriginalRecipientIds(ids);
    setRecipientsLoaded(true);
  }, []);

  // Ein gespeicherter Termin ins Formular, beim Öffnen und bei „Neuen Stand laden“.
  // `knownIds === undefined`: Teilnehmer noch unbekannt, sie bleiben unberührt.
  const applyEvent = useCallback(
    (row: BandEvent, knownIds: number[] | undefined) => {
      baseRef.current = { sequence: row.sequence, status: row.status };
      applyFields(eventFields(row), knownIds ?? null);
      if (knownIds !== undefined) applyRecipients(knownIds);
    },
    [applyFields, applyRecipients],
  );

  // Reset form on open/close
  useEffect(() => {
    formRunRef.current = {};
    openUidRef.current = open ? (event?.uid ?? null) : null;
    if (!open) return;
    const currentEventMemberIds = eventMemberIdsRef.current;

    let ignore = false;

    // Fetch enabled event types from settings
    api
      .getSettings()
      .then((s) => {
        if (!ignore) {
          setEnabledTypes(s.enabled_event_types.split(',').filter(Boolean));
        }
      })
      .catch(() => {
        /* non-critical — show all types as fallback */
      });

    function applyRecipientsBaseline(ids: number[]) {
      setBaseline((b) => b && { ...b, recipients: recipientsKey(ids) });
    }

    async function initForm() {
      setReloaded(null);
      setConflict(null);
      setSourceConflict(null);
      if (event) {
        // [D-06c] Zuruecksetzen VOR dem Aufloesen -- ein stales true von einem
        // vorherigen Event darf nicht ueber ein Wieder-Oeffnen hinweg bestehen
        // bleiben (sonst koennte ein neues Event mit unbekanntem Teilnehmerkreis
        // faelschlich als "geladen" gelten).
        setRecipientsLoaded(false);
        forwardFromRef.current = null;
        // Edit mode: populate from event (unchanged — preserves original selection)
        applyEvent(event, currentEventMemberIds);
        // [D-06c / AUD-008] "Unbekannt" (eventMemberIds === undefined, z.B.
        // nach einem Batch-Load-Fehler in useEventsPage) darf niemals mit
        // "leer" verwechselt werden. Ist der Teilnehmerkreis direkt bekannt,
        // wird er uebernommen; ist er unbekannt, wird er HIER autoritativ
        // per Einzel-Call nachgeladen. Schlaegt auch das fehl, bleibt
        // recipientsLoaded=false — handleSubmit blockiert dann das Speichern.
        if (currentEventMemberIds === undefined) {
          try {
            const fetched = await api.getEventMembers(event.id);
            if (!ignore) {
              applyRecipients(fetched);
              applyRecipientsBaseline(fetched);
            }
          } catch (err) {
            if (!ignore) {
              console.warn('[useEventForm] getEventMembers failed', err);
              setRecipientIds([]);
              setOriginalRecipientIds([]);
              applyRecipientsBaseline([]);
              // Intentionally do NOT set recipientsLoaded(true): unknown must
              // remain fail-safe and block handleSubmit (D-06c).
            }
          }
        }
      } else {
        // Create or prefill mode: erst die Felder, danach nur die Teilnehmer nachtragen,
        // damit währenddessen Getipptes stehen bleibt.
        if (prefill) {
          // iCloud forward mode: pre-fill from iCloud event data
          applyFields(prefillFields(prefill), null);
        } else {
          // Create mode: use initialDate (from calendar click) or tomorrow default
          const baseDate = initialDate ?? getDefaultDate();
          const defaultTime = initialDate ? format(initialDate, 'HH:mm') : '19:00';
          const endBaseDate = new Date(baseDate);
          endBaseDate.setHours(endBaseDate.getHours() + 2);
          const defaultEndTime = initialDate ? format(endBaseDate, 'HH:mm') : '21:00';
          applyFields(
            {
              eventType: 'Gig',
              title: '',
              startDate: baseDate,
              startTime: defaultTime,
              endDate: baseDate,
              endTime: defaultEndTime,
              location: '',
              description: '',
              managerNotes: '',
              allDay: true,
            },
            null,
          );
        }
        forwardFromRef.current = prefill ?? null;
        setRecipientIds([]);
        setOriginalRecipientIds([]);

        // Fetch all active members for default selection
        membersPendingRef.current = true;
        let allActiveIds: number[] = [];
        try {
          const members = await api.listMembers();
          allActiveIds = members.filter((m) => m.active !== 0).map((m) => m.id);
        } catch {
          // Non-critical — user can still manually select members
        }

        if (ignore) return;
        membersPendingRef.current = false;
        // Eine während des Ladens getroffene Auswahl bleibt und zählt als Änderung.
        setRecipientIds((ids) => (ids.length > 0 ? ids : allActiveIds));
        applyRecipientsBaseline(allActiveIds);
      }

      // Eine überholte Antwort darf den inzwischen geöffneten Termin nicht anfassen.
      if (ignore) return;

      setTitleError(null);
      setSaveError(null);
      setSendStatus(null);
      setSendStatusLoaded(false);
      statusRequestRef.current++; // laufende Abfrage eines anderen Termins verwerfen

      // Load send status in edit mode to determine button label + dialog wording.
      // On failure we deliberately leave sendStatusLoaded=false so "unknown"
      // stays fail-safe (treated as possibly-sent) downstream — and we surface
      // the error via console.warn rather than swallowing it silently.
      if (event) {
        api
          .getEventSendStatus(event.id)
          .then((s) => {
            if (!ignore) {
              setSendStatus(s);
              setSendStatusLoaded(true);
            }
          })
          .catch((err) => {
            if (!ignore) {
              console.warn('[useEventForm] getEventSendStatus failed', err);
              // Intentionally do NOT set sendStatusLoaded(true): unknown must
              // remain fail-safe (possibly-sent) for dialog wording.
            }
          });
      }
    }

    void initForm();

    return () => {
      ignore = true;
    };
  }, [open, event, initialDate, prefill, setSaveError, applyFields, applyRecipients, applyEvent]);

  // Während des Löschens speichert und sendet nichts: Der Dialog könnte schließen, und das Ende
  // des Löschens träfe den inzwischen geöffneten Termin.
  async function handleSave(): Promise<void> {
    if (deletingRef.current || openingSendRef.current) return;
    intentRef.current = 'save';
    await handleSubmit();
  }

  async function handleSaveAndSend(): Promise<void> {
    if (!event || deletingRef.current || openingSendRef.current) return;
    intentRef.current = 'send';
    // Festgehalten beim Absenden: Die Felder bleiben offen, später Getipptes ist ungespeichert.
    const saved = currentSnapshot();
    const savedRecipients = recipientIds;
    const run = formRunRef.current;
    await submitWith({
      onSuccess: async () => {
        const skipped = skippedRef.current;
        toastSaved(skipped.length);
        const row = await readEvent(event);
        let status: EventSendStatus | null = null;
        try {
          status = await api.getEventSendStatus(event.id);
        } catch (err) {
          console.warn('[useEventForm] getEventSendStatus failed', err);
        }
        // Inzwischen ist ein anderes Formular offen, das bleibt unberührt.
        if (run !== formRunRef.current) {
          onSaved();
          return;
        }
        setReloaded({ source: event, row });
        // Erst vergleichen, dann bereinigen: Das Entfernen gelöschter Teilnehmer ist kein
        // Weitertippen.
        const typedMeanwhile = snapshotRef.current !== saved;
        const isKept = (id: number) => !skipped.includes(id);
        const keptRecipients = savedRecipients.filter(isKept);
        if (skipped.length > 0) setRecipientIds((ids) => ids.filter(isKept));
        setOriginalRecipientIds(keptRecipients);
        // Ohne Antwort bleibt der bekannte Stand, sonst hieße ein schon versendeter Termin
        // wieder „Einladung senden“. Für das Löschen gilt er dann als unbekannt.
        if (status) setSendStatus(status);
        setSendStatusLoaded(status !== null);
        const baselineSaved = JSON.parse(saved) as Baseline;
        markPristine(
          JSON.stringify({ ...baselineSaved, recipients: recipientsKey(keptRecipients) }),
        );
        onSaved();
        if (!row) {
          toast.warning('Gespeichert. Der Sendedialog konnte nicht geöffnet werden.');
        } else if (typedMeanwhile) {
          toast.warning(TYPED_MEANWHILE_TEXT);
        } else {
          setSendDialogOpen(true);
        }
      },
    });
  }

  async function handleOpenSend(): Promise<void> {
    if (saving || deletingRef.current || openingSendRef.current) return;
    // Fehlt nach dem Speichern noch der neue Stand, wird er erst geholt: Der Sendedialog
    // zeigt nie Älteres als das zuletzt Gespeicherte.
    if (event && reloadedHere && !reloadedHere.row) {
      const run = formRunRef.current;
      const shown = currentSnapshot();
      openingSendRef.current = true;
      setOpeningSend(true);
      try {
        const row = await readEvent(event);
        if (run !== formRunRef.current) return;
        if (!row) {
          toast.warning('Der Sendedialog konnte nicht geöffnet werden.');
          return;
        }
        setReloaded({ source: event, row });
        if (snapshotRef.current !== shown) {
          toast.warning(TYPED_MEANWHILE_TEXT);
          return;
        }
      } finally {
        openingSendRef.current = false;
        setOpeningSend(false);
      }
    }
    setSendDialogOpen(true);
  }

  // Bis die Antwort da ist oder wenn sie ausbleibt, gilt „unbekannt“ = Absagen ankündigen.
  // Zählt nur für den offenen Termin, beim Aufruf und nach der Antwort: „Erneut senden“ in
  // einer stehenden Meldung ruft noch für den Termin, aus dem gesendet wurde.
  function refreshSendStatus(target: BandEvent) {
    if (openUidRef.current !== target.uid) return;
    const request = ++statusRequestRef.current;
    setSendStatusLoaded(false);
    api
      .getEventSendStatus(target.id)
      .then((s) => {
        if (request !== statusRequestRef.current || openUidRef.current !== target.uid) return;
        setSendStatus(s);
        setSendStatusLoaded(true);
      })
      .catch((err) => {
        console.warn('[useEventForm] getEventSendStatus failed', err);
      });
  }

  function handleSent() {
    if (event && openUidRef.current === event.uid) {
      setSendDialogOpen(false);
      refreshSendStatus(event);
    }
    onSaved();
  }

  async function handleLoadFresh(): Promise<void> {
    if (!event || loadingFreshRef.current) return;
    const run = formRunRef.current;
    loadingFreshRef.current = true;
    setLoadingFresh(true);
    try {
      const rows = await api.listEvents();
      if (run !== formRunRef.current) return;
      const row = rows.find((r) => r.id === event.id && r.uid === event.uid);
      if (!row) {
        setConflict(null);
        setSaveError(GONE_TEXT);
        onSaved();
        return;
      }
      // Erst nach der Zeile gelesen: Kommt ein Sync dazwischen, ist die Sequenz eher zu alt
      // und das Speichern fragt erneut, statt alte Teilnehmer still durchzusetzen.
      const ids = await api.getEventMembers(row.id);
      if (run !== formRunRef.current) return;
      setReloaded({ source: event, row });
      applyEvent(row, ids);
      setTitleError(null);
      setSaveError(null);
      setConflict(null);
      refreshSendStatus(row);
      onSaved();
    } catch (err) {
      showApiError(err, 'Neuer Stand konnte nicht geladen werden');
    } finally {
      loadingFreshRef.current = false;
      setLoadingFresh(false);
    }
  }

  async function handleKeepMine(): Promise<void> {
    if (!conflict || conflict.status === 'CANCELLED' || loadingFreshRef.current) return;
    // Vor dem Schließen der Rückfrage, sonst verschwände sie, ohne zu speichern.
    if (deletingRef.current) return;
    baseRef.current = { sequence: conflict.sequence, status: conflict.status };
    setConflict(null);
    await (conflict.intent === 'send' ? handleSaveAndSend() : handleSave());
  }

  function handleLoadSource(): void {
    const from = forwardFromRef.current;
    if (!sourceConflict || !from || saving) return;
    const { current } = sourceConflict;
    const loaded: EventPrefill = {
      ...from,
      title: current.title,
      startAt: current.startAt,
      endAt: current.endAt,
      location: current.location ?? '',
      description: current.description ?? '',
      allDay: current.allDay === 1,
      source: current,
    };
    forwardFromRef.current = loaded;
    const fields = prefillFields(loaded);
    // Nicht `applyFields`: Terminart und Notizen sind Eigenes und bleiben.
    setTitle(fields.title);
    setStartDate(fields.startDate);
    setStartTime(fields.startTime);
    setEndDate(fields.endDate);
    setEndTime(fields.endTime);
    setLocation(fields.location);
    setDescription(fields.description);
    setAllDay(fields.allDay);
    // Der geladene Stand ist der Ausgang, die eigenen Angaben zählen weiter als ungespeichert.
    setBaseline((b) => b && { ...b, fields: fieldsKey(fields) });
    setTitleError(null);
    setSourceConflict(null);
  }

  // Nur „Speichern“: Ohne angelegten Termin gibt es beim Weiterleiten keinen Sendeknopf.
  async function handleKeepOverSource(): Promise<void> {
    const from = forwardFromRef.current;
    if (!sourceConflict || !from || saving) return;
    forwardFromRef.current = { ...from, source: sourceConflict.current };
    setSourceConflict(null);
    await handleSave();
  }

  async function handleDelete(): Promise<void> {
    if (!currentEvent) return;
    // Synchronous in-flight guard: a rapid double-click on the destructive
    // Confirm button could otherwise fire handleDelete() twice and dispatch
    // two CANCEL mails in the cancel-and-delete path.
    if (deletingRef.current) return;
    deletingRef.current = true;
    setIsDeleting(true);
    // Bug post-19 (delete-event-no-cancel-mails): if a REQUEST mail has
    // ever been sent for this event, we must NOT hard-delete. Instead we
    // route through cancel_and_delete_event so the members receive a
    // METHOD:CANCEL mail and the iCloud-forwarded source gets cleanly
    // suppressed (no auto-import re-trigger).
    //
    // FE-H01 fix: the open-effect `sendStatus` state can be stale — it is
    // null while the fire-and-forget fetch is still in flight, and stays
    // null after a swallowed fetch error. Trusting it would let an already-
    // sent event be HARD-deleted with no CANCEL mail. So we re-fetch the
    // status AUTHORITATIVELY at delete time; the open-effect `sendStatus`
    // state is now only used for dialog labelling, not for this decision.
    //
    // Fail-safe: if the delete-time fetch throws, treat the event as
    // possibly-sent → cancel-and-delete. Unknown status must never collapse
    // to a silent hard delete.
    //
    // D-21/D-22: Ein abgesagter Termin geht nie in cancel_and_delete_event, das Backend
    // lehnt das ab. Bei unbekanntem Stand entscheidet dort die Sperre in delete_event.
    const cancelled = currentEvent.status === 'CANCELLED';
    let fresh: EventSendStatus | null = null; // null: Abfrage gescheitert
    try {
      fresh = await api.getEventSendStatus(currentEvent.id);
    } catch (err) {
      console.warn('[useEventForm] getEventSendStatus failed at delete time', err);
    }
    const viaCancel = !cancelled && (fresh === null || wasInvited(fresh));
    try {
      if (cancelled && wasInvited(fresh)) {
        if (openUidRef.current === currentEvent.uid) {
          setSendStatus(fresh);
          setSendStatusLoaded(true);
        }
        setSaveError(CANCELLED_DELETE_TEXT);
        return;
      }
      if (viaCancel) {
        const { failed, errors } = await api.cancelAndDeleteEvent(currentEvent.id);
        if (failed > 0) {
          // D-23: der Termin ist abgesagt, aber nicht alle wissen es. Der Toast ist global
          // und bleibt nach dem Schliessen des Dialogs stehen.
          const count = failed === 1 ? '1 Absage' : `${failed} Absagen`;
          toast.warning(`Termin abgesagt, aber ${count} fehlgeschlagen`, {
            description: `${sendErrorText(errors)}\nAm abgesagten Termin lässt sich die Absage über „Absage senden“ wiederholen.`,
            duration: Infinity,
          });
        }
      } else if (fresh === null || !(await scheduleEventDelete(currentEvent))) {
        // Sofort löschen, ohne „Rückgängig“: Backend beschäftigt (D-03), oder der Stand ist
        // unbekannt und eine Ablehnung käme sonst erst nach der Frist.
        await api.deleteEvent(currentEvent.id);
        toast.success('Termin gelöscht');
      }
      onSaved();
      onOpenChange(false);
    } catch (err) {
      // Der Rat des Backends („absagen und löschen“) ist für abgesagte Termine falsch.
      const reason =
        cancelled && typeof err === 'string' && err.startsWith(ALREADY_SENT_PREFIX)
          ? CANCELLED_DELETE_TEXT
          : err;
      setSaveError(
        typeof reason === 'string'
          ? reason
          : viaCancel
            ? 'Absage und Löschen fehlgeschlagen'
            : 'Löschen fehlgeschlagen',
      );
      showApiError(
        reason,
        viaCancel
          ? 'Termin konnte nicht abgesagt und gelöscht werden'
          : 'Termin konnte nicht gelöscht werden',
      );
    } finally {
      deletingRef.current = false;
      setIsDeleting(false);
      setDeleteConfirmOpen(false);
    }
  }

  // Live conflict check
  const conflictStartAt = startDate
    ? allDay
      ? format(startDate, 'yyyy-MM-dd') + 'T00:00:00.000Z'
      : buildLocalISO(startDate, startTime)
    : null;
  const conflictEndAt = endDate
    ? allDay
      ? format(endDate, 'yyyy-MM-dd') + 'T23:59:59.000Z'
      : buildLocalISO(endDate, endTime)
    : null;
  const conflicts: ConflictInfo[] = useConflicts(conflictStartAt, conflictEndAt, recipientIds);

  const accentColor = eventType ? EVENT_TYPE_COLORS[eventType] : 'hsl(var(--primary))';

  // Der Stand vom Öffnen des Fensters kann veraltet sein, etwa nach einer Einladung aus
  // demselben Fenster. Sonst hiesse es nur „Löschen“, obwohl handleDelete Absagen verschickt.
  // Abgesagte Termine fragen hier nicht neu: Ihre Rückfrage heißt immer „Löschen“, und
  // handleDelete liest den Stand selbst. Eine neue Abfrage setzte ihn auf „unbekannt“, der
  // Knopf wäre gesperrt und verlöre beim Abbrechen den Fokus.
  const isCancelled = currentEvent?.status === 'CANCELLED';
  function changeDeleteConfirmOpen(v: boolean) {
    setDeleteConfirmOpen(v);
    if (v && currentEvent && !isCancelled) refreshSendStatus(currentEvent);
  }

  // Dialog wording must match the fail-safe ACTION in handleDelete:
  //   - resolved + sent      → true  ("Absagen und löschen")
  //   - resolved + not sent  → false ("Löschen")
  //   - not yet loaded/failed → true  (fail-safe: handleDelete will cancel-and-delete)
  //   - event CANCELLED      → false (D-22: nur noch „Löschen“, siehe cancelledDeleteBlock)
  const deleteIsCancelAndDelete = !isCancelled && (!sendStatusLoaded || wasInvited(sendStatus));
  const cancelledDeleteBlock = !isCancelled
    ? null
    : !sendStatusLoaded
      ? 'unknown'
      : wasInvited(sendStatus)
        ? 'invited'
        : null;

  return {
    isEdit,
    accentColor,

    eventType,
    setEventType,
    title,
    setTitle,
    startDate,
    setStartDate,
    startTime,
    setStartTime,
    endDate,
    setEndDate,
    endTime,
    setEndTime,
    location,
    setLocation,
    description,
    setDescription,
    managerNotes,
    setManagerNotes,
    recipientIds,
    setRecipientIds,
    originalRecipientIds,
    recipientsLoaded,

    isDirty,
    currentSnapshot,
    markPristine,

    allDay,
    setAllDay,

    titleError,
    setTitleError,

    saving: saving || openingSend,
    saveError,
    setSaveError,

    deleteConfirmOpen,
    setDeleteConfirmOpen: changeDeleteConfirmOpen,
    isDeleting,
    sendDialogOpen,
    setSendDialogOpen,
    cancelDialogOpen,
    setCancelDialogOpen,
    sendStatus,
    knownSendStatus: sendStatusLoaded ? sendStatus : null,
    deleteIsCancelAndDelete,
    cancelledDeleteBlock,

    conflicts,

    enabledTypes,

    conflict,
    loadingFresh,
    dismissConflict: () => setConflict(null),
    handleLoadFresh,
    handleKeepMine,

    sourceConflict,
    dismissSourceConflict: () => setSourceConflict(null),
    handleLoadSource,
    handleKeepOverSource,

    handleSave,
    handleSaveAndSend,
    handleOpenSend,
    handleSent,
    handleDelete,

    event: currentEvent,
    prefill: prefill,
    onSaved,
    onOpenChange,
  };
}
