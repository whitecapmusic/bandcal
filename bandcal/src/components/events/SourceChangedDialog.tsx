import { AlertDialog } from 'radix-ui';
import type { SourceConflict } from '@/hooks/useEventForm';
import type { ICloudSource } from '@/lib/api';
import { formatEventWhen } from '@/lib/eventWhen';

interface SourceChangedDialogProps {
  /** null = keine offene Rückfrage. */
  conflict: SourceConflict | null;
  /** Es wird gerade gespeichert. */
  busy: boolean;
  onDismiss: () => void;
  onLoad: () => void;
  onKeep: () => void;
}

/** Was sich gegenüber dem bisher gesehenen Stand geändert hat. */
function changedFields(seen: ICloudSource, current: ICloudSource): string[] {
  const time =
    seen.startAt !== current.startAt ||
    seen.endAt !== current.endAt ||
    seen.allDay !== current.allDay;
  return [
    seen.title !== current.title && 'Titel',
    time && 'Zeit',
    seen.location !== current.location && 'Ort',
    seen.description !== current.description && 'Beschreibung',
  ].filter((name): name is string => name !== false);
}

/** Wahl, wenn sich der iCloud-Termin während des Weiterleitens geändert hat (D-26). */
export function SourceChangedDialog({
  conflict,
  busy,
  onDismiss,
  onLoad,
  onKeep,
}: SourceChangedDialogProps) {
  return (
    <AlertDialog.Root
      open={conflict !== null}
      onOpenChange={(next) => {
        if (!next && !busy) onDismiss();
      }}
    >
      <AlertDialog.Portal>
        <AlertDialog.Overlay className="fixed inset-0 z-[60] bg-black/50" />
        <AlertDialog.Content
          // Immer aufs Titelfeld, nicht zum Öffner: Ob der beim Öffnen noch den Fokus hat, hängt
          // davon ab, wie schnell die Antwort kam.
          onCloseAutoFocus={(e) => {
            e.preventDefault();
            // Nur verlorenen Fokus zurückholen, nie jemandem wegnehmen.
            if (document.activeElement === document.body) {
              document.getElementById('event-title')?.focus();
            }
          }}
          className="fixed left-1/2 top-1/2 z-[60] -translate-x-1/2 -translate-y-1/2 w-[440px] max-h-[90vh] overflow-y-auto rounded-lg border border-border bg-card p-6 shadow-xl"
        >
          <AlertDialog.Title className="text-base font-semibold mb-2">
            iCloud-Termin wurde geändert
          </AlertDialog.Title>
          {conflict && (
            <AlertDialog.Description asChild>
              <div className="text-sm text-muted-foreground mb-5 space-y-3">
                <p>
                  Während das Fenster offen war, hat sich der Termin in iCloud geändert. Welcher
                  Stand soll gelten?
                </p>
                <div className="rounded-md border border-border bg-muted/40 px-3 py-2 break-words">
                  <p className="font-medium text-foreground">{conflict.current.title}</p>
                  <p>
                    {formatEventWhen({
                      start_at: conflict.current.startAt,
                      end_at: conflict.current.endAt,
                      all_day: conflict.current.allDay,
                    })}
                  </p>
                  <p>{conflict.current.location || 'Kein Ort'}</p>
                </div>
                <p>Geändert: {changedFields(conflict.seen, conflict.current).join(', ')}</p>
              </div>
            </AlertDialog.Description>
          )}
          <div className="flex justify-end gap-2">
            <AlertDialog.Cancel asChild>
              <button
                type="button"
                disabled={busy}
                className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors disabled:opacity-50"
              >
                Zurück
              </button>
            </AlertDialog.Cancel>
            {/* Keine `AlertDialog.Action`: Der Hook schließt die Rückfrage selbst. */}
            <button
              type="button"
              onClick={onLoad}
              disabled={busy}
              className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors disabled:opacity-50"
            >
              Neuen Stand laden
            </button>
            <button
              type="button"
              onClick={onKeep}
              disabled={busy}
              className="px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors disabled:opacity-50"
            >
              Meinen behalten
            </button>
          </div>
        </AlertDialog.Content>
      </AlertDialog.Portal>
    </AlertDialog.Root>
  );
}
