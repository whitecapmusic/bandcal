import { useState, useEffect } from 'react';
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
import { showApiError } from '@/lib/errors';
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
  sendDialogOpen: boolean;
  setSendDialogOpen: (v: boolean) => void;
  cancelDialogOpen: boolean;
  setCancelDialogOpen: (v: boolean) => void;
  sendStatus: EventSendStatus | null;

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

  // Send / cancel dialogs (edit mode only)
  const [sendDialogOpen, setSendDialogOpen] = useState(false);
  const [cancelDialogOpen, setCancelDialogOpen] = useState(false);

  // Send status for button label (edit mode only)
  const [sendStatus, setSendStatus] = useState<EventSendStatus | null>(null);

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
      // Timed: block end at or before start (must be strictly after)
      if (!allDay && endAt <= startAt) {
        throw new Error('Enddatum muss nach dem Startdatum liegen');
      }

      if (isEdit && event) {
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
      } else {
        const newEventId = await api.createEvent(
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

        // Track the forward if this was an iCloud event forwarding
        if (icloudEventId) {
          await api.forwardIcloudEvent(icloudEventId, newEventId);
        }
      }
    },
    onSuccess: () => {
      onSaved();
      onOpenChange(false);
    },
    errorContext: 'Termin konnte nicht gespeichert werden',
  });

  // Reset form on open/close
  useEffect(() => {
    if (!open) return;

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
        // Edit mode: populate from event (unchanged — preserves original selection)
        setEventType(event.event_type);
        setTitle(event.title);
        setStartDate(parseLocalISO(event.start_at));
        // [FE-BUG-04 / W2] parseTimeFromISO kann jetzt werfen (D-09 → parseLocalISO-Throw kaskadiert).
        // Form-Init crasht sonst Edit-Open bei korruptem DB-Wert.
        try {
          setStartTime(parseTimeFromISO(event.start_at));
        } catch (err) {
          console.warn('[useEventForm] parseTimeFromISO(event.start_at) failed, using default', err);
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
        const recipients = eventMemberIds ?? [];
        setRecipientIds(recipients);
        setOriginalRecipientIds(recipients);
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
            console.warn('[useEventForm] parseTimeFromISO(prefill.startAt) failed, using default', err);
            setStartTime('19:00');
          }
          setEndDate(parseLocalISO(prefill.endAt));
          try {
            setEndTime(parseTimeFromISO(prefill.endAt));
          } catch (err) {
            console.warn('[useEventForm] parseTimeFromISO(prefill.endAt) failed, using default', err);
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

      // Load send status in edit mode to determine button label
      if (event) {
        api
          .getEventSendStatus(event.id)
          .then((s) => {
            if (!ignore) setSendStatus(s);
          })
          .catch(() => {
            /* non-critical -- button falls back to default label */
          });
      }
    }

    void initForm();

    return () => {
      ignore = true;
    };
  }, [open, event, eventMemberIds, initialDate, prefill, setSaveError]);

  async function handleDelete(): Promise<void> {
    if (!event) return;
    // Bug post-19 (delete-event-no-cancel-mails): if a REQUEST mail has
    // ever been sent for this event, we must NOT hard-delete. Instead we
    // route through cancel_and_delete_event so the members receive a
    // METHOD:CANCEL mail and the iCloud-forwarded source gets cleanly
    // suppressed (no auto-import re-trigger).
    //
    // sendStatus is already loaded by the modal's init effect and
    // `last_sent_at != null` is exactly the "REQUEST has gone out"
    // signal we need.
    const hasBeenSent = !!sendStatus?.last_sent_at;
    try {
      if (hasBeenSent) {
        await api.cancelAndDeleteEvent(event.id);
      } else {
        await api.deleteEvent(event.id);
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
          ? 'Termin konnte nicht abgesagt und geloescht werden'
          : 'Termin konnte nicht geloescht werden',
      );
    } finally {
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

    allDay,
    setAllDay,

    titleError,
    setTitleError,

    saving,
    saveError,
    setSaveError,

    deleteConfirmOpen,
    setDeleteConfirmOpen,
    sendDialogOpen,
    setSendDialogOpen,
    cancelDialogOpen,
    setCancelDialogOpen,
    sendStatus,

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
