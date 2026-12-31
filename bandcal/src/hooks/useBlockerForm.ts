import { useState, useEffect, useRef } from 'react';
import { format, addDays } from 'date-fns';
import { toast } from 'sonner';
import { api, type Blocker, type Member } from '@/lib/api';
import { useModalForm } from '@/hooks/useModalForm';
import { parseLocalISO, parseTimeFromISO } from '@/lib/dates';

type RecurrencePattern = 'Weekly' | 'Monthly';
type RecurrenceEndType = 'date' | 'count';

export interface UseBlockerFormParams {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  editBlocker: Blocker | null;
  initialDate: Date | null;
  members: Member[];
  onSaved: () => void;
  prefilledMemberId?: number;
}

export interface UseBlockerFormReturn {
  // Derived
  isEdit: boolean;
  /** Weicht eine speicherbare Eingabe vom Stand beim Öffnen ab? (D-11, D-12) */
  isDirty: boolean;

  // Form state
  title: string;
  setTitle: (v: string) => void;
  note: string;
  setNote: (v: string) => void;
  managerNotes: string;
  setManagerNotes: (v: string) => void;
  allDay: boolean;
  setAllDay: (v: boolean) => void;
  startDate: Date | null;
  setStartDate: (d: Date | null) => void;
  startTime: string;
  setStartTime: (t: string) => void;
  endDate: Date | null;
  setEndDate: (d: Date | null) => void;
  endTime: string;
  setEndTime: (t: string) => void;
  selectedMemberIds: number[];
  setSelectedMemberIds: (ids: number[]) => void;

  // Recurrence (create mode only)
  recurrencePattern: RecurrencePattern | '';
  setRecurrencePattern: (p: RecurrencePattern | '') => void;
  recurrenceEndType: RecurrenceEndType;
  setRecurrenceEndType: (t: RecurrenceEndType) => void;
  recurrenceEndDate: Date | null;
  setRecurrenceEndDate: (d: Date | null) => void;
  recurrenceCount: number;
  setRecurrenceCount: (n: number) => void;

  // Validation
  titleError: string | null;
  setTitleError: (e: string | null) => void;
  memberError: string | null;
  setMemberError: (e: string | null) => void;
  recurrenceError: string | null;
  setRecurrenceError: (e: string | null) => void;

  // Save flow (from useModalForm)
  saving: boolean;
  saveError: string | null;
  setSaveError: (e: string | null) => void;

  // Member handlers
  toggleMember: (memberId: number) => void;
  handleSelectAll: () => void;
  handleDeselectAll: () => void;

  // Actions
  handleSave: () => Promise<void>;

  // Props pass-through for JSX
  members: Member[];
  editBlocker: Blocker | null;
}

function getDefaultStartDate(): Date {
  return addDays(new Date(), 1);
}

interface FormFields {
  title: string;
  note: string;
  managerNotes: string;
  allDay: boolean;
  startDate: Date | null;
  startTime: string;
  endDate: Date | null;
  endTime: string;
  memberIds: number[];
  /** `null` beim Bearbeiten: dort sind die Felder unsichtbar und werden nicht zurückgesetzt. */
  recurrence: {
    pattern: RecurrencePattern | '';
    endType: RecurrenceEndType;
    endDate: Date | null;
    count: number;
  } | null;
}

/** Vergleichsschlüssel. Ohne Muster zählen die Endfelder der Serie nicht (nicht gespeichert). */
function fieldsKey(f: FormFields): string {
  const day = (d: Date | null) => (d ? format(d, 'yyyy-MM-dd') : null);
  const r = f.recurrence;
  return JSON.stringify([
    f.title,
    f.note,
    f.managerNotes,
    f.allDay,
    day(f.startDate),
    f.startTime,
    day(f.endDate),
    f.endTime,
    [...f.memberIds].sort((a, b) => a - b),
    r?.pattern ? [r.pattern, r.endType, day(r.endDate), r.count] : null,
  ]);
}

function dateOrDefault(iso: string): Date {
  try {
    return parseLocalISO(iso);
  } catch {
    return getDefaultStartDate();
  }
}

/** [FE-BUG-04 / W2] parseTimeFromISO wirft bei korruptem Wert — Form-Init darf daran nicht crashen. */
function timeOrDefault(iso: string, fallback: string, source: string): string {
  try {
    return parseTimeFromISO(iso);
  } catch (err) {
    console.warn(`[useBlockerForm] parseTimeFromISO(${source}) failed, using default`, err);
    return fallback;
  }
}

// BLOCK-04: HH:MM, 24h -- fail-closed statt einer leeren/unparsebaren Uhrzeit
// stillschweigend ins ISO-Ergebnis durchrutschen zu lassen.
const TIME_RE = /^([01]\d|2[0-3]):[0-5]\d$/;

