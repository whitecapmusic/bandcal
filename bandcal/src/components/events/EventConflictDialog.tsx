import { AlertDialog } from 'radix-ui';
import { useReturnFocus } from '@/hooks/useReturnFocus';

interface EventConflictDialogProps {
  open: boolean;
  /** Der Termin ist inzwischen abgesagt: Abgesagt ist endgültig, nur Laden bleibt. */
  cancelled: boolean;
  /** Der neue Stand wird gerade gelesen. */
  loading: boolean;
  onDismiss: () => void;
  onLoad: () => void;
  onKeep: () => void;
}

/** Wahl, wenn der Termin sich während des Bearbeitens geändert hat (D-14). */
export function EventConflictDialog({
  open,
  cancelled,
  loading,
  onDismiss,
  onLoad,
  onKeep,
}: EventConflictDialogProps) {
  // Der Öffner ist beim Öffnen noch gesperrt und verliert dann den Fokus.
  const returnFocus = useReturnFocus(() => document.getElementById('event-title'));

  return (
    <AlertDialog.Root
      open={open}
      onOpenChange={(next) => {
        if (!next && !loading) onDismiss();
      }}
    >
      <AlertDialog.Portal>
        <AlertDialog.Overlay className="fixed inset-0 z-[60] bg-black/50" />
        <AlertDialog.Content
          {...returnFocus}
          className="fixed left-1/2 top-1/2 z-[60] -translate-x-1/2 -translate-y-1/2 w-[440px] rounded-lg border border-border bg-card p-6 shadow-xl"
        >
          <AlertDialog.Title className="text-base font-semibold mb-2">
            Termin wurde geändert
          </AlertDialog.Title>
          <AlertDialog.Description className="text-sm text-muted-foreground mb-5">
            {cancelled
              ? 'Der Termin wurde inzwischen abgesagt.'
              : 'Während du bearbeitet hast, hat sich der Termin geändert, zum Beispiel durch einen Sync. Welcher Stand soll gelten?'}
          </AlertDialog.Description>
          <div className="flex justify-end gap-2">
            <AlertDialog.Cancel asChild>
              <button
                type="button"
                disabled={loading}
                className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors disabled:opacity-50"
              >
                Zurück
              </button>
            </AlertDialog.Cancel>
            {/* Keine `AlertDialog.Action`: Die schlösse sofort, auch wenn das Laden scheitert. */}
            <button
              type="button"
              onClick={onLoad}
              disabled={loading}
              className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors disabled:opacity-50"
            >
              Neuen Stand laden
            </button>
            {!cancelled && (
              <button
                type="button"
                onClick={onKeep}
                disabled={loading}
                className="px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors disabled:opacity-50"
              >
                Meinen behalten
              </button>
            )}
          </div>
        </AlertDialog.Content>
      </AlertDialog.Portal>
    </AlertDialog.Root>
  );
}
