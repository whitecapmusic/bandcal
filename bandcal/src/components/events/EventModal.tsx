import { useState, useEffect } from 'react';
import { Dialog, AlertDialog } from 'radix-ui';
import { X, Send, Cloud } from 'lucide-react';
import { format, parseISO, addDays } from 'date-fns';
import {
  api,
  type BandEvent,
  type EventType,
  type EventStatus,
  type EventSendStatus,
  type ConflictInfo,
  EVENT_TYPE_COLORS,
} from '@/lib/api';
import { Input } from '@/components/ui/input';
import { TypeSegmentedControl } from './TypeSegmentedControl';
import { DatePickerPopover } from './DatePickerPopover';
import { RecipientPicker } from './RecipientPicker';
import { SendDialog } from './SendDialog';
import { CancelDialog } from './CancelDialog';
import { useConflicts } from '@/hooks/useConflicts';
import { cn } from '@/lib/utils';
import { showApiError } from '@/lib/errors';

/** Pre-fill data from an iCloud event for the forward flow */
export interface EventPrefill {
  title: string;
  startAt: string;
  endAt: string;
  location: string;
  description: string;
  icloudEventId: number;
}

interface EventModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  event?: BandEvent | null;
  eventMemberIds?: number[];
  onSaved: () => void;
  /** Pre-fill start date (and derive time) when opening in create mode from calendar */
  initialDate?: Date;
  /** Pre-fill from iCloud event for forward flow */
  prefill?: EventPrefill | null;
}

function getDefaultDate(): Date {
  return addDays(new Date(), 1);
}

function parseDateFromISO(isoString: string): Date {
  return parseISO(isoString);
}

function parseTimeFromISO(isoString: string): string {
  const d = parseISO(isoString);
  return format(d, 'HH:mm');
}

function combineDateAndTime(date: Date | null, time: string): string {
  if (!date) return '';
  // Build a local Date from the calendar date + user time, then convert to proper UTC ISO string.
  // This avoids the previous bug where local date was mixed with a Z (UTC) suffix.
  const [hours, minutes] = time.split(':').map(Number);
  const local = new Date(date.getFullYear(), date.getMonth(), date.getDate(), hours, minutes, 0, 0);
  return local.toISOString();
}

