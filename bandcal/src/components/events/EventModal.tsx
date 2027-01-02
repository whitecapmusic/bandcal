import { useLayoutEffect, useRef, useState } from 'react';
import { Dialog } from 'radix-ui';
import { X, Send, Cloud, ChevronDown } from 'lucide-react';
import { Input } from '@/components/ui/input';
import { TypeSegmentedControl } from './TypeSegmentedControl';
import { DatePickerPopover } from './DatePickerPopover';
import { RecipientPicker } from './RecipientPicker';
import { EventModalDialogs } from './EventModalDialogs';
import { EventConflictDialog } from './EventConflictDialog';
import { SourceChangedDialog } from './SourceChangedDialog';
import { DiscardDialog } from '@/components/DiscardDialog';
import { keepOpenForToast } from '@/lib/toastOutside';
import { useKeepFocusWhileBusy } from '@/hooks/useKeepFocusWhileBusy';
import { useReturnFocus } from '@/hooks/useReturnFocus';
import { cn } from '@/lib/utils';
import { useEventForm, CANCELLED_DELETE_TEXT, type UseEventFormParams } from '@/hooks/useEventForm';

export { type EventPrefill } from '@/hooks/useEventForm';

type EventModalProps = UseEventFormParams & {
  /** Fokusziel, falls der Öffner beim Schließen nicht mehr existiert (D-16). */
  returnFocusFallback?: () => HTMLElement | null;
  /** D-24: `true`: Termin ist weg, der Aufrufer hat gemeldet und neu geladen. */
  reportIfGone?: (id: number) => Promise<boolean>;
  /** D-42: Ein Wiederholungsversuch war veraltet und dieses Fenster kann ihn nicht vorlegen. */
  onStale?: (eventId: number) => void;
};

