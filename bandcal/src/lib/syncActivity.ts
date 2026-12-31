import { useSyncExternalStore } from 'react';

/**
 * Wann kann das Backend noch arbeiten (D-03, G3)?
 *
 * Beschäftigt ist es, solange ein eigener Vorgang läuft oder seit dem Laden der
 * Oberfläche noch kein `full_sync` zurückgekommen ist: Nach einem Neuladen der
 * Oberfläche kann im Backend noch der alte Lauf arbeiten. Der Autostart-Sync
 * löst den Anfangszustand von selbst auf.
 *
 * Modul-Zustand statt React-Kontext: Er wird auch außerhalb von Komponenten
 * gelesen und braucht in Tests keinen Provider.
 */
const activeWork = new Set<symbol>();
let fullSyncReturned = false;
const listeners = new Set<() => void>();

function emit(): void {
  listeners.forEach((listener) => listener());
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function isBackendBusy(): boolean {
  return activeWork.size > 0 || !fullSyncReturned;
}

export function useBackendBusy(): boolean {
  return useSyncExternalStore(subscribe, isBackendBusy);
}

/** Zählt einen laufenden Vorgang; die Rückgabe gibt ihn frei (mehrfach aufrufbar). */
export function beginBackendWork(): () => void {
  const token = Symbol('backend-work');
  activeWork.add(token);
  emit();
  return () => {
    if (activeWork.delete(token)) emit();
  };
}

/** `ok` false: `full_sync` wurde abgelehnt, im Backend kann noch ein Lauf arbeiten. */
export function markFullSyncReturned(ok: boolean): void {
  fullSyncReturned = ok;
  emit();
}

export function resetSyncActivityForTests(opts?: { idle?: boolean }): void {
  activeWork.clear();
  fullSyncReturned = opts?.idle ?? false;
  emit();
}
