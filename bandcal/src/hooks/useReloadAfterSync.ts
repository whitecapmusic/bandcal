import { useEffect, useRef } from 'react';
import { useSyncState } from '@/hooks/useSyncState';

/** Offene Popups, Menüs und Dialoge. Fokus außerhalb davon würde sie schließen. */
const OPEN_LAYERS = '[role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"]';

/** Läuft im zweiten Frame, also nach dem React-Commit der neuen Daten. */
function afterCommit(run: () => void) {
  requestAnimationFrame(() => {
    requestAnimationFrame(run);
  });
}

/**
 * Führt `reload` aus. Nimmt es dabei das fokussierte Element weg, geht der Fokus in das
 * offene Popup, sonst an `getFallback`. Lag er auf `body`, springt nichts.
 */
export async function reloadKeepingFocus(
  reload: () => Promise<unknown>,
  getFallback: () => HTMLElement | null,
): Promise<void> {
  // `body` bleibt immer eingehängt, die Prüfung unten greift dort also nie.
  const focused = document.activeElement;
  await reload();
  afterCommit(() => {
    if (!focused || focused.isConnected || document.activeElement !== document.body) return;
    const layers = document.querySelectorAll<HTMLElement>(OPEN_LAYERS);
    (layers[layers.length - 1] ?? getFallback())?.focus();
  });
}

/**
 * Führt `reload` nach dem Speichern aus. Anders als `reloadKeepingFocus` zählt der Fokus davor
 * nicht: Er lag auf `body`, weil der Speicherknopf gesperrt war. Ist noch ein Dialog offen,
 * gibt dessen `useReturnFocus` den Fokus zurück.
 */
export async function reloadThenRestoreFocus(
  reload: () => Promise<unknown>,
  getTarget: () => HTMLElement | null,
): Promise<void> {
  await reload();
  afterCommit(() => {
    if (document.activeElement !== document.body || document.querySelector(OPEN_LAYERS)) return;
    getTarget()?.focus();
  });
}

/**
 * Lädt nach jedem Sync-Ende neu, auch nach Abbruch oder Fehler. Das erste Laden beim
 * Einhängen bleibt Sache des Aufrufers.
 */
export function useReloadAfterSync(
  reload: () => Promise<unknown>,
  getFallback: () => HTMLElement | null,
): void {
  const { isSyncing } = useSyncState();
  const wasSyncingRef = useRef(isSyncing);
  const latest = useRef({ reload, getFallback });
  latest.current = { reload, getFallback };

  useEffect(() => {
    if (wasSyncingRef.current && !isSyncing) {
      void reloadKeepingFocus(latest.current.reload, () => latest.current.getFallback());
    }
    wasSyncingRef.current = isSyncing;
  }, [isSyncing]);
}