export function EventModal(props: EventModalProps) {
  const { open, onOpenChange } = props;
  const form = useEventForm(props);
  const returnFocus = useReturnFocus(props.returnFocusFallback);
  useKeepFocusWhileBusy(form.saving, open);
  const sendButtonRef = useRef<HTMLButtonElement>(null);
  const [teilnehmerOpen, setTeilnehmerOpen] = useState(false);
  const [discardOpen, setDiscardOpen] = useState(false);
  // Schließt der Elternteil, bleibt keine Rückfrage für das nächste Öffnen stehen.
  if (!open && discardOpen) setDiscardOpen(false);

  // Alle Schließwege (Esc, X, Overlay, „Abbrechen“) laufen hier durch (D-11). Speichern und
  // Löschen rufen im Hook direkt `onOpenChange` und fragen deshalb nicht.
  function handleOpenChange(next: boolean) {
    if (!next && (form.saving || form.isDeleting)) return;
    if (!next && form.isDirty) setDiscardOpen(true);
    else onOpenChange(next);
  }

  // D-42: Die stehende Meldung hält den Rückruf vom ersten Versand fest, deshalb alles aus der
  // Ref. Beim Aushängen geleert, dann entscheidet die Seite.
  const latestRef = useRef<{ open: boolean; form: typeof form } | null>(null);
  useLayoutEffect(() => {
    latestRef.current = { open, form };
    return () => {
      latestRef.current = null;
    };
  });

  function handleStale(eventId: number) {
    const now = latestRef.current;
    const current = now?.form;
    // Den eigenen Sendedialog nur, wenn genau dieser Termin offen ist, nichts ungespeichert ist
    // und nichts darüber liegt. Ist er schon offen, bliebe der Klick ohne Wirkung.
    const canShow =
      now?.open === true &&
      current?.event?.id === eventId &&
      !current.isDirty &&
      !current.saving &&
      !current.isDeleting &&
      !current.deleteConfirmOpen &&
      !current.sendDialogOpen &&
      !current.cancelDialogOpen &&
      current.conflict === null;
    if (canShow) void current.handleOpenSend();
    else props.onStale?.(eventId);
  }

  // D-24: Ist der Termin weg, schließen Absagedialog und Termin-Dialog.
  async function reportEventGone(): Promise<boolean> {
    const id = form.event?.id;
    if (id === undefined || !(await props.reportIfGone?.(id))) return false;
    form.setCancelDialogOpen(false);
    onOpenChange(false);
    return true;
  }

  return (
    <>
      <Dialog.Root open={open} onOpenChange={handleOpenChange}>
        <Dialog.Portal>
          <Dialog.Overlay className="fixed inset-0 z-50 bg-black/50 data-[state=open]:animate-in data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0" />
          <Dialog.Content
            {...returnFocus}
            aria-describedby={undefined}
            onInteractOutside={keepOpenForToast}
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
                    <TypeSegmentedControl
                      value={form.eventType}
                      onChange={form.setEventType}
                      enabledTypes={form.enabledTypes}
                    />
                  </div>

                  {/* All-day toggle */}
                  <div className="flex items-center justify-between">
                    <span className="text-sm font-medium">Ganztägig</span>
                    <button
                      type="button"
                      onClick={() => form.setAllDay(!form.allDay)}
                      className={cn(
                        'relative inline-flex h-5 w-9 shrink-0 cursor-pointer rounded-full border-2 border-transparent transition-colors',
                        form.allDay ? 'bg-primary' : 'bg-muted-foreground/30',
                      )}
                      aria-pressed={form.allDay}
                      aria-label="Ganztägig"
                    >
                      <span
                        className={cn(
                          'pointer-events-none inline-block h-4 w-4 transform rounded-full bg-white shadow ring-0 transition-transform',
                          form.allDay ? 'translate-x-4' : 'translate-x-0',
                        )}
                      />
                    </button>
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
                      {!form.allDay && (
                        <input
                          type="time"
                          value={form.startTime}
                          onChange={(e) => form.setStartTime(e.target.value)}
                          aria-label="Startzeit"
                          className="h-9 px-2 rounded-md border border-input bg-transparent text-sm focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px] [color-scheme:dark]"
                        />
                      )}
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
                      {!form.allDay && (
                        <input
                          type="time"
                          value={form.endTime}
                          onChange={(e) => form.setEndTime(e.target.value)}
                          aria-label="Endzeit"
                          className="h-9 px-2 rounded-md border border-input bg-transparent text-sm focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px] [color-scheme:dark]"
                        />
                      )}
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

                  {/* Manager notes (internal, not shared with members) */}
                  <div className="space-y-1.5">
                    <label htmlFor="event-manager-notes" className="text-sm font-medium">
                      Manager-Notizen{' '}
                      <span className="text-muted-foreground text-xs font-normal">
                        (intern, nicht in E-Mails)
                      </span>
                    </label>
                    <textarea
                      id="event-manager-notes"
                      value={form.managerNotes}
                      onChange={(e) => form.setManagerNotes(e.target.value)}
                      rows={3}
                      placeholder="Interne Notizen (nur für dich, wird an iCloud gepusht)..."
                      className="w-full rounded-md border border-input bg-transparent px-3 py-2 text-sm placeholder:text-muted-foreground focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px] resize-none"
                    />
                  </div>

                  {/* Recipients — collapsible */}
                  <div className="border border-border rounded-md overflow-hidden">
                    {/* Clickable header */}
                    <button
                      type="button"
                      onClick={() => setTeilnehmerOpen((o) => !o)}
                      aria-expanded={teilnehmerOpen}
                      aria-controls="event-modal-teilnehmer-content"
                      className="w-full flex items-center justify-between px-3 py-2 hover:bg-muted transition-colors text-left"
                    >
                      <span className="text-sm font-medium">Teilnehmer</span>
                      <div className="flex items-center gap-2">
                        {!teilnehmerOpen && (
                          <span className="text-xs text-muted-foreground">
                            {form.recipientIds.length} ausgewählt
                          </span>
                        )}
                        <ChevronDown
                          size={15}
                          className={cn(
                            'text-muted-foreground transition-transform duration-200',
                            teilnehmerOpen ? 'rotate-180' : 'rotate-0',
                          )}
                        />
                      </div>
                    </button>

                    {/* Expanded content */}
                    {teilnehmerOpen && (
                      <div
                        id="event-modal-teilnehmer-content"
                        className="px-3 pb-3 pt-2 border-t border-border"
                      >
                        <RecipientPicker
                          selectedIds={form.recipientIds}
                          onChange={form.setRecipientIds}
                          editMode={form.isEdit}
                          originalIds={form.originalRecipientIds}
                          conflicts={form.conflicts}
                        />
                      </div>
                    )}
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
                    disabled={form.saving || form.cancelledDeleteBlock !== null}
                    title={
                      form.cancelledDeleteBlock === 'invited'
                        ? CANCELLED_DELETE_TEXT
                        : form.cancelledDeleteBlock === 'unknown'
                          ? 'Der Versandstand ist nicht bekannt. Schließe den Termin und öffne ihn erneut.'
                          : undefined
                    }
                    className="px-4 py-2 rounded-md bg-destructive text-destructive-foreground text-sm font-medium hover:bg-destructive/90 transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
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
                  disabled={
                    form.saving ||
                    form.isDeleting ||
                    (form.isEdit && form.event?.status === 'CANCELLED')
                  }
                  title={
                    form.isEdit && form.event?.status === 'CANCELLED'
                      ? 'Abgesagte Termine sind endgültig und können nicht mehr bearbeitet werden'
                      : undefined
                  }
                  className="px-4 py-2 rounded-md text-white text-sm font-medium transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
                  style={{ backgroundColor: form.accentColor }}
                >
                  {form.saving ? 'Speichern...' : 'Speichern'}
                </button>
                {/* Send / cancel buttons -- edit mode only */}
                {form.isEdit && form.event && form.event.status !== 'CANCELLED' && (
                  <button
                    ref={sendButtonRef}
                    type="button"
                    onClick={() =>
                      void (form.isDirty ? form.handleSaveAndSend() : form.handleOpenSend())
                    }
                    disabled={form.saving || form.isDeleting}
                    className="inline-flex items-center gap-1.5 px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors disabled:opacity-50"
                  >
                    <Send size={14} />
                    {form.isDirty
                      ? 'Speichern und senden'
                      : form.sendStatus?.has_sent_request
                        ? 'Update senden'
                        : 'Einladung senden'}
                  </button>
                )}
                {form.isEdit && form.event && form.event.status === 'CANCELLED' && (
                  <button
                    type="button"
                    onClick={() => form.setCancelDialogOpen(true)}
                    disabled={form.saving}
                    className="inline-flex items-center gap-1.5 px-4 py-2 rounded-md bg-destructive text-destructive-foreground text-sm font-medium hover:bg-destructive/90 transition-colors disabled:opacity-50"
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

      {open && (
        <DiscardDialog
          open={discardOpen}
          onOpenChange={setDiscardOpen}
          onDiscard={() => {
            setDiscardOpen(false);
            onOpenChange(false);
          }}
        />
      )}

      {open && (
        <EventConflictDialog
          open={form.conflict !== null}
          cancelled={form.conflict?.status === 'CANCELLED'}
          loading={form.loadingFresh}
          onDismiss={form.dismissConflict}
          onLoad={() => void form.handleLoadFresh()}
          onKeep={() => void form.handleKeepMine()}
        />
      )}

      {open && (
        <SourceChangedDialog
          conflict={form.sourceConflict}
          busy={form.saving}
          onDismiss={form.dismissSourceConflict}
          onLoad={form.handleLoadSource}
          onKeep={() => void form.handleKeepOverSource()}
        />
      )}

      <EventModalDialogs
        isEdit={form.isEdit}
        event={form.event}
        deleteConfirmOpen={form.deleteConfirmOpen}
        onDeleteConfirmOpenChange={form.setDeleteConfirmOpen}
        onDelete={form.handleDelete}
        isDeleting={form.isDeleting}
        hasBeenSent={form.deleteIsCancelAndDelete}
        sendDialogOpen={form.sendDialogOpen}
        onSendDialogOpenChange={form.setSendDialogOpen}
        onSent={form.handleSent}
        getSendFocusFallback={() => sendButtonRef.current}
        onStale={props.onStale && handleStale}
        cancelDialogOpen={form.cancelDialogOpen}
        onCancelDialogOpenChange={form.setCancelDialogOpen}
        sendStatus={form.knownSendStatus}
        eventMemberIds={form.recipientsLoaded ? form.originalRecipientIds : undefined}
        reportIfGone={reportEventGone}
        onCancelled={() => {
          form.setCancelDialogOpen(false);
          form.onSaved();
          form.onOpenChange(false);
        }}
      />
    </>
  );
}
