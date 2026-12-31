import { useState, useEffect, useRef } from 'react';
import { format, addDays } from 'date-fns';
import {
  api,
  type BandEvent,
  type EventType,
  type EventStatus,
  type EventSendStatus,
  type ConflictInfo,
  EVENT_TYPE_COLORS,
} from '@/lib/api';
import { useConflicts } from '@/hooks/useConflicts';
import { useModalForm } from '@/hooks/useModalForm';
import { toast } from 'sonner';
import { showApiError } from '@/lib/errors';
import { sendErrorText } from '@/lib/sendErrors';
import { scheduleEventDelete } from '@/lib/pendingDeletes';
import { parseLocalISO, parseTimeFromISO, buildLocalISO } from '@/lib/dates';

/** Pre-fill data from an iCloud event for the forward flow */
export interface EventPrefill {
  title: string;
  startAt: string;
  endAt: string;
  location: string;
  description: string;
  icloudEventId: number;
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
   * Drives the delete-confirmation dialog wording. True means the dialog shows
   * the "absagen und löschen" variant. Fail-safe: when the open-effect status
   * fetch has not yet resolved (or failed), this is `true` so the dialog never
   * tells the user "Löschen" while a CANCEL is actually about to fire.
   */
  deleteIsCancelAndDelete: boolean;

  // Conflicts
  conflicts: ConflictInfo[];

  // Actions
  handleSave: () => Promise<void>;
  handleDelete: () => Promise<void>;

  // Enabled event types from settings
  enabledTypes: string[];

  // Props pass-through for JSX
  event: BandEvent | null | undefined;
  prefill: EventPrefill | null | undefined;
  onSaved: () => void;
  onOpenChange: (open: boolean) => void;
}

function getDefaultDate(): Date {
  return addDays(new Date(), 1);
}

/**
 * Weiche zwischen hartem Löschen und "Absagen und löschen". `last_sent_at` kennt nur
 * aktuelle Mitglieder; `has_sent_request` auch ausgetragene, deren Einladung gesendet
 * wurde oder möglicherweise angekommen ist (D-22). Dann lehnt das Backend das harte
 * Löschen ab.
 */
