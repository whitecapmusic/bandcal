import { useRef } from 'react';

/**
 * Fokus-Rückgabe für Radix-Dialoge und -Popover ohne `Trigger` (D-22).
 *
 * Deren Content ruft beim Schließen `preventDefault()` und fokussiert den
 * Trigger. Ohne Trigger ist das `null`: Die Standard-Rückgabe ist abgeschaltet
 * und der Fokus landet auf `body`. Beide Handler gehören an das `Content`.
 *
 * @param fallback Ziel, falls der Öffner beim Schließen nicht mehr existiert oder keinen Fokus
 * annimmt (gesperrt).
 */
export function useReturnFocus(fallback?: () => HTMLElement | null) {
  const opener = useRef<HTMLElement | null>(null);

  return {
    // Läuft, bevor der Dialog den Fokus übernimmt: aktiv ist noch der Öffner.
    onOpenAutoFocus: () => {
      const active = document.activeElement;
      opener.current = active instanceof HTMLElement && active !== document.body ? active : null;
    },
    onCloseAutoFocus: (e: Event) => {
      e.preventDefault();
      // Nur verlorenen Fokus zurückholen, nie jemandem wegnehmen.
      if (document.activeElement !== document.body) return;
      const target = opener.current?.isConnected ? opener.current : fallback?.();
      target?.focus();
      // Auf einem gesperrten Knopf wirkt `focus()` nicht.
      if (document.activeElement === document.body) fallback?.()?.focus();
    },
  };
}
