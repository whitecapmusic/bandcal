/**
 * Meldung mit „Rückgängig“ für gelöschte Sperrtermine (UX-13, D-09).
 * Anders als beim Termin ist schon gelöscht, „Rückgängig“ legt die Original-Zeilen wieder an.
 */
import { toast } from 'sonner';
import { api, type BlockerRow, type RestoreBlockersOutcome } from '@/lib/api';
import { showApiError } from '@/lib/errors';
import { UNDO_MS } from '@/lib/pendingDeletes';

let deletions = 0;

/** D-37: Gezählt wird, was das Backend angelegt hat, nicht was gelöscht wurde. */
function reportRestore(
  { restored, skippedMemberIds }: RestoreBlockersOutcome,
  total: number,
  names: ReadonlyMap<number, string>,
): void {
  if (skippedMemberIds.length === 0) {
    const subject = restored === 1 ? 'Sperrtermin' : `${restored} Sperrtermine`;
    toast.success(`${subject} wiederhergestellt`);
    return;
  }

  const skipped = skippedMemberIds
    .map((memberId) => names.get(memberId) ?? 'ein gelöschtes Mitglied')
    .join(', ');
  const gone =
    skippedMemberIds.length === 1
      ? 'Das Mitglied gibt es nicht mehr.'
      : 'Diese Mitglieder gibt es nicht mehr.';
  toast.warning(`${restored} von ${total} Sperrterminen wiederhergestellt`, {
    description: `Übersprungen: ${skipped}. ${gone}`,
    duration: Infinity,
  });
}

export function offerBlockerUndo(
  rows: BlockerRow[],
  memberNames: ReadonlyMap<number, string>,
  onRestored: () => void,
): void {
  // Ohne Zeilen lässt sich nichts wiederherstellen, dann bleibt es bei der Bestätigung.
  const count = Array.isArray(rows) ? rows.length : 0;
  const subject = count > 1 ? `${count} Sperrtermine` : 'Sperrtermin';
  if (count === 0) {
    toast.success(`${subject} gelöscht`);
    return;
  }

  // Jetzt festhalten: Beim „Rückgängig“ ist ein gelöschtes Mitglied aus der Liste verschwunden,
  // und die Zeilen selbst tragen keinen Namen.
  const names = new Map<number, string>();
  for (const row of rows) {
    const name = memberNames.get(row.member_id);
    if (name !== undefined) names.set(row.member_id, name);
  }

  // Eigene id je Löschung: Dieselbe Zeile kann nach „Rückgängig“ erneut gelöscht werden.
  const id = `blocker-undo-${++deletions}`;
  let used = false;

  async function restore() {
    try {
      reportRestore(await api.restoreBlockers(rows), count, names);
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
