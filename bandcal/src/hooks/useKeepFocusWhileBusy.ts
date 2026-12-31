import { useEffect, useRef } from 'react';

/**
 * Gibt den Fokus zurück, den ein beim Speichern gesperrter Knopf verloren hat.
 *
 * WebView2 nimmt einem gesperrten Knopf den Fokus, er liegt dann auf `body`. Bleibt der Dialog
 * offen (Fehler, Konflikt), stünde die Tastatur sonst wieder am Seitenanfang.
 *
 * @param active `false`, wenn der Dialog schon schließt: Dann übernimmt `useReturnFocus`.
 */
export function useKeepFocusWhileBusy(busy: boolean, active = true): void {
  const focused = useRef<HTMLElement | null>(null);

  useEffect(() => {
    if (busy) {
      // Läuft noch vor dem Fokusverlust, den der Browser erst beim Zeichnen nachholt.
      const current = document.activeElement;
      focused.current = current instanceof HTMLElement ? current : null;
      return;
    }
    const target = focused.current;
    focused.current = null;
    // Nur verlorenen Fokus zurückholen, nie jemandem wegnehmen.
    if (active && document.activeElement === document.body) target?.focus();
  }, [busy, active]);
}
