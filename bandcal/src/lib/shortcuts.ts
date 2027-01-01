// UI-01 (D-04/D-08): globale Tastenkuerzel (Strg+N, Strg+S, Strg+1..6) duerfen
// nie an einem offenen Dialog vorbei navigieren oder synchronisieren.
//
// "Dialog offen" wird zur Tastenzeit aus dem DOM entschieden, nicht aus
// React-State (UI-SPEC S3, stale-state). Radix setzt role + data-state selbst
// auf Dialog.Content, AlertDialog.Content und Popover.Content. Das
// MemberDetailPanel ist ein eigenes Overlay (kein Radix) und rendert nur im
// geoeffneten Zustand -- der Marker allein genuegt. DropdownMenu/Select sind
// bewusst nicht enthalten (role="menu"/"listbox").
const OPEN_RADIX_DIALOG_SELECTOR =
  '[role="dialog"][data-state="open"], [role="alertdialog"][data-state="open"]';
export const OPEN_DIALOG_SELECTOR = `${OPEN_RADIX_DIALOG_SELECTOR}, [role="complementary"][aria-label="Mitglied-Details"]`;

export function isAnyDialogOpen(root: ParentNode = document): boolean {
  return root.querySelector(OPEN_DIALOG_SELECTOR) !== null;
}

/** Wie `isAnyDialogOpen`, aber ohne das Mitglied-Detailpanel: Es enthält keine Eingaben. */
export function isInputDialogOpen(root: ParentNode = document): boolean {
  return root.querySelector(OPEN_RADIX_DIALOG_SELECTOR) !== null;
}

const TEXT_FIELD_SELECTOR =
  'textarea, input:not([type]), input:is([type="text"], [type="email"], [type="password"], [type="number"], [type="search"], [type="tel"], [type="url"])';

/**
 * Zeigt WebView2 hier das Textmenü (Kopieren, Einfügen)? Überall sonst enthält das
 * Kontextmenü „Zurück“ und „Aktualisieren“.
 */
export function hasTextContextMenu(e: MouseEvent): boolean {
  const field = e.target instanceof Element ? e.target.closest(TEXT_FIELD_SELECTOR) : null;
  if (field instanceof HTMLInputElement || field instanceof HTMLTextAreaElement) {
    return !field.disabled && !field.readOnly;
  }
  const selection = window.getSelection();
  if (!selection || selection.isCollapsed || selection.rangeCount === 0) return false;
  return [...selection.getRangeAt(0).getClientRects()].some(
    (r) =>
      e.clientX >= r.left && e.clientX <= r.right && e.clientY >= r.top && e.clientY <= r.bottom,
  );
}
