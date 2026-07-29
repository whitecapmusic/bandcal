import { useState, useEffect } from 'react';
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

  // Save flow via useModalForm
  const { saving, saveError, setSaveError, handleSubmit } = useModalForm({
    onSubmit: async () => {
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
        // BLOCK-08: 365-Instanz-Kappung wird gemeldet statt still verworfen.
        if (result.truncated) {
          toast.warning('Serie auf 365 Termine begrenzt');
        }
      }
    },
    onSuccess: () => {
      onSaved();
      onOpenChange(false);
    },
    errorContext: 'Sperrtermin konnte nicht gespeichert werden',
  });

  // Reset form on open/close
  useEffect(() => {
    if (open) {
      if (editBlocker) {
        // Edit mode
        setTitle(editBlocker.title);
        setNote(editBlocker.note ?? '');
        setManagerNotes(editBlocker.manager_notes ?? '');
        setAllDay(editBlocker.all_day === 1);
        // [FE-BUG-04 / W2] parseTimeFromISO kann jetzt werfen (D-09 → parseLocalISO-Throw kaskadiert).
        // Form-Init crasht sonst Edit-Open bei korruptem DB-Wert.
        try {
          setStartDate(parseLocalISO(editBlocker.start_at));
        } catch {
          setStartDate(getDefaultStartDate());
        }
        try {
          setStartTime(parseTimeFromISO(editBlocker.start_at));
        } catch (err) {
          console.warn('[useBlockerForm] parseTimeFromISO(start_at) failed, using default', err);
          setStartTime('00:00');
        }
        try {
          setEndDate(parseLocalISO(editBlocker.end_at));
        } catch {
          setEndDate(getDefaultStartDate());
        }
        try {
          setEndTime(parseTimeFromISO(editBlocker.end_at));
        } catch (err) {
          console.warn('[useBlockerForm] parseTimeFromISO(end_at) failed, using default', err);
          setEndTime('23:59');
        }
        setSelectedMemberIds([editBlocker.member_id]);
        setRecurrencePattern('');
      } else {
        // Create mode
        const baseDate = initialDate ?? getDefaultStartDate();
        setTitle('');
        setNote('');
        setManagerNotes('');
        setAllDay(true);
        setStartDate(baseDate);
        setStartTime('09:00');
        setEndDate(baseDate);
        setEndTime('18:00');
        // Pre-select member if coming from matrix day-click
        setSelectedMemberIds(prefilledMemberId != null ? [prefilledMemberId] : []);
        setRecurrencePattern('');
        setRecurrenceEndType('count');
        setRecurrenceEndDate(null);
        setRecurrenceCount(4);
      }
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
