import { AlertDialog } from 'radix-ui';
import { SendDialog } from './SendDialog';
import { CancelDialog } from './CancelDialog';
import type { BandEvent } from '@/lib/api';

interface EventModalDialogsProps {
  isEdit: boolean;
  event?: BandEvent | null;
  deleteConfirmOpen: boolean;
  onDeleteConfirmOpenChange: (open: boolean) => void;
  onDelete: () => Promise<void>;
  sendDialogOpen: boolean;
  onSendDialogOpenChange: (open: boolean) => void;
  onSent: () => void;
  cancelDialogOpen: boolean;
  onCancelDialogOpenChange: (open: boolean) => void;
  onCancelled: () => void;
}

export function EventModalDialogs({
  isEdit,
  event,
  deleteConfirmOpen,
  onDeleteConfirmOpenChange,
  onDelete,
  sendDialogOpen,
  onSendDialogOpenChange,
  onSent,
  cancelDialogOpen,
  onCancelDialogOpenChange,
  onCancelled,
}: EventModalDialogsProps) {
  return (
    <>
      {/* Delete confirmation dialog */}
      <AlertDialog.Root open={deleteConfirmOpen} onOpenChange={onDeleteConfirmOpenChange}>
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
                  onClick={onDelete}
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
          onOpenChange={onSendDialogOpenChange}
          event={event}
          onSent={onSent}
        />
      )}

      {/* Cancel dialog */}
      {isEdit && event && (
        <CancelDialog
          open={cancelDialogOpen}
          onOpenChange={onCancelDialogOpenChange}
          event={event}
          onCancelled={onCancelled}
        />
      )}
    </>
  );
}