function buildDateTimeISO(
  date: Date | null,
  time: string,
  isAllDay: boolean,
  isEnd: boolean = false,
): string {
  if (!date) return '';
  if (isAllDay) {
    return `${format(date, 'yyyy-MM-dd')}T${isEnd ? '23:59:59' : '00:00:00'}.000Z`;
  }
  if (!TIME_RE.test(time)) {
    throw new Error('Ungültige Uhrzeit');
  }
  return `${format(date, 'yyyy-MM-dd')}T${time}:00.000Z`;
}

export function useBlockerForm(params: UseBlockerFormParams): UseBlockerFormReturn {
  const { open, onOpenChange, editBlocker, initialDate, members, onSaved, prefilledMemberId } =
    params;

  const isEdit = !!editBlocker;

  // Form fields
  const [title, setTitle] = useState('');
  const [note, setNote] = useState('');
  const [managerNotes, setManagerNotes] = useState('');
  const [allDay, setAllDay] = useState(true);
  const [startDate, setStartDate] = useState<Date | null>(null);
  const [startTime, setStartTime] = useState('09:00');
  const [endDate, setEndDate] = useState<Date | null>(null);
  const [endTime, setEndTime] = useState('18:00');
  const [selectedMemberIds, setSelectedMemberIds] = useState<number[]>([]);

  // Recurrence (create mode only)
  const [recurrencePattern, setRecurrencePattern] = useState<RecurrencePattern | ''>('');
  const [recurrenceEndType, setRecurrenceEndType] = useState<RecurrenceEndType>('count');
  const [recurrenceEndDate, setRecurrenceEndDate] = useState<Date | null>(null);
  const [recurrenceCount, setRecurrenceCount] = useState(4);

  // Validation
  const [titleError, setTitleError] = useState<string | null>(null);
  const [memberError, setMemberError] = useState<string | null>(null);
  const [recurrenceError, setRecurrenceError] = useState<string | null>(null);

  const [baseline, setBaseline] = useState<string | null>(null);
  // D-18: eine gekürzte Serie meldet nur die Kürzung, nicht zusätzlich den Erfolg.
  const truncatedRef = useRef(false);

  const isDirty =
    open &&
    baseline !== null &&
    baseline !==
      fieldsKey({
        title,
        note,
        managerNotes,
        allDay,
        startDate,
        startTime,
        endDate,
        endTime,
        memberIds: selectedMemberIds,
        recurrence: isEdit
          ? null
          : {
              pattern: recurrencePattern,
              endType: recurrenceEndType,
              endDate: recurrenceEndDate,
              count: recurrenceCount,
            },
      });

  // Save flow via useModalForm
  const { saving, saveError, setSaveError, handleSubmit } = useModalForm({
    onSubmit: async () => {
      truncatedRef.current = false;
      // Validate
      if (!title.trim()) {
        setTitleError('Pflichtfeld');
        throw new Error('Pflichtfeld');
      }
      if (!isEdit && selectedMemberIds.length === 0) {
        setMemberError('Mindestens ein Mitglied auswählen');
        throw new Error('Mindestens ein Mitglied auswählen');
      }
      if (!startDate || !endDate) {
        throw new Error('Start- und Enddatum sind erforderlich');
      }

      const startAt = buildDateTimeISO(startDate, startTime, allDay, false);
      const endAt = buildDateTimeISO(endDate, endTime, allDay, true);

      // BLOCK-02: kanonische ISO-Strings (.000Z) sortieren lexikographisch --
      // ein reiner String-Vergleich nach der Normalisierung genuegt.
      if (endAt <= startAt) {
        setSaveError('Endzeit muss nach der Startzeit liegen');
        throw new Error('Endzeit muss nach der Startzeit liegen');
      }

      if (isEdit && editBlocker) {
        await api.updateBlocker(
          editBlocker.id,
          title.trim(),
          note.trim() || null,
          managerNotes.trim() || null,
          startAt,
          endAt,
          allDay,
        );
      } else {
        // Build recurrence arguments
        let recPattern: 'Weekly' | 'Monthly' | undefined;
        let recEnd: { Date: string } | { Count: number } | undefined;

        if (recurrencePattern) {
          recPattern = recurrencePattern;
          // [FE-H04] "Bis Datum" without a date silently fell back to a Count series.
          // [FE-H05] A count below the valid minimum (2) reached the backend unclamped.
          // Guard both before building recEnd. Bounds mirror the HTML min on the count input.
          if (recurrenceEndType === 'date' && !recurrenceEndDate) {
            setRecurrenceError('Bitte ein Enddatum für die Serie wählen');
            throw new Error('Bitte ein Enddatum für die Serie wählen');
          }
          if (recurrenceEndType !== 'date' && recurrenceCount < 2) {
            setRecurrenceError('Mindestens 2 Wiederholungen');
            throw new Error('Mindestens 2 Wiederholungen');
          }
          if (recurrenceEndType === 'date' && recurrenceEndDate) {
            recEnd = { Date: format(recurrenceEndDate, 'yyyy-MM-dd') };
          } else {
            recEnd = { Count: recurrenceCount };
          }
        }

        const result = await api.createBlocker(
          selectedMemberIds,
          title.trim(),
          note.trim() || null,
          managerNotes.trim() || null,
          startAt,
          endAt,
          allDay,
          recPattern,
          recEnd,
        );
        truncatedRef.current = result.truncated;
      }
    },
    onSuccess: () => {
      // BLOCK-08: 365-Instanz-Kappung wird gemeldet statt still verworfen.
      if (truncatedRef.current) toast.warning('Serie auf 365 Termine begrenzt');
      else toast.success('Sperrtermin gespeichert');
      onSaved();
      onOpenChange(false);
    },
    errorContext: 'Sperrtermin konnte nicht gespeichert werden',
  });

  // Reset form on open/close
  useEffect(() => {
    if (open) {
      // Setter und Vergleichsstand (D-12) bekommen dieselben Werte.
      let values: Omit<FormFields, 'recurrence'>;
      if (editBlocker) {
        // Edit mode
        values = {
          title: editBlocker.title,
          note: editBlocker.note ?? '',
          managerNotes: editBlocker.manager_notes ?? '',
          allDay: editBlocker.all_day === 1,
          startDate: dateOrDefault(editBlocker.start_at),
          startTime: timeOrDefault(editBlocker.start_at, '00:00', 'start_at'),
          endDate: dateOrDefault(editBlocker.end_at),
          endTime: timeOrDefault(editBlocker.end_at, '23:59', 'end_at'),
          memberIds: [editBlocker.member_id],
        };
      } else {
        // Create mode
        const baseDate = initialDate ?? getDefaultStartDate();
        values = {
          title: '',
          note: '',
          managerNotes: '',
          allDay: true,
          startDate: baseDate,
          startTime: '09:00',
          endDate: baseDate,
          endTime: '18:00',
          // Pre-select member if coming from matrix day-click
          memberIds: prefilledMemberId != null ? [prefilledMemberId] : [],
        };
      }
      setTitle(values.title);
      setNote(values.note);
      setManagerNotes(values.managerNotes);
      setAllDay(values.allDay);
      setStartDate(values.startDate);
      setStartTime(values.startTime);
      setEndDate(values.endDate);
      setEndTime(values.endTime);
      setSelectedMemberIds(values.memberIds);

      const recurrence: FormFields['recurrence'] = editBlocker
        ? null
        : { pattern: '', endType: 'count', endDate: null, count: 4 };
      setRecurrencePattern('');
      if (recurrence) {
        setRecurrenceEndType(recurrence.endType);
        setRecurrenceEndDate(recurrence.endDate);
        setRecurrenceCount(recurrence.count);
      }
      setBaseline(fieldsKey({ ...values, recurrence }));

      setTitleError(null);
      setMemberError(null);
      setRecurrenceError(null);
      setSaveError(null);
    }
  }, [open, editBlocker, initialDate, prefilledMemberId, setSaveError]);

  function toggleMember(memberId: number) {
    setSelectedMemberIds((prev) => {
      if (prev.includes(memberId)) {
        return prev.filter((id) => id !== memberId);
      }
      return [...prev, memberId];
    });
    setMemberError(null);
  }

  function handleSelectAll() {
    setSelectedMemberIds(members.map((m) => m.id));
    setMemberError(null);
  }

  function handleDeselectAll() {
    setSelectedMemberIds([]);
  }

  return {
    isEdit,
    isDirty,

    title,
    setTitle,
    note,
    setNote,
    managerNotes,
    setManagerNotes,
    allDay,
    setAllDay,
    startDate,
    setStartDate,
    startTime,
    setStartTime,
    endDate,
    setEndDate,
    endTime,
    setEndTime,
    selectedMemberIds,
    setSelectedMemberIds,

    recurrencePattern,
    setRecurrencePattern,
    recurrenceEndType,
    setRecurrenceEndType,
    recurrenceEndDate,
    setRecurrenceEndDate,
    recurrenceCount,
    setRecurrenceCount,

    titleError,
    setTitleError,
    memberError,
    setMemberError,
    recurrenceError,
    setRecurrenceError,

    saving,
    saveError,
    setSaveError,

    toggleMember,
    handleSelectAll,
    handleDeselectAll,

    handleSave: handleSubmit,

    members,
    editBlocker,
  };
}
