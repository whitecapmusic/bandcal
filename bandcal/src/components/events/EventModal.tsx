import { Dialog, AlertDialog } from 'radix-ui';
import { X, Send, Cloud } from 'lucide-react';
import { Input } from '@/components/ui/input';
import { TypeSegmentedControl } from './TypeSegmentedControl';
import { DatePickerPopover } from './DatePickerPopover';
import { RecipientPicker } from './RecipientPicker';
import { SendDialog } from './SendDialog';
import { CancelDialog } from './CancelDialog';
import { cn } from '@/lib/utils';
import { useEventForm, type UseEventFormParams } from '@/hooks/useEventForm';

export { type EventPrefill } from '@/hooks/useEventForm';

type EventModalProps = UseEventFormParams;

export function EventModal(props: EventModalProps) {
  const { open, onOpenChange } = props;
  const form = useEventForm(props);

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
              style={{ backgroundColor: form.accentColor }}
            />

            {/* Hidden description for accessibility */}
            <Dialog.Description className="sr-only">
              {form.isEdit ? 'Termin bearbeiten Formular' : 'Neuen Termin erstellen Formular'}
            </Dialog.Description>

            {/* Header */}
            <div className="flex items-center justify-between px-6 pt-5 pb-4 border-b border-border sticky top-0 bg-card z-10">
              <Dialog.Title className="text-lg font-semibold">
                {form.isEdit ? 'Termin bearbeiten' : 'Neuer Termin'}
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
              {!form.isEdit && form.prefill && (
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
                    <TypeSegmentedControl value={form.eventType} onChange={form.setEventType} />
                  </div>

                  {/* Title */}
                  <div className="space-y-1.5">
                    <label htmlFor="event-title" className="text-sm font-medium">
                      Titel <span className="text-destructive">*</span>
                    </label>
                    <Input
                      id="event-title"
                      value={form.title}
                      onChange={(e) => {
                        form.setTitle(e.target.value);
                        if (form.titleError) form.setTitleError(null);
                      }}
                      onBlur={() => {
                        if (!form.title.trim()) form.setTitleError('Pflichtfeld');
                      }}
                      placeholder="Titel eingeben"
                      aria-invalid={!!form.titleError}
                    />
                    {form.titleError && (
                      <p className="text-xs text-destructive">{form.titleError}</p>
                    )}
                  </div>

                  {/* Start date + time */}
                  <div className="space-y-1.5">
                    <span className="text-sm font-medium">Beginn</span>
                    <div className="flex gap-2">
                      <div className="flex-1">
                        <DatePickerPopover
                          value={form.startDate}
                          onChange={form.setStartDate}
                          placeholder="Startdatum"
                          ariaLabel="Startdatum"
                        />
                      </div>
                      <input
                        type="time"
                        value={form.startTime}
                        onChange={(e) => form.setStartTime(e.target.value)}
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
                          value={form.endDate}
                          onChange={form.setEndDate}
                          placeholder="Enddatum"
                          ariaLabel="Enddatum"
                        />
                      </div>
                      <input
                        type="time"
                        value={form.endTime}
                        onChange={(e) => form.setEndTime(e.target.value)}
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
                      value={form.location}
                      onChange={(e) => form.setLocation(e.target.value)}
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
                      value={form.description}
                      onChange={(e) => form.setDescription(e.target.value)}
                      rows={4}
                      placeholder="Notizen, Infos zum Termin..."
                      className="w-full rounded-md border border-input bg-transparent px-3 py-2 text-sm placeholder:text-muted-foreground focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px] resize-none"
                    />
                  </div>

                  {/* Recipients */}
                  <div className="space-y-1.5">
                    <span className="text-sm font-medium">Teilnehmer</span>
                    <RecipientPicker
                      selectedIds={form.recipientIds}
                      onChange={form.setRecipientIds}
                      editMode={form.isEdit}
                      originalIds={form.originalRecipientIds}
                      conflicts={form.conflicts}
                    />
                  </div>
                </div>
              </div>

              {/* Save error */}
              {form.saveError && (
                <p className="mt-4 text-sm text-destructive rounded-md border border-destructive/30 bg-destructive/10 px-3 py-2">
                  {form.saveError}
                </p>
              )}
            </div>

            {/* Footer */}
            <div className="px-6 pb-6 pt-4 border-t border-border flex items-center justify-between sticky bottom-0 bg-card gap-2">
              {/* Delete button (edit mode only) */}
              <div>
                {form.isEdit && (
                  <button
                    type="button"
                    onClick={() => form.setDeleteConfirmOpen(true)}
                    disabled={form.saving}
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
                  onClick={form.handleSave}
                  disabled={form.saving}
                  className="px-4 py-2 rounded-md text-white text-sm font-medium transition-colors disabled:opacity-50"
                  style={{ backgroundColor: form.accentColor }}
                >
                  {form.saving ? 'Speichern...' : 'Speichern'}
                </button>
                {/* Send / cancel buttons -- edit mode only */}
                {form.isEdit && form.event && form.event.status !== 'CANCELLED' && (
                  <button
                    type="button"
                    onClick={() => form.setSendDialogOpen(true)}
                    disabled={form.saving}
                    className="inline-flex items-center gap-1.5 px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors disabled:opacity-50"
                  >
                    <Send size={14} />
                    {form.sendStatus?.last_sent_at ? 'Update senden' : 'Einladung senden'}
                  </button>
                )}
                {form.isEdit && form.event && form.event.status === 'CANCELLED' && (
                  <button
                    type="button"
                    onClick={() => form.setCancelDialogOpen(true)}
                    disabled={form.saving}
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
      <AlertDialog.Root open={form.deleteConfirmOpen} onOpenChange={form.setDeleteConfirmOpen}>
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
                  onClick={form.handleDelete}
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
      {form.isEdit && form.event && (
        <SendDialog
          open={form.sendDialogOpen}
          onOpenChange={form.setSendDialogOpen}
          event={form.event}
          onSent={() => {
            form.setSendDialogOpen(false);
            form.onSaved();
          }}
        />
      )}

      {/* Cancel dialog */}
      {form.isEdit && form.event && (
        <CancelDialog
          open={form.cancelDialogOpen}
          onOpenChange={form.setCancelDialogOpen}
          event={form.event}
          onCancelled={() => {
            form.setCancelDialogOpen(false);
            form.onSaved();
            form.onOpenChange(false);
          }}
        />
      )}
    </>
  );
}
