const TOASTER = '[data-sonner-toaster]';

/**
 * `onInteractOutside` für Radix-Dialoge: Klick und Fokus auf eine Meldung gelten nicht als
 * „daneben“, sonst schlösse „Rückgängig“ den Dialog und verwürfe die Eingaben (G9).
 *
 * Radix liefert ein eigenes Ereignis, das echte steht in `detail.originalEvent`.
 */
export function keepOpenForToast(e: Event): void {
  const original = (e as CustomEvent<{ originalEvent?: Event } | null>).detail?.originalEvent;
  const inToaster = [e.target, original?.target].some(
    (target) => target instanceof Element && target.closest(TOASTER) !== null,
  );
  if (inToaster) e.preventDefault();
}