export function EventModal({
  open,
  onOpenChange,
  event,
  eventMemberIds,
  onSaved,
  initialDate,
  prefill,
}: EventModalProps) {
  const isEdit = !!event;

  // Form fields — eventType can be null when prefill forces user to pick (iCloud forward mode)
  const [eventType, setEventType] = useState<EventType | null>('Probe');
  const [title, setTitle] = useState('');
  const [startDate, setStartDate] = useState<Date | null>(null);
  const [startTime, setStartTime] = useState('19:00');
  const [endDate, setEndDate] = useState<Date | null>(null);
  const [endTime, setEndTime] = useState('21:00');
  const [location, setLocation] = useState('');
  const [description, setDescription] = useState('');
  const [recipientIds, setRecipientIds] = useState<number[]>([]);
  const [originalRecipientIds, setOriginalRecipientIds] = useState<number[]>([]);

  const [titleError, setTitleError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);

  // Delete confirmation dialog
  const [deleteConfirmOpen, setDeleteConfirmOpen] = useState(false);

  // Send / cancel dialogs (edit mode only)
  const [sendDialogOpen, setSendDialogOpen] = useState(false);
  const [cancelDialogOpen, setCancelDialogOpen] = useState(false);

  // Send status for button label (edit mode only)
  const [sendStatus, setSendStatus] = useState<EventSendStatus | null>(null);

  // Reset form on open/close
  useEffect(() => {
    if (open) {
      if (event) {
        // Edit mode: populate from event
        setEventType(event.event_type);
        setTitle(event.title);
        setStartDate(parseDateFromISO(event.start_at));
        setStartTime(parseTimeFromISO(event.start_at));
        setEndDate(parseDateFromISO(event.end_at));
        setEndTime(parseTimeFromISO(event.end_at));
        setLocation(event.location ?? '');
        setDescription(event.description ?? '');
        const recipients = eventMemberIds ?? [];
        setRecipientIds(recipients);
        setOriginalRecipientIds(recipients);
      } else if (prefill) {
        // iCloud forward mode: pre-fill from iCloud event data
        // Event type left unset — force user to select (per locked decision)
        setEventType(null as unknown as EventType);
        setTitle(prefill.title);
        setStartDate(parseDateFromISO(prefill.startAt));
        setStartTime(parseTimeFromISO(prefill.startAt));
        setEndDate(parseDateFromISO(prefill.endAt));
        setEndTime(parseTimeFromISO(prefill.endAt));
        setLocation(prefill.location);
        setDescription(prefill.description);
        setRecipientIds([]);
        setOriginalRecipientIds([]);
      } else {
        // Create mode: use initialDate (from calendar click) or tomorrow default
        const baseDate = initialDate ?? getDefaultDate();
        const defaultTime = initialDate ? format(initialDate, 'HH:mm') : '19:00';
        const endBaseDate = new Date(baseDate);
        endBaseDate.setHours(endBaseDate.getHours() + 2);
        const defaultEndTime = initialDate ? format(endBaseDate, 'HH:mm') : '21:00';
        setEventType('Probe');
        setTitle('');
        setStartDate(baseDate);
        setStartTime(defaultTime);
        setEndDate(baseDate);
        setEndTime(defaultEndTime);
        setLocation('');
        setDescription('');
        setRecipientIds([]);
        setOriginalRecipientIds([]);
      }
      setTitleError(null);
      setSaveError(null);
      setSendStatus(null);

      // Load send status in edit mode to determine button label
      if (event) {
        api
          .getEventSendStatus(event.id)
          .then((s) => setSendStatus(s))
          .catch(() => {
            /* non-critical — button falls back to default label */
          });
      }
    }
  }, [open, event, eventMemberIds, initialDate, prefill]);

  async function handleSave() {
    if (!eventType) {
      setSaveError('Bitte einen Termin-Typ auswählen');
      return;
    }
    if (!title.trim()) {
      setTitleError('Pflichtfeld');
      return;
    }
    if (!startDate || !endDate) {
      setSaveError('Start- und Enddatum sind erforderlich');
      return;
    }

    setSaving(true);
    setSaveError(null);
    try {
      const startAt = combineDateAndTime(startDate, startTime);
      const endAt = combineDateAndTime(endDate, endTime);

      if (endAt <= startAt) {
        setSaveError('Enddatum muss nach dem Startdatum liegen');
        setSaving(false);
        return;
      }

      if (isEdit && event) {
        await api.updateEvent(
          event.id,
          title.trim(),
          startAt,
          endAt,
          location.trim() || null,
          description.trim() || null,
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
          eventType,
          'TENTATIVE' as EventStatus,
          recipientIds,
        );

        // Track the forward if this was an iCloud event forwarding
        if (prefill?.icloudEventId) {
          await api.forwardIcloudEvent(prefill.icloudEventId, newEventId);
        }
      }
      onSaved();
      onOpenChange(false);
    } catch (err) {
      setSaveError(typeof err === 'string' ? err : 'Speichern fehlgeschlagen');
      showApiError(err, 'Termin konnte nicht gespeichert werden');
    } finally {
      setSaving(false);
    }
  }

  async function handleDelete() {
    if (!event) return;
    setSaving(true);
    try {
      await api.deleteEvent(event.id);
      onSaved();
      onOpenChange(false);
    } catch (err) {
      setSaveError(typeof err === 'string' ? err : 'Löschen fehlgeschlagen');
      showApiError(err, 'Termin konnte nicht geloescht werden');
    } finally {
      setSaving(false);
      setDeleteConfirmOpen(false);
    }
  }

  // Live conflict check — fires on mount (when modal opens) and on every date/recipient change.
  // startAt/endAt are derived from form state; empty string when date is not yet selected.
  const conflictStartAt = startDate ? combineDateAndTime(startDate, startTime) : null;
  const conflictEndAt = endDate ? combineDateAndTime(endDate, endTime) : null;
  const conflicts: ConflictInfo[] = useConflicts(conflictStartAt, conflictEndAt, recipientIds);

  const accentColor = eventType ? EVENT_TYPE_COLORS[eventType] : 'hsl(var(--primary))';

  return (
    <>
      <Dialog.Root open={open} onOpenChange={onOpenChange}>
        <Dialog.Portal>
          <Dialog.Overlay className="fixed inset-0 z-50 bg-black/50 data-[state=open]:animate-in data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0" />
          <Dialog.Content
            aria-describedby={undefined}
            className={cn(
              'fixed left-1/2 top-1/2 z-50 -translate-x-1/2 -translate-y-1/2',
              'w-[780px] max-w-[95vw] max-h-[90vh] overflow-y-auto',
              'rounded-lg border border-border bg-card shadow-xl',
              'data-[state=open]:animate-in data-[state=closed]:animate-out',
              'data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0',
              'data-[state=closed]:zoom-out-95 data-[state=open]:zoom-in-95',
            )}
          >
            {/* Accent top border */}
            <div
              className="h-1 rounded-tl-lg rounded-tr-lg transition-colors"
              style={{ backgroundColor: accentColor }}
            />

            {/* Hidden description for accessibility */}
            <Dialog.Description className="sr-only">
              {isEdit ? 'Termin bearbeiten Formular' : 'Neuen Termin erstellen Formular'}
            </Dialog.Description>

            {/* Header */}
            <div className="flex items-center justify-between px-6 pt-5 pb-4 border-b border-border sticky top-0 bg-card z-10">
              <Dialog.Title className="text-lg font-semibold">
                {isEdit ? 'Termin bearbeiten' : 'Neuer Termin'}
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

            {/* Two-column body */}
            <div className="px-6 py-5">
              {/* iCloud import info banner */}
              {!isEdit && prefill && (
                <div className="mb-4 flex items-center gap-2 rounded-md border border-sky-400/30 bg-sky-50 px-3 py-2 text-sky-800 dark:bg-sky-900/20 dark:border-sky-600 dark:text-sky-200">
                  <Cloud size={15} className="flex-shrink-0" />
                  <p className="text-xs leading-snug font-medium">
                    Termin aus iCloud-Kalender importieren
                  </p>
                </div>
              )}
              <div className="grid grid-cols-1 md:grid-cols-2 gap-6">
                {/* Left column */}
                <div className="space-y-4">
                  {/* Event type */}
                  <div className="space-y-1.5">
                    <span className="text-sm font-medium">Typ</span>
                    <TypeSegmentedControl value={eventType} onChange={setEventType} />
                  </div>

                  {/* Title */}
                  <div className="space-y-1.5">
                    <label htmlFor="event-title" className="text-sm font-medium">
                      Titel <span className="text-destructive">*</span>
                    </label>
                    <Input
                      id="event-title"
                      value={title}
                      onChange={(e) => {
                        setTitle(e.target.value);
                        if (titleError) setTitleError(null);
                      }}
                      onBlur={() => {
                        if (!title.trim()) setTitleError('Pflichtfeld');
                      }}
                      placeholder="Titel eingeben"
                      aria-invalid={!!titleError}
                    />
                    {titleError && <p className="text-xs text-destructive">{titleError}</p>}
                  </div>

                  {/* Start date + time */}
                  <div className="space-y-1.5">
                    <span className="text-sm font-medium">Beginn</span>
                    <div className="flex gap-2">
                      <div className="flex-1">
                        <DatePickerPopover
                          value={startDate}
                          onChange={setStartDate}
                          placeholder="Startdatum"
                          ariaLabel="Startdatum"
                        />
                      </div>
                      <input
                        type="time"
                        value={startTime}
                        onChange={(e) => setStartTime(e.target.value)}
                        aria-label="Startzeit"
                        className="h-9 px-2 rounded-md border border-input bg-transparent text-sm focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px] [color-scheme:dark]"
                      />
                    </div>
                  </div>

                  {/* End date + time */}
                  <div className="space-y-1.5">
                    <span className="text-sm font-medium">Ende</span>
                    <div className="flex gap-2">
                      <div className="flex-1">
                        <DatePickerPopover
                          value={endDate}
                          onChange={setEndDate}
                          placeholder="Enddatum"
                          ariaLabel="Enddatum"
                        />
                      </div>
                      <input
                        type="time"
                        value={endTime}
                        onChange={(e) => setEndTime(e.target.value)}
                        aria-label="Endzeit"
                        className="h-9 px-2 rounded-md border border-input bg-transparent text-sm focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px] [color-scheme:dark]"
                      />
                    </div>
                  </div>

                  {/* Location (optional) */}
                  <div className="space-y-1.5">
                    <label htmlFor="event-location" className="text-sm font-medium">
                      Ort{' '}
                      <span className="text-muted-foreground text-xs font-normal">(optional)</span>
                    </label>
                    <Input
                      id="event-location"
                      value={location}
                      onChange={(e) => setLocation(e.target.value)}
                      placeholder="z.B. Proberaum, Venue"
                    />
                  </div>
                </div>

                {/* Right column */}
                <div className="space-y-4">
                  {/* Description */}
                  <div className="space-y-1.5">
                    <label htmlFor="event-description" className="text-sm font-medium">
                      Beschreibung{' '}
                      <span className="text-muted-foreground text-xs font-normal">(optional)</span>
                    </label>
                    <textarea
                      id="event-description"
                      value={description}
                      onChange={(e) => setDescription(e.target.value)}
                      rows={4}
                      placeholder="Notizen, Infos zum Termin..."
                      className="w-full rounded-md border border-input bg-transparent px-3 py-2 text-sm placeholder:text-muted-foreground focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px] resize-none"
                    />
                  </div>

                  {/* Recipients */}
                  <div className="space-y-1.5">
                    <span className="text-sm font-medium">Teilnehmer</span>
                    <RecipientPicker
                      selectedIds={recipientIds}
                      onChange={setRecipientIds}
                      editMode={isEdit}
                      originalIds={originalRecipientIds}
                      conflicts={conflicts}
                    />
                  </div>
                </div>
              </div>

              {/* Save error */}
              {saveError && (
                <p className="mt-4 text-sm text-destructive rounded-md border border-destructive/30 bg-destructive/10 px-3 py-2">
                  {saveError}
                </p>
              )}
            </div>

            {/* Footer */}
            <div className="px-6 pb-6 pt-4 border-t border-border flex items-center justify-between sticky bottom-0 bg-card gap-2">
              {/* Delete button (edit mode only) */}
              <div>
                {isEdit && (
                  <button
                    type="button"
                    onClick={() => setDeleteConfirmOpen(true)}
                    disabled={saving}
                    className="px-4 py-2 rounded-md bg-destructive text-white text-sm font-medium hover:bg-destructive/90 transition-colors disabled:opacity-50"
                  >
                    Termin löschen
                  </button>
                )}
              </div>

              <div className="flex gap-2">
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
                  onClick={handleSave}
                  disabled={saving}
                  className="px-4 py-2 rounded-md text-white text-sm font-medium transition-colors disabled:opacity-50"
                  style={{ backgroundColor: accentColor }}
                >
                  {saving ? 'Speichern...' : 'Speichern'}
                </button>
                {/* Send / cancel buttons — edit mode only */}
                {isEdit && event && event.status !== 'CANCELLED' && (
                  <button
                    type="button"
                    onClick={() => setSendDialogOpen(true)}
                    disabled={saving}
                    className="inline-flex items-center gap-1.5 px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors disabled:opacity-50"
                  >
                    <Send size={14} />
                    {sendStatus?.last_sent_at ? 'Update senden' : 'Einladung senden'}
                  </button>
                )}
                {isEdit && event && event.status === 'CANCELLED' && (
                  <button
                    type="button"
                    onClick={() => setCancelDialogOpen(true)}
                    disabled={saving}
                    className="inline-flex items-center gap-1.5 px-4 py-2 rounded-md bg-destructive text-white text-sm font-medium hover:bg-destructive/90 transition-colors disabled:opacity-50"
                  >
                    <Send size={14} />
                    Absage senden
                  </button>
                )}
              </div>
            </div>
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog.Root>

      {/* Delete confirmation dialog */}
      <AlertDialog.Root open={deleteConfirmOpen} onOpenChange={setDeleteConfirmOpen}>
        <AlertDialog.Portal>
          <AlertDialog.Overlay className="fixed inset-0 z-[60] bg-black/50" />
          <AlertDialog.Content className="fixed left-1/2 top-1/2 z-[60] -translate-x-1/2 -translate-y-1/2 w-[400px] rounded-lg border border-border bg-card p-6 shadow-xl">
            <AlertDialog.Title className="text-base font-semibold mb-2">
              Termin löschen?
            </AlertDialog.Title>
            <AlertDialog.Description className="text-sm text-muted-foreground mb-5">
              Der Termin wird dauerhaft gelöscht. Diese Aktion kann nicht rückgängig gemacht werden.
            </AlertDialog.Description>
            <div className="flex justify-end gap-2">
              <AlertDialog.Cancel asChild>
                <button
                  type="button"
                  className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors"
                >
                  Abbrechen
                </button>
              </AlertDialog.Cancel>
              <AlertDialog.Action asChild>
                <button
                  type="button"
                  onClick={handleDelete}
                  className="px-4 py-2 rounded-md bg-destructive text-white text-sm font-medium hover:bg-destructive/90 transition-colors"
                >
                  Löschen
                </button>
              </AlertDialog.Action>
            </div>
          </AlertDialog.Content>
        </AlertDialog.Portal>
      </AlertDialog.Root>

      {/* Send invitation dialog */}
      {isEdit && event && (
        <SendDialog
          open={sendDialogOpen}
          onOpenChange={setSendDialogOpen}
          event={event}
          onSent={() => {
            setSendDialogOpen(false);
            onSaved();
          }}
        />
      )}

      {/* Cancel dialog */}
      {isEdit && event && (
        <CancelDialog
          open={cancelDialogOpen}
          onOpenChange={setCancelDialogOpen}
          event={event}
          onCancelled={() => {
            setCancelDialogOpen(false);
            onSaved();
            onOpenChange(false);
          }}
        />
      )}
    </>
  );
}
