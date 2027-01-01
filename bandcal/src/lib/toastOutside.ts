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

/**
 * Nimmt die Meldungen aus der Fokusfalle modaler Radix-Dialoge. Die holte den Fokus bei Alt+T
 * sofort zurück und markierte dabei den Feldinhalt: „Rückgängig“ war per Tastatur unerreichbar,
 * und das nächste Zeichen ersetzte die Eingabe.
 *
 * Die Falle hört am `document`. Am `body` angehalten, erreichen die Ereignisse React und damit
 * sonner trotzdem.
 *
 * Nach einem Klick in die Meldung, auch auf ihren Text, geht der Fokus dorthin zurück, wo er
 * vorher war. sonner tut das nur, wenn keine weitere Meldung mehr steht. Gibt die Funktion zum
 * Abmelden zurück.
 */
export function exemptToastsFromFocusTrap(): () => void {
  const inToaster = (node: EventTarget | null) =>
    node instanceof Element && node.closest(TOASTER) !== null;
  let origin: EventTarget | null = null;
  const onFocusIn = (e: FocusEvent) => {
    if (!inToaster(e.target)) return;
    e.stopPropagation();
    if (!inToaster(e.relatedTarget)) origin = e.relatedTarget;
  };
  const onFocusOut = (e: FocusEvent) => {
    if (inToaster(e.relatedTarget)) e.stopPropagation();
  };
  // Läuft nach der Aktion selbst: Hat sie den Fokus schon versetzt, bleibt er dort.
  const onClick = (e: MouseEvent) => {
    if (!inToaster(e.target) || !inToaster(document.activeElement)) return;
    // Wer Meldungstext zum Kopieren markiert, verlöre die Markierung an das Feld. Ein Knopfdruck
    // ist davon ausgenommen: Markiert sein kann auch Text anderswo.
    const onButton = e.target instanceof Element && e.target.closest('button') !== null;
    if (!onButton && window.getSelection()?.toString()) return;
    // „Details anzeigen“ per Tastatur (`detail` 0): Die Meldung bleibt stehen, der Nutzer liest weiter.
    const onDisclosure =
      e.target instanceof Element && e.target.closest('[aria-expanded]') !== null;
    if (onDisclosure && e.detail === 0) return;
    if (origin instanceof HTMLElement && origin.isConnected) origin.focus({ preventScroll: true });
  };
  document.body.addEventListener('focusin', onFocusIn);
  document.body.addEventListener('focusout', onFocusOut);
  document.body.addEventListener('click', onClick);
  return () => {
    document.body.removeEventListener('focusin', onFocusIn);
    document.body.removeEventListener('focusout', onFocusOut);
    document.body.removeEventListener('click', onClick);
  };
}
