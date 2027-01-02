import { useEffect, useState } from 'react';
import { AlertDialog } from 'radix-ui';
import { SendDialog } from './SendDialog';
import { CancelDialog } from './CancelDialog';
import { api, type BandEvent, type EventSendStatus, type IcloudOriginalFate } from '@/lib/api';
import { UNDO_MS } from '@/lib/pendingDeletes';
import { useBackendBusy } from '@/lib/syncActivity';
import { useReturnFocus } from '@/hooks/useReturnFocus';

interface EventModalDialogsProps {
  isEdit: boolean;
  event?: BandEvent | null;
  deleteConfirmOpen: boolean;
  onDeleteConfirmOpenChange: (open: boolean) => void;
  onDelete: () => Promise<void>;
  /** In-flight guard for the destructive Confirm-Button. */
  isDeleting?: boolean;
  /**
   * True if an invitation reached or may have reached someone (`has_sent_request`, D-19),
   * and while the send status is not loaded (fail-safe).
   * When true, the delete confirmation dialog uses the
   * "Termin absagen und löschen" wording so the user understands that
   * METHOD:CANCEL mails will go out as part of the action.
   * Wired from `useEventForm.deleteIsCancelAndDelete`.
   */
  hasBeenSent?: boolean;
  sendDialogOpen: boolean;
  onSendDialogOpenChange: (open: boolean) => void;
  onSent: () => void;
  /** Sende-Knopf des Termin-Dialogs: Nach „Speichern und senden“ gibt es keinen Öffner. */
  getSendFocusFallback?: () => HTMLElement | null;
  /** D-42: an den Sendedialog durchgereicht. */
  onStale?: (eventId: number) => void;
  cancelDialogOpen: boolean;
  onCancelDialogOpenChange: (open: boolean) => void;
  onCancelled: () => void;
  /** Sendestatus des Termins (useEventForm.sendStatus). null/undefined = unbekannt. */
  sendStatus?: EventSendStatus | null;
  /** Gespeicherte Mitglieder-IDs des Termins (useEventForm.originalRecipientIds). */
  eventMemberIds?: number[];
  /** D-24: wie auf der Terminseite, siehe CancelDialog. */
  reportIfGone?: () => Promise<boolean>;
}

/** D-23, D-44: Antwort auf die Frage, was beim Löschen mit dem Original in iCloud geschieht. */
type OriginalLookup = IcloudOriginalFate | 'pending' | 'failed';

const ORIGINAL_HINT: Record<OriginalLookup, string> = {
  pending: '',
  deleted: ' Auch das Original in iCloud wird gelöscht.',
  // Gilt auch ohne lesbare Quelle und behauptet deshalb keine Serie.
  kept: ' Das Original in iCloud bleibt bestehen, bei einer Serie mit allen Terminen.',
  none: '',
  failed:
    ' Stammt der Termin aus iCloud, wird auch das Original dort gelöscht. Eine Serie bleibt bestehen.',
};

interface DeleteConfirmBodyProps {
  /** Ohne gespeicherten Termin gibt es nichts nachzufragen. */
  eventId?: number;
  description: string;
  /** Ersetzt `description`, wenn das Original in iCloud bleibt. */
  keptDescription?: string;
  confirmLabel: string;
  isDeleting: boolean;
  onDelete: () => Promise<void>;
}

// Radix hängt den Inhalt beim Schließen aus, und der `key` trennt die Termine: Jedes Öffnen
// beginnt gesperrt und fragt neu, eine späte Antwort trifft nur die ausgehängte Instanz.
function DeleteConfirmBody({
  eventId,
  description,
  keptDescription = description,
  confirmLabel,
  isDeleting,
  onDelete,
}: DeleteConfirmBodyProps) {
  const [lookup, setLookup] = useState<OriginalLookup>(eventId === undefined ? 'none' : 'pending');

  useEffect(() => {
    if (eventId === undefined) return;
    void (async () => {
      try {
        // Nur die zwei bekannten Werte zählen, alles andere heißt „nicht betroffen“.
        const fate = await api.eventDeleteRemovesIcloudOriginal(eventId);
        setLookup(fate === 'deleted' || fate === 'kept' ? fate : 'none');
      } catch (err) {
        console.warn('Abfrage zum iCloud-Original gescheitert:', err);
        setLookup('failed');
      }
    })();
  }, [eventId]);

  return (
    <>
      <AlertDialog.Description className="text-sm text-muted-foreground mb-5">
        {(lookup === 'kept' ? keptDescription : description) + ORIGINAL_HINT[lookup]}
      </AlertDialog.Description>
      <div className="flex justify-end gap-2">
        <AlertDialog.Cancel asChild>
          <button
            type="button"
            disabled={isDeleting}
            className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
          >
            Abbrechen
          </button>
        </AlertDialog.Cancel>
        <AlertDialog.Action asChild>
          <button
            type="button"
            onClick={onDelete}
            disabled={isDeleting || lookup === 'pending'}
            className="px-4 py-2 rounded-md bg-destructive text-destructive-foreground text-sm font-medium hover:bg-destructive/90 transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
          >
            {isDeleting ? 'Wird gelöscht...' : confirmLabel}
          </button>
        </AlertDialog.Action>
      </div>
    </>
  );
}

