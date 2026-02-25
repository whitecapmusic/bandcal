import { useState, useEffect } from 'react';
import { Dialog } from 'radix-ui';
import { X } from 'lucide-react';
import { format, parseISO, addDays } from 'date-fns';
import { api, type Blocker, type Member } from '@/lib/api';
import { Input } from '@/components/ui/input';
import { DatePickerPopover } from '@/components/events/DatePickerPopover';
import { cn } from '@/lib/utils';
import { showApiError } from '@/lib/errors';

interface BlockerModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  editBlocker: Blocker | null;
  initialDate: Date | null;
  members: Member[];
  onSaved: () => void;
  /** Pre-select this member ID in create mode (used for matrix day-click flow) */
  prefilledMemberId?: number;
}

type RecurrencePattern = 'Weekly' | 'Monthly';
type RecurrenceEndType = 'date' | 'count';

function getDefaultStartDate(): Date {
  return addDays(new Date(), 1);
}

export function BlockerModal({
  open,
  onOpenChange,
  editBlocker,
  initialDate,
  members,
  onSaved,
  prefilledMemberId,
}: BlockerModalProps) {
  const isEdit = !!editBlocker;

  // Form fields
  const [title, setTitle] = useState('');
  const [note, setNote] = useState('');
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
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);

  // Reset form on open/close
  useEffect(() => {
    if (open) {
      if (editBlocker) {
        // Edit mode
        setTitle(editBlocker.title);
        setNote(editBlocker.note ?? '');
        setAllDay(editBlocker.all_day === 1);
        try {
          setStartDate(parseISO(editBlocker.start_at));
          setStartTime(format(parseISO(editBlocker.start_at), 'HH:mm'));
          setEndDate(parseISO(editBlocker.end_at));
          setEndTime(format(parseISO(editBlocker.end_at), 'HH:mm'));
        } catch {
          const tomorrow = getDefaultStartDate();
          setStartDate(tomorrow);
          setEndDate(tomorrow);
        }
        setSelectedMemberIds([editBlocker.member_id]);
        setRecurrencePattern('');
      } else {
        // Create mode
        const baseDate = initialDate ?? getDefaultStartDate();
        setTitle('');
        setNote('');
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
      setSaveError(null);
    }
  }, [open, editBlocker, initialDate, prefilledMemberId]);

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

  function buildDateTimeISO(date: Date | null, time: string, isAllDay: boolean): string {
    if (!date) return '';
    if (isAllDay) {
      return `${format(date, 'yyyy-MM-dd')}T00:00:00.000Z`;
    }
    return `${format(date, 'yyyy-MM-dd')}T${time}:00.000Z`;
  }

  async function handleSave() {
    // Validate
    if (!title.trim()) {
      setTitleError('Pflichtfeld');
      return;
    }
    if (!isEdit && selectedMemberIds.length === 0) {
      setMemberError('Mindestens ein Mitglied auswählen');
      return;
    }
    if (!startDate || !endDate) {
      setSaveError('Start- und Enddatum sind erforderlich');
      return;
    }

    setSaving(true);
    setSaveError(null);

    try {
      const startAt = buildDateTimeISO(startDate, startTime, allDay);
      const endAt = buildDateTimeISO(endDate, endTime, allDay);

      if (isEdit && editBlocker) {
        await api.updateBlocker(
          editBlocker.id,
          title.trim(),
          note.trim() || null,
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
          if (recurrenceEndType === 'date' && recurrenceEndDate) {
            recEnd = { Date: format(recurrenceEndDate, 'yyyy-MM-dd') };
          } else {
            recEnd = { Count: recurrenceCount };
          }
        }

        await api.createBlocker(
          selectedMemberIds,
          title.trim(),
          note.trim() || null,
          startAt,
          endAt,
          allDay,
          recPattern,
          recEnd,
        );
      }

      onSaved();
      onOpenChange(false);
    } catch (err) {
      setSaveError(typeof err === 'string' ? err : 'Speichern fehlgeschlagen');
      showApiError(err, 'Sperrtermin konnte nicht gespeichert werden');
    } finally {
      setSaving(false);
    }
  }

  return (
    <Dialog.Root open={open} onOpenChange={onOpenChange}>
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-50 bg-black/50 data-[state=open]:animate-in data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0" />
        <Dialog.Content
          aria-describedby={undefined}
          className={cn(
            'fixed left-1/2 top-1/2 z-50 -translate-x-1/2 -translate-y-1/2',
            'w-[560px] max-w-[95vw] max-h-[90vh] overflow-y-auto',
            'rounded-lg border border-border bg-card shadow-xl',
            'data-[state=open]:animate-in data-[state=closed]:animate-out',
            'data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0',
            'data-[state=closed]:zoom-out-95 data-[state=open]:zoom-in-95',
          )}
        >
          {/* Mint top border */}
          <div className="h-1 rounded-tl-lg rounded-tr-lg bg-primary" />

          <Dialog.Description className="sr-only">
            {isEdit ? 'Blocker bearbeiten Formular' : 'Neuen Blocker erstellen Formular'}
          </Dialog.Description>

          {/* Header */}
          <div className="flex items-center justify-between px-6 pt-5 pb-4 border-b border-border">
            <Dialog.Title className="text-lg font-semibold">
              {isEdit ? 'Blocker bearbeiten' : 'Neuer Blocker'}
            </Dialog.Title>
            <Dialog.Close asChild>
              <button
                type="button"
                className="p-1.5 rounded-md hover:bg-muted transition-colors text-muted-foreground"
                aria-label="Schließen"
              >
                <X size={16} />
              </button>
            </Dialog.Close>
          </div>

          {/* Body */}
          <div className="px-6 py-5 space-y-5">
            {/* Title */}
            <div className="space-y-1.5">
              <label htmlFor="blocker-title" className="text-sm font-medium">
                Titel <span className="text-destructive">*</span>
              </label>
              <Input
                id="blocker-title"
                value={title}
                onChange={(e) => {
                  setTitle(e.target.value);
                  if (titleError) setTitleError(null);
                }}
                placeholder="z.B. Urlaub, Krankheit..."
                aria-invalid={!!titleError}
              />
              {titleError && <p className="text-xs text-destructive">{titleError}</p>}
            </div>

            {/* Note */}
            <div className="space-y-1.5">
              <label htmlFor="blocker-note" className="text-sm font-medium">
                Notiz <span className="text-muted-foreground text-xs font-normal">(optional)</span>
              </label>
              <textarea
                id="blocker-note"
                value={note}
                onChange={(e) => setNote(e.target.value)}
                rows={2}
                placeholder="Optionale Anmerkung..."
                className="w-full rounded-md border border-input bg-transparent px-3 py-2 text-sm placeholder:text-muted-foreground focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px] resize-none"
              />
            </div>

            {/* Members (create mode only) */}
            {!isEdit && (
              <div className="space-y-1.5">
                <div className="flex items-center justify-between">
                  <span className="text-sm font-medium">
                    Mitglieder <span className="text-destructive">*</span>
                  </span>
                  <div className="flex gap-1.5">
                    <button
                      type="button"
                      onClick={handleSelectAll}
                      className="text-xs text-muted-foreground hover:text-foreground transition-colors"
                    >
                      Alle
                    </button>
                    <span className="text-muted-foreground/40">|</span>
                    <button
                      type="button"
                      onClick={handleDeselectAll}
                      className="text-xs text-muted-foreground hover:text-foreground transition-colors"
                    >
                      Keine
                    </button>
                  </div>
                </div>
                <div className="grid grid-cols-2 gap-1.5 max-h-36 overflow-y-auto pr-1">
                  {members.map((member) => {
                    const isSelected = selectedMemberIds.includes(member.id);
                    return (
                      <label
                        key={member.id}
                        className={cn(
                          'flex items-center gap-2 px-3 py-2 rounded-md border cursor-pointer transition-colors text-sm',
                          isSelected
                            ? 'border-primary bg-primary/10 text-foreground'
                            : 'border-border hover:bg-accent/50',
                        )}
                      >
                        <input
                          type="checkbox"
                          checked={isSelected}
                          onChange={() => toggleMember(member.id)}
                          className="sr-only"
                        />
                        <span className="truncate">{member.name}</span>
                      </label>
                    );
                  })}
                </div>
                {memberError && <p className="text-xs text-destructive">{memberError}</p>}
              </div>
            )}

            {/* Edit mode: show member name (read-only) */}
            {isEdit && editBlocker && (
              <div className="space-y-1.5">
                <span className="text-sm font-medium">Mitglied</span>
                <p className="text-sm text-muted-foreground">
                  {members.find((m) => m.id === editBlocker.member_id)?.name ?? 'Unbekannt'}
                  <span className="text-xs ml-2">(nicht änderbar)</span>
                </p>
              </div>
            )}

            {/* Ganztaegig toggle */}
            <div className="flex items-center gap-3">
              <button
                type="button"
                role="switch"
                aria-checked={allDay}
                aria-label="Ganztaegig"
                onClick={() => setAllDay((prev) => !prev)}
                className={cn(
                  'relative inline-flex h-5 w-9 items-center rounded-full transition-colors focus:outline-none focus:ring-2 focus:ring-ring focus:ring-offset-1',
                  allDay ? 'bg-primary' : 'bg-muted',
                )}
              >
                <span
                  className={cn(
                    'inline-block h-3.5 w-3.5 transform rounded-full bg-white transition-transform',
                    allDay ? 'translate-x-4' : 'translate-x-0.5',
                  )}
                />
              </button>
              <span className="text-sm font-medium">Ganztägig</span>
            </div>

            {/* Date fields */}
            <div className="grid grid-cols-2 gap-4">
              {/* Start */}
              <div className="space-y-1.5">
                <span className="text-sm font-medium">Beginn</span>
                <DatePickerPopover
                  value={startDate}
                  onChange={(d) => {
                    setStartDate(d);
                    if (!endDate || d > endDate) setEndDate(d);
                  }}
                  placeholder="Startdatum"
                  ariaLabel="Startdatum"
                />
                {!allDay && (
                  <input
                    type="time"
                    value={startTime}
                    onChange={(e) => setStartTime(e.target.value)}
                    aria-label="Startzeit"
                    className="w-full h-9 px-2 rounded-md border border-input bg-transparent text-sm focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px] [color-scheme:dark]"
                  />
                )}
              </div>

              {/* End */}
              <div className="space-y-1.5">
                <span className="text-sm font-medium">Ende</span>
                <DatePickerPopover
                  value={endDate}
                  onChange={setEndDate}
                  placeholder="Enddatum"
                  ariaLabel="Enddatum"
                />
                {!allDay && (
                  <input
                    type="time"
                    value={endTime}
                    onChange={(e) => setEndTime(e.target.value)}
                    aria-label="Endzeit"
                    className="w-full h-9 px-2 rounded-md border border-input bg-transparent text-sm focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px] [color-scheme:dark]"
                  />
                )}
              </div>
            </div>

            {/* Recurrence (create mode only) */}
            {!isEdit && (
              <div className="space-y-3">
                <div className="space-y-1.5">
                  <span className="text-sm font-medium">Wiederholung</span>
                  <select
                    value={recurrencePattern}
                    onChange={(e) => setRecurrencePattern(e.target.value as RecurrencePattern | '')}
                    aria-label="Wiederholung"
                    className="w-full h-9 rounded-md border border-input bg-background px-3 text-sm focus:outline-none focus:ring-1 focus:ring-ring"
                  >
                    <option value="">Keine</option>
                    <option value="Weekly">Wöchentlich</option>
                    <option value="Monthly">Monatlich</option>
                  </select>
                </div>

                {recurrencePattern && (
                  <div className="space-y-2 pl-3 border-l-2 border-border">
                    <span className="text-xs font-medium text-muted-foreground">Endet</span>
                    <div className="flex items-center gap-3">
                      <label className="flex items-center gap-1.5 text-sm cursor-pointer">
                        <input
                          type="radio"
                          name="rec-end"
                          checked={recurrenceEndType === 'count'}
                          onChange={() => setRecurrenceEndType('count')}
                          style={{ accentColor: 'hsl(var(--primary))' }}
                        />
                        Anzahl
                      </label>
                      <label className="flex items-center gap-1.5 text-sm cursor-pointer">
                        <input
                          type="radio"
                          name="rec-end"
                          checked={recurrenceEndType === 'date'}
                          onChange={() => setRecurrenceEndType('date')}
                          style={{ accentColor: 'hsl(var(--primary))' }}
                        />
                        Bis Datum
                      </label>
                    </div>

                    {recurrenceEndType === 'count' ? (
                      <div className="flex items-center gap-2">
                        <input
                          type="number"
                          min={2}
                          max={52}
                          value={recurrenceCount}
                          onChange={(e) => setRecurrenceCount(Number(e.target.value))}
                          aria-label="Anzahl Wiederholungen"
                          className="w-20 h-8 rounded-md border border-input bg-transparent px-2 text-sm focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px]"
                        />
                        <span className="text-sm text-muted-foreground">Wiederholungen</span>
                      </div>
                    ) : (
                      <DatePickerPopover
                        value={recurrenceEndDate}
                        onChange={setRecurrenceEndDate}
                        placeholder="Enddatum der Serie"
                        ariaLabel="Bis-Datum"
                      />
                    )}
                  </div>
                )}
              </div>
            )}

            {/* Save error */}
            {saveError && (
              <p className="text-sm text-destructive rounded-md border border-destructive/30 bg-destructive/10 px-3 py-2">
                {saveError}
              </p>
            )}
          </div>

          {/* Footer */}
          <div className="px-6 pb-6 pt-4 border-t border-border flex items-center justify-end gap-2">
            <Dialog.Close asChild>
              <button
                type="button"
                className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors"
              >
                Abbrechen
              </button>
            </Dialog.Close>
            <button
              type="button"
              onClick={() => void handleSave()}
              disabled={saving}
              className="px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors disabled:opacity-50"
            >
              {saving ? 'Speichern...' : 'Speichern'}
            </button>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
