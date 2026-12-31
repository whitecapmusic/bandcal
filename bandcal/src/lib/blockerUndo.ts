/**
 * Meldung mit „Rückgängig“ für gelöschte Sperrtermine (UX-13, D-09).
 * Anders als beim Termin ist schon gelöscht, „Rückgängig“ legt die Original-Zeilen wieder an.
 */
import { toast } from 'sonner';
import { api, type BlockerRow } from '@/lib/api';
import { showApiError } from '@/lib/errors';
import { UNDO_MS } from '@/lib/pendingDeletes';

let deletions = 0;

export function offerBlockerUndo(rows: BlockerRow[], onRestored: () => void): void {
  // Ohne Zeilen lässt sich nichts wiederherstellen, dann bleibt es bei der Bestätigung.
  const count = Array.isArray(rows) ? rows.length : 0;
  const subject = count > 1 ? `${count} Sperrtermine` : 'Sperrtermin';
  if (count === 0) {
    toast.success(`${subject} gelöscht`);
    return;
  }

  // Eigene id je Löschung: Dieselbe Zeile kann nach „Rückgängig“ erneut gelöscht werden.
  const id = `blocker-undo-${++deletions}`;
  let used = false;

  async function restore() {
    try {
      await api.restoreBlockers(rows);
      toast.success(`${subject} wiederhergestellt`);
    } catch (err) {
      // Ohne Kontext: Sonst steckt der Grund aus dem Backend hinter „Details“.
      showApiError(err);
    }
    onRestored();
  }

  toast.success(`${subject} gelöscht`, {
    id,
    duration: UNDO_MS,
    description: 'Mit Alt+T erreichst du die Meldung per Tastatur.',
    // G9: bleibt auch über offenen Dialogen bedienbar.
    className: 'pointer-events-auto',
    action: {
      label: 'Rückgängig',
      onClick: () => {
        if (used) return;
        used = true;
        toast.dismiss(id);
        void restore();
      },
    },
  });
}