export function EventModalDialogs({
  isEdit,
  event,
  deleteConfirmOpen,
  onDeleteConfirmOpenChange,
  onDelete,
  isDeleting = false,
  hasBeenSent = false,
  sendDialogOpen,
  onSendDialogOpenChange,
  onSent,
  getSendFocusFallback,
  onStale,
  cancelDialogOpen,
  onCancelDialogOpenChange,
  onCancelled,
  sendStatus,
  eventMemberIds,
  reportIfGone,
}: EventModalDialogsProps) {
  // Title + description + button label switch based on whether the event has
  // already been sent. The cancel-and-delete path also flips the event to
  // CANCELLED and emits METHOD:CANCEL mails -- the user must understand that
  // before clicking the destructive button.
  // Ohne laufenden Sync lässt sich das Löschen eines nie eingeladenen Termins
  // zurücknehmen (UX-13), dann darf der Text nicht „endgültig“ sagen.
  const backendBusy = useBackendBusy();
  // Ohne Ersatzziel: Schließt der Termin-Dialog mit, gibt er selbst den Fokus weiter (D-16).
  const returnFocus = useReturnFocus();
  const dialogTitle = hasBeenSent ? 'Termin absagen und löschen?' : 'Termin löschen?';
  const dialogDescription = hasBeenSent
    ? 'Allen Teilnehmern wird eine Absage-E-Mail (ICS METHOD:CANCEL) gesendet, die iCloud-Kopie wird entfernt und der Termin wird als „Abgesagt" markiert. Diese Aktion kann nicht rückgängig gemacht werden.'
    : backendBusy
      ? 'Der Termin wird dauerhaft gelöscht. Diese Aktion kann nicht rückgängig gemacht werden.'
      : `Der Termin wird gelöscht. Du kannst das ${UNDO_MS / 1000} Sekunden lang rückgängig machen.`;
  // Bleibt das Original, widerspräche die entfernte iCloud-Kopie dem Zusatzsatz.
  const keptDescription = hasBeenSent
    ? 'Allen Teilnehmern wird eine Absage-E-Mail (ICS METHOD:CANCEL) gesendet und der Termin wird als „Abgesagt" markiert. Diese Aktion kann nicht rückgängig gemacht werden.'
    : undefined;
  const confirmLabel = hasBeenSent ? 'Absagen und löschen' : 'Löschen';

  return (
    <>
      {/* Delete confirmation dialog */}
      <AlertDialog.Root open={deleteConfirmOpen} onOpenChange={onDeleteConfirmOpenChange}>
        <AlertDialog.Portal>
          <AlertDialog.Overlay className="fixed inset-0 z-[60] bg-black/50" />
          <AlertDialog.Content
            {...returnFocus}
            className="fixed left-1/2 top-1/2 z-[60] -translate-x-1/2 -translate-y-1/2 w-[440px] rounded-lg border border-border bg-card p-6 shadow-xl"
          >
            <AlertDialog.Title className="text-base font-semibold mb-2">
              {dialogTitle}
            </AlertDialog.Title>
            <DeleteConfirmBody
              key={event?.id}
              eventId={event?.id}
              description={dialogDescription}
              keptDescription={keptDescription}
              confirmLabel={confirmLabel}
              isDeleting={isDeleting}
              onDelete={onDelete}
            />
          </AlertDialog.Content>
        </AlertDialog.Portal>
      </AlertDialog.Root>

      {/* Send invitation dialog */}
      {isEdit && event && (
        <SendDialog
          open={sendDialogOpen}
          onOpenChange={onSendDialogOpenChange}
          event={event}
          onSent={onSent}
          returnFocusFallback={getSendFocusFallback}
          onStale={onStale}
        />
      )}

      {/* Cancel dialog */}
      {isEdit && event && (
        <CancelDialog
          open={cancelDialogOpen}
          onOpenChange={onCancelDialogOpenChange}
          event={event}
          onCancelled={onCancelled}
          sendStatus={sendStatus ?? undefined}
          eventMemberIds={eventMemberIds}
          reportIfGone={reportIfGone}
        />
      )}
    </>
  );
}
