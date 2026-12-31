const TOASTER = '[data-sonner-toaster]';
// Verdeckte (hinter `visibleToasts`) und verschwindende Meldungen bleiben im DOM.
const VISIBLE_TOAST = '[data-sonner-toast]:not([data-visible="false"]):not([data-removed="true"])';

/** Liegt das Zeigerereignis in der Fläche einer sichtbaren Meldung? */
function overToast(e: Event | undefined): boolean {
  if (!e?.type.startsWith('pointer')) return false;
  const { clientX, clientY } = e as PointerEvent;
  return Array.from(document.querySelectorAll(VISIBLE_TOAST)).some((toast) => {
    const { left, top, right, bottom, width, height } = toast.getBoundingClientRect();
    return (
      width > 0 &&
      height > 0 &&
      clientX >= left &&
      clientX <= right &&
      clientY >= top &&
      clientY <= bottom
    );
  });
}

/**
 * `onInteractOutside` für Radix-Dialoge: Klick und Fokus auf eine Meldung gelten nicht als
 * „daneben“, sonst schlösse „Rückgängig“ den Dialog und verwürfe die Eingaben (G9).
 *
 * Über einem modalen Dialog erben Meldungen ohne `pointer-events-auto` das `none` vom `body`:
 * Der echte Klick geht durch sie hindurch und trifft das Overlay. Sie bleiben unklickbar (sonst
 * verwürfe „Einstellungen öffnen“ die Eingaben), deshalb zählt zusätzlich ihre Fläche.
 *
 * Radix liefert ein eigenes Ereignis, das echte steht in `detail.originalEvent`.
 */
export function keepOpenForToast(e: Event): void {
  const original = (e as CustomEvent<{ originalEvent?: Event } | null>).detail?.originalEvent;
  const inToaster = [e.target, original?.target].some(
    (target) => target instanceof Element && target.closest(TOASTER) !== null,
  );
  if (inToaster || overToast(original)) e.preventDefault();
}
