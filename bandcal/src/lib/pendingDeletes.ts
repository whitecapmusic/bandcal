/**
 * Ausstehende Löschungen nie eingeladener Termine (UX-13, D-01 bis D-07).
 *
 * Der Termin wird sofort ausgeblendet, `delete_event` läuft erst nach `UNDO_MS`
 * oder vor dem nächsten Sync (`flushPendingDeletes`). Der Zustand liegt außerhalb
 * der Routen, ein Seitenwechsel ändert nichts.
 *
 * D-05: Von hier geht ausschließlich `delete_event` aus, nie ein Weg, der
 * Absage-Mails verschickt. Das Backend lehnt eingeladene Termine selbst ab.
 */
import { useSyncExternalStore } from 'react';
import { toast } from 'sonner';
import { api, type BandEvent } from '@/lib/api';
import { showApiError } from '@/lib/errors';
import { isBackendBusy } from '@/lib/syncActivity';

export const UNDO_MS = 10_000;

interface PendingDelete {
  id: number;
  uid: string;
  state: 'pending' | 'running' | 'done';
  timer: ReturnType<typeof setTimeout> | undefined;
  /** Ergebnis des begonnenen Löschens; lehnt nie ab. */
  result: Promise<boolean> | undefined;
}

const entries = new Map<number, PendingDelete>();
const listeners = new Set<() => void>();

type EventIdentity = { id: number; uid: string };

export function isEventHidden(event: EventIdentity): boolean {
  return entries.get(event.id)?.uid === event.uid;
}

// Nach jeder Änderung neue Funktionen, damit useMemo in den Seiten greift.
let hiddenByEvent = (event: EventIdentity): boolean => isEventHidden(event);
let hiddenById = (id: number): boolean => entries.has(id);

function emit(): void {
  hiddenByEvent = (event) => isEventHidden(event);
  hiddenById = (id) => entries.has(id);
  listeners.forEach((listener) => listener());
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function useEventHidden(): (event: EventIdentity) => boolean {
  return useSyncExternalStore(subscribe, () => hiddenByEvent);
}

export function useEventIdHidden(): (id: number) => boolean {
  return useSyncExternalStore(subscribe, () => hiddenById);
}

const toastId = (id: number) => `undo-event-${id}`;

/** Beginnt das Löschen. Der Zustand wechselt synchron, ab dann gibt es kein Zurück. */
function start(entry: PendingDelete): Promise<boolean> {
  clearTimeout(entry.timer);
  entry.state = 'running';
  entry.result = (async () => {
    try {
      await api.deleteEvent(entry.id);
      entry.state = 'done';
      emit();
      return true;
    } catch (err) {
      // D-05: Ablehnung macht den Termin wieder sichtbar.
      if (entries.get(entry.id) === entry) entries.delete(entry.id);
      emit();
      showApiError(err, 'Termin konnte nicht gelöscht werden');
      return false;
    }
  })();
  toast.dismiss(toastId(entry.id));
  emit();
  return entry.result;
}

/** false heißt: Jetzt ist kein „Rückgängig“ möglich, der Aufrufer löscht selbst sofort. */
export function scheduleEventDelete(
  event: Pick<BandEvent, 'id' | 'uid' | 'title'>,
): Promise<boolean> {
  const existing = entries.get(event.id);
  if (existing?.uid === event.uid && existing.state !== 'done') return Promise.resolve(true);
  // D-03: Zwischen dieser Prüfung und dem Eintragen darf kein await stehen.
  if (isBackendBusy()) return Promise.resolve(false);
  clearTimeout(existing?.timer);

  const entry: PendingDelete = {
    id: event.id,
    uid: event.uid,
    state: 'pending',
    timer: undefined,
    result: undefined,
  };
  entry.timer = setTimeout(() => void start(entry), UNDO_MS);
  entries.set(event.id, entry);

  // Nur Anzeige: Kein Rückruf von sonner steuert das Löschen.
  toast('Termin gelöscht', {
    id: toastId(event.id),
    duration: Infinity,
    description: `„${event.title}“. Mit Alt+T erreichst du die Meldung per Tastatur.`,
    // G9: bleibt auch über offenen Dialogen bedienbar.
    className: 'pointer-events-auto',
    action: {
      label: 'Rückgängig',
      onClick: () => {
        if (!undoEventDelete(entry.id)) toast.info('Der Termin wird bereits gelöscht.');
      },
    },
  });
  emit();
  return Promise.resolve(true);
}

/** false, sobald das Löschen begonnen hat. */
export function undoEventDelete(id: number): boolean {
  const entry = entries.get(id);
  if (entry?.state !== 'pending') return false;
  clearTimeout(entry.timer);
  entries.delete(id);
  toast.dismiss(toastId(id));
  emit();
  return true;
}

/** Führt alle ausstehenden Löschungen jetzt aus und wartet auf die laufenden. */
export async function flushPendingDeletes(): Promise<{ failed: number }> {
  const results: Promise<boolean>[] = [];
  for (const entry of [...entries.values()]) {
    if (entry.state === 'pending') results.push(start(entry));
    else if (entry.state === 'running' && entry.result) results.push(entry.result);
  }
  const outcomes = await Promise.all(results);
  return { failed: outcomes.filter((ok) => !ok).length };
}

export function resetPendingDeletesForTests(): void {
  entries.forEach((entry) => clearTimeout(entry.timer));
  entries.clear();
  emit();
}
