/**
 * Sprungziel eines Suchtreffers (UX-12). Modul-Zustand wie in `pendingDeletes.ts`,
 * weil einige Seiten in Tests ohne Router laufen.
 */
import { useSyncExternalStore } from 'react';

export interface JumpTarget {
  kind: 'event' | 'blocker';
  id: number;
}

let current: JumpTarget | null = null;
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

/** Jedes Setzen erzeugt ein neues Objekt, damit derselbe Treffer zweimal springt. */
export function setJumpTarget(target: JumpTarget): void {
  current = { ...target };
  emit();
}

export function useJumpTarget(kind: JumpTarget['kind']): JumpTarget | null {
  return useSyncExternalStore(subscribe, () => (current?.kind === kind ? current : null));
}

/** Mit `only` wird nur genau dieses Ziel gelöscht, ein inzwischen neueres bleibt. */
export function clearJumpTarget(only?: JumpTarget): void {
  if (only && current !== only) return;
  current = null;
  emit();
}
