// UI-01 (D-04/D-08): globale Tastenkuerzel (Ctrl+N, Ctrl+S, Ctrl+1..6) duerfen
// nie an einem offenen Dialog vorbei navigieren oder synchronisieren.
//
// "Dialog offen" wird zur Tastenzeit aus dem DOM entschieden, nicht aus
// React-State (UI-SPEC S3, stale-state). Radix setzt role + data-state selbst
// auf Dialog.Content, AlertDialog.Content und Popover.Content. Das
// MemberDetailPanel ist ein eigenes Overlay (kein Radix) und rendert nur im
// geoeffneten Zustand -- der Marker allein genuegt. DropdownMenu/Select sind
// bewusst nicht enthalten (role="menu"/"listbox").
export const OPEN_DIALOG_SELECTOR =
  '[role="dialog"][data-state="open"], [role="alertdialog"][data-state="open"], [role="complementary"][aria-label="Mitglied-Details"]';

export function isAnyDialogOpen(root: ParentNode = document): boolean {
  return root.querySelector(OPEN_DIALOG_SELECTOR) !== null;
}