function wasInvited(status: EventSendStatus | null | undefined): boolean {
  return !!status && (status.has_sent_request || !!status.last_sent_at);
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
  const deleteStatusRequestRef = useRef(0);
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

  // iCloud event ID for forward tracking
  const [icloudEventId, setIcloudEventId] = useState<number | null>(null);

  // Enabled event types from settings
  const [enabledTypes, setEnabledTypes] = useState<string[]>(['gig']);

  // Save flow via useModalForm
  const { saving, saveError, setSaveError, handleSubmit } = useModalForm({
    onSubmit: async () => {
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
        if (icloudEventId !== null) {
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

      if (isEdit && event) {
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
        if (event.status === 'CANCELLED') {
          throw new Error('Abgesagte Termine können nicht mehr bearbeitet werden');
        }
        await api.updateEvent(
          event.id,
          title.trim(),
          startAt,
          endAt,
          location.trim() || null,
          description.trim() || null,
          managerNotes.trim() || null,
          allDay,
          eventType,
          event.status,
          recipientIds,
        );
      } else if (icloudEventId !== null) {
        // [D-23] Weiterleiten: Anlegen und Verknuepfen in einer Transaktion,
        // der Status (Option) kommt aus dem Backend.
        await api.createEventFromIcloud(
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
        );
      } else {
        await api.createEvent(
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
      }
    },
    onSuccess: () => {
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

  // Reset form on open/close
  useEffect(() => {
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

    async function initForm() {
      if (event) {
        // [D-06c] Zuruecksetzen VOR dem Aufloesen -- ein stales true von einem
        // vorherigen Event darf nicht ueber ein Wieder-Oeffnen hinweg bestehen
        // bleiben (sonst koennte ein neues Event mit unbekanntem Teilnehmerkreis
        // faelschlich als "geladen" gelten).
        setRecipientsLoaded(false);
        // Edit mode: populate from event (unchanged — preserves original selection)
        setEventType(event.event_type);
        setTitle(event.title);
        setStartDate(parseLocalISO(event.start_at));
        // [FE-BUG-04 / W2] parseTimeFromISO kann jetzt werfen (D-09 → parseLocalISO-Throw kaskadiert).
        // Form-Init crasht sonst Edit-Open bei korruptem DB-Wert.
        try {
          setStartTime(parseTimeFromISO(event.start_at));
        } catch (err) {
          console.warn(
            '[useEventForm] parseTimeFromISO(event.start_at) failed, using default',
            err,
          );
          setStartTime('19:00');
        }
        setEndDate(parseLocalISO(event.end_at));
        try {
          setEndTime(parseTimeFromISO(event.end_at));
        } catch (err) {
          console.warn('[useEventForm] parseTimeFromISO(event.end_at) failed, using default', err);
          setEndTime('22:00');
        }
        setLocation(event.location ?? '');
        setDescription(event.description ?? '');
        setManagerNotes(event.manager_notes ?? '');
        setAllDay(event.all_day === 1);
        // [D-06c / AUD-008] "Unbekannt" (eventMemberIds === undefined, z.B.
        // nach einem Batch-Load-Fehler in useEventsPage) darf niemals mit
        // "leer" verwechselt werden. Ist der Teilnehmerkreis direkt bekannt,
        // wird er uebernommen; ist er unbekannt, wird er HIER autoritativ
        // per Einzel-Call nachgeladen. Schlaegt auch das fehl, bleibt
        // recipientsLoaded=false — handleSubmit blockiert dann das Speichern.
        if (currentEventMemberIds !== undefined) {
          setRecipientIds(currentEventMemberIds);
          setOriginalRecipientIds(currentEventMemberIds);
          setRecipientsLoaded(true);
        } else {
          try {
            const fetched = await api.getEventMembers(event.id);
            if (!ignore) {
              setRecipientIds(fetched);
              setOriginalRecipientIds(fetched);
              setRecipientsLoaded(true);
            }
          } catch (err) {
            if (!ignore) {
              console.warn('[useEventForm] getEventMembers failed', err);
              setRecipientIds([]);
              setOriginalRecipientIds([]);
              // Intentionally do NOT set recipientsLoaded(true): unknown must
              // remain fail-safe and block handleSubmit (D-06c).
            }
          }
        }
        setIcloudEventId(null);
      } else {
        // Create or prefill mode: fetch all active members for default selection
        let allActiveIds: number[] = [];
        try {
          const members = await api.listMembers();
          allActiveIds = members.filter((m) => m.active !== 0).map((m) => m.id);
        } catch {
          // Non-critical — user can still manually select members
        }

        if (ignore) return;

        if (prefill) {
          // iCloud forward mode: pre-fill from iCloud event data
          setEventType(null);
          setTitle(prefill.title);
          setStartDate(parseLocalISO(prefill.startAt));
          // [FE-BUG-04 / W2] parseTimeFromISO kann jetzt werfen — Fallback auf default Zeit.
          try {
            setStartTime(parseTimeFromISO(prefill.startAt));
          } catch (err) {
            console.warn(
              '[useEventForm] parseTimeFromISO(prefill.startAt) failed, using default',
              err,
            );
            setStartTime('19:00');
          }
          setEndDate(parseLocalISO(prefill.endAt));
          try {
            setEndTime(parseTimeFromISO(prefill.endAt));
          } catch (err) {
            console.warn(
              '[useEventForm] parseTimeFromISO(prefill.endAt) failed, using default',
              err,
            );
            setEndTime('22:00');
          }
          setLocation(prefill.location);
          setDescription(prefill.description);
          setManagerNotes('');
          setAllDay(false);
          setRecipientIds(allActiveIds);
          setOriginalRecipientIds([]);
          setIcloudEventId(prefill.icloudEventId);
        } else {
          // Create mode: use initialDate (from calendar click) or tomorrow default
          const baseDate = initialDate ?? getDefaultDate();
          const defaultTime = initialDate ? format(initialDate, 'HH:mm') : '19:00';
          const endBaseDate = new Date(baseDate);
          endBaseDate.setHours(endBaseDate.getHours() + 2);
          const defaultEndTime = initialDate ? format(endBaseDate, 'HH:mm') : '21:00';
          setEventType('Gig');
          setTitle('');
          setStartDate(baseDate);
          setStartTime(defaultTime);
          setEndDate(baseDate);
          setEndTime(defaultEndTime);
          setLocation('');
          setDescription('');
          setManagerNotes('');
          setAllDay(true);
          setRecipientIds(allActiveIds);
          setOriginalRecipientIds([]);
          setIcloudEventId(null);
        }
      }

      setTitleError(null);
      setSaveError(null);
      setSendStatus(null);
      setSendStatusLoaded(false);
      deleteStatusRequestRef.current++; // laufende Abfrage eines anderen Termins verwerfen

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
  }, [open, event, initialDate, prefill, setSaveError]);

  async function handleDelete(): Promise<void> {
    if (!event) return;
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
    // possibly-sent (hasBeenSent=true) → cancel-and-delete. Unknown status
    // must never collapse to a silent hard delete.
    let hasBeenSent: boolean;
    try {
      const fresh = await api.getEventSendStatus(event.id);
      hasBeenSent = wasInvited(fresh);
    } catch (err) {
      console.warn(
        '[useEventForm] getEventSendStatus failed at delete time, defaulting to cancel-and-delete',
        err,
      );
      hasBeenSent = true; // defensive: unknown = possibly-sent → cancel-and-delete
    }
    try {
      if (hasBeenSent) {
        const { failed, errors } = await api.cancelAndDeleteEvent(event.id);
        if (failed > 0) {
          // D-23: der Termin ist abgesagt, aber nicht alle wissen es. Der Toast ist global
          // und bleibt nach dem Schliessen des Dialogs stehen.
          const count = failed === 1 ? '1 Absage' : `${failed} Absagen`;
          toast.warning(`Termin abgesagt, aber ${count} fehlgeschlagen`, {
            description: `${sendErrorText(errors)}\nAm abgesagten Termin lässt sich die Absage über „Absage senden“ wiederholen.`,
            duration: Infinity,
          });
        }
      } else if (!(await scheduleEventDelete(event))) {
        // D-03: Kein „Rückgängig“ möglich (Backend beschäftigt), sofort löschen.
        await api.deleteEvent(event.id);
        toast.success('Termin gelöscht');
      }
      onSaved();
      onOpenChange(false);
    } catch (err) {
      setSaveError(
        typeof err === 'string'
          ? err
          : hasBeenSent
            ? 'Absage und Löschen fehlgeschlagen'
            : 'Löschen fehlgeschlagen',
      );
      showApiError(
        err,
        hasBeenSent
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
  // Bis die Antwort da ist oder wenn sie ausbleibt, gilt „unbekannt“ = Absagen ankündigen.
  function changeDeleteConfirmOpen(v: boolean) {
    setDeleteConfirmOpen(v);
    if (!v || !event) return;
    const request = ++deleteStatusRequestRef.current;
    setSendStatusLoaded(false);
    api
      .getEventSendStatus(event.id)
      .then((s) => {
        if (request !== deleteStatusRequestRef.current) return;
        setSendStatus(s);
        setSendStatusLoaded(true);
      })
      .catch((err) => {
        console.warn('[useEventForm] getEventSendStatus failed', err);
      });
  }

  // Dialog wording must match the fail-safe ACTION in handleDelete:
  //   - resolved + sent      → true  ("Absagen und löschen")
  //   - resolved + not sent  → false ("Löschen")
  //   - not yet loaded/failed → true  (fail-safe: handleDelete will cancel-and-delete)
  const deleteIsCancelAndDelete = sendStatusLoaded ? wasInvited(sendStatus) : true;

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

    allDay,
    setAllDay,

    titleError,
    setTitleError,

    saving,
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
    deleteIsCancelAndDelete,

    conflicts,

    enabledTypes,

    handleSave: handleSubmit,
    handleDelete,

    event: event,
    prefill: prefill,
    onSaved,
    onOpenChange,
  };
}
