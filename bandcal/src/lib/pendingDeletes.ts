/**
 * Ausstehende Löschungen nie eingeladener Termine (UX-13, D-01 bis D-07).
 *
 * Der Termin wird sofort ausgeblendet, `delete_event` läuft erst nach `UNDO_MS`
 * oder vor dem nächsten Sync (`flushPendingDeletes`). Der Zustand liegt außerhalb
 * der Routen, ein Seitenwechsel ändert nichts.
 *
 * D-08: Jede ausstehende Löschung steht zusätzlich als Merker im localStorage und
 * wird nach einem Neustart vom ersten Flush ausgeführt, aber nur in derselben
 * Datenbank und nur für den unveränderten Termin.
 *
 * D-05: Von hier geht ausschließlich `delete_event` aus, nie ein Weg, der
 * Absage-Mails verschickt. Das Backend lehnt eingeladene Termine selbst ab.
 */
import { useSyncExternalStore } from 'react';
import { toast } from 'sonner';
import { api, type BandEvent } from '@/lib/api';
import { showApiError } from '@/lib/errors';
import { beginBackendWork, isBackendBusy } from '@/lib/syncActivity';

export const UNDO_MS = 10_000;

/** D-36: Ablehnung von `runAfterPendingDeletes`. */
export const PENDING_DELETE_ABORTED =
  'Ein gelöschter Termin konnte nicht entfernt werden. Es wurde nichts ausgeführt.';

const LS_KEY = 'bandcal-pending-deletes';

/** `dbPath` und `uid` binden den Merker an genau diese Datenbank und diesen Termin. */
interface Marker {
  dbPath: string;
  id: number;
  uid: string;
  title: string;
  sequence: number;
  updatedAt: string;
}

export interface FlushResult {
  /** Löschungen, die abgelehnt oder wegen einer Änderung verworfen wurden. */
  failed: number;
  /** Merker, die sich nicht prüfen ließen; sie bleiben für den nächsten Flush. */
  unreadable: number;
}

/** Wie `FlushResult`, aber mit den betroffenen Merkern. */
interface FlushOutcome {
  failed: number;
  unreadable: Marker[];
  /** Bewertung für 'abort', einmal je Durchgang: erste Ablehnung wegen `unreadable`. */
  firstRefusal?: boolean;
}

interface PendingDelete {
  id: number;
  uid: string;
  state: 'pending' | 'running' | 'done';
  timer: ReturnType<typeof setTimeout> | undefined;
  /** Ergebnis des begonnenen Löschens; lehnt nie ab. */
  result: Promise<boolean> | undefined;
  mark: Marker;
}

const entries = new Map<number, PendingDelete>();
const listeners = new Set<() => void>();

/** Merker ohne Frist in diesem Lauf. null: localStorage noch nicht gelesen. */
let carried: Marker[] | null = null;
let running: Promise<FlushOutcome> | null = null;
/** Nicht prüfbare Merker, wegen denen eine Aktion schon einmal abgelehnt wurde. */
const refused = new WeakSet<Marker>();

function isMarker(value: unknown): value is Marker {
  if (typeof value !== 'object' || value === null) return false;
  const mark = value as Record<string, unknown>;
  return (
    typeof mark.dbPath === 'string' &&
    typeof mark.id === 'number' &&
    typeof mark.uid === 'string' &&
    typeof mark.title === 'string' &&
    typeof mark.sequence === 'number' &&
    typeof mark.updatedAt === 'string'
  );
}

function removeStored(): void {
  try {
    localStorage.removeItem(LS_KEY);
  } catch {
    // Ohne Speicher gibt es auch keinen Merker, der wirken könnte.
  }
}

function readStored(): Marker[] {
  try {
    const raw = localStorage.getItem(LS_KEY);
    if (raw === null) return [];
    const parsed: unknown = JSON.parse(raw);
    if (Array.isArray(parsed) && parsed.every(isMarker)) return parsed;
  } catch {
    // Kaputter Inhalt wird unten entfernt.
  }
  removeStored();
  return [];
}

/** Nur der erste Zugriff liest den localStorage, danach führt der Speicher im Modul. */
function loadCarried(): Marker[] {
  return (carried ??= readStored());
}

/** false: Der Stand ließ sich nicht schreiben. */
function persist(): boolean {
  const own = [...entries.values()].filter((e) => e.state !== 'done').map((e) => e.mark);
  const all = [...loadCarried(), ...own];
  try {
    if (all.length === 0) localStorage.removeItem(LS_KEY);
    else localStorage.setItem(LS_KEY, JSON.stringify(all));
    return true;
  } catch {
    return false;
  }
}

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
      persist();
      emit();
      return true;
    } catch (err) {
      // D-05: Ablehnung macht den Termin wieder sichtbar.
      if (entries.get(entry.id) === entry) entries.delete(entry.id);
      persist();
      emit();
      showApiError(err, 'Termin konnte nicht gelöscht werden');
      return false;
    }
  })();
  toast.dismiss(toastId(entry.id));
  emit();
  return entry.result;
}

function isScheduled(event: EventIdentity): boolean {
  const entry = entries.get(event.id);
  return entry?.uid === event.uid && entry.state !== 'done';
}

/** false heißt: Jetzt ist kein „Rückgängig“ möglich, der Aufrufer löscht selbst sofort. */
export async function scheduleEventDelete(
  event: Pick<BandEvent, 'id' | 'uid' | 'title'>,
): Promise<boolean> {
  if (isScheduled(event)) return true;
  if (isBackendBusy()) return false;

  // Der Stand kommt frisch aus der Datenbank: Das Speichern davor kann ihn geändert haben.
  let dbPath: string;
  let row: BandEvent | undefined;
  try {
    const [info, rows] = await Promise.all([api.getDbPath(), api.listEvents()]);
    dbPath = info.path;
    row = rows.find((r) => r.id === event.id && r.uid === event.uid);
  } catch {
    return false;
  }
  if (!dbPath || !row) return false;

  if (isScheduled(event)) return true;
  // D-03: Zwischen dieser Prüfung und dem Eintragen darf kein await stehen.
  if (isBackendBusy()) return false;

  const entry: PendingDelete = {
    id: event.id,
    uid: event.uid,
    state: 'pending',
    timer: undefined,
    result: undefined,
    mark: {
      dbPath,
      id: row.id,
      uid: row.uid,
      title: row.title,
      sequence: row.sequence,
      updatedAt: row.updated_at,
    },
  };
  const previous = entries.get(event.id);
  const before = loadCarried();
  // Ein älterer Merker desselben Termins würde sonst „Rückgängig“ überleben.
  carried = before.filter((m) => m.dbPath !== dbPath || m.id !== event.id || m.uid !== event.uid);
  entries.set(event.id, entry);
  // D-08: ohne Merker keine Frist, sonst ginge die Löschung beim Schließen verloren.
  if (!persist()) {
    carried = before;
    if (previous) entries.set(event.id, previous);
    else entries.delete(event.id);
    return false;
  }
  clearTimeout(previous?.timer);
  entry.timer = setTimeout(() => void start(entry), UNDO_MS);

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
  return true;
}

/** false, sobald das Löschen begonnen hat. */
export function undoEventDelete(id: number): boolean {
  const entry = entries.get(id);
  if (entry?.state !== 'pending') return false;
  clearTimeout(entry.timer);
  entries.delete(id);
  persist();
  toast.dismiss(toastId(id));
  emit();
  return true;
}

/**
 * Arbeitet die Merker früherer Läufe ab. Gelöscht wird nur, wenn Datenbankpfad,
 * id, uid, Sequenz und Änderungszeit übereinstimmen (D-08).
 */
async function runCarried(
  marks: Marker[],
  results: Promise<boolean>[],
): Promise<{ changed: number; unreadable: Marker[] }> {
  let path = '';
  try {
    path = (await api.getDbPath()).path;
  } catch {
    // Unbekannter Pfad: Die Merker bleiben.
  }
  if (!path) return { changed: 0, unreadable: marks };
  // Merker anderer Datenbanken bleiben liegen.
  const here = marks.filter((m) => m.dbPath === path);
  if (here.length === 0) return { changed: 0, unreadable: [] };

  let rows: Map<number, BandEvent>;
  try {
    rows = new Map((await api.listEvents()).map((r) => [r.id, r]));
  } catch {
    return { changed: 0, unreadable: here };
  }

  let changed = 0;
  for (const mark of here) {
    // Während des Wartens kann der Termin neu gelöscht worden sein.
    if (!loadCarried().includes(mark)) continue;
    carried = loadCarried().filter((m) => m !== mark);
    const row = rows.get(mark.id);
    if (row?.uid !== mark.uid) {
      persist();
      continue;
    }
    if (row.sequence !== mark.sequence || row.updated_at !== mark.updatedAt) {
      persist();
      changed += 1;
      // D-36: zählt als Fehlschlag, damit für diesen Termin keine Einladung rausgeht.
      toast.warning(
        `„${mark.title}“ wurde nicht gelöscht, weil der Termin sich inzwischen geändert hat.`,
        { id: `pending-delete-changed-${mark.id}`, duration: 10000 },
      );
      continue;
    }
    const entry: PendingDelete = {
      id: mark.id,
      uid: mark.uid,
      state: 'pending',
      timer: undefined,
      result: undefined,
      mark,
    };
    entries.set(mark.id, entry);
    results.push(start(entry));
  }
  return { changed, unreadable: [] };
}

async function runFlush(): Promise<FlushOutcome> {
  const results: Promise<boolean>[] = [];
  // Die Löschungen dieses Laufs beginnen vor dem ersten await.
  for (const entry of [...entries.values()]) {
    if (entry.state === 'pending') results.push(start(entry));
    else if (entry.state === 'running' && entry.result) results.push(entry.result);
  }
  const marks = loadCarried();
  // Ohne Merker kein IPC-Aufruf.
  const { changed, unreadable } =
    marks.length > 0 ? await runCarried(marks, results) : { changed: 0, unreadable: [] };
  const outcomes = await Promise.all(results);
  return { failed: changed + outcomes.filter((ok) => !ok).length, unreadable };
}

/** Gleichzeitige Aufrufe teilen sich einen Durchgang. */
function sharedFlush(): Promise<FlushOutcome> {
  running ??= runFlush().finally(() => {
    running = null;
  });
  return running;
}

/**
 * Führt alle ausstehenden Löschungen jetzt aus, auch die aus früheren Läufen (G1),
 * und wartet auf die laufenden. Lehnt nie ab.
 */
export async function flushPendingDeletes(): Promise<FlushResult> {
  const { failed, unreadable } = await sharedFlush();
  return { failed, unreadable: unreadable.length };
}

/** Alle 'abort'-Aufrufe an demselben Durchgang bekommen dieselbe Antwort. */
function isFirstRefusal(outcome: FlushOutcome): boolean {
  if (outcome.firstRefusal === undefined) {
    outcome.firstRefusal = outcome.unreadable.some((m) => !refused.has(m));
    outcome.unreadable.forEach((m) => refused.add(m));
  }
  return outcome.firstRefusal;
}

/**
 * Führt eine Datenbank-Aktion erst nach den ausstehenden Löschungen aus (D-36).
 * Mit 'abort' unterbleibt sie, wenn eine davon scheitert. Ließ sich ein Merker
 * nicht prüfen, verwirft ihn der nächste Versuch und läuft: Sonst ließe sich eine
 * beschädigte Datenbank nie durch eine Sicherung ersetzen, und ein behaltener
 * Merker könnte danach einen Termin aus der Sicherung löschen. Als nächster
 * Versuch zählt nur ein Aufruf, der nach der Ablehnung beginnt, nicht einer, der
 * denselben Durchgang teilt.
 */
export async function runAfterPendingDeletes<T>(
  onFailure: 'abort' | 'proceed',
  action: () => Promise<T>,
): Promise<T> {
  const release = beginBackendWork();
  try {
    const outcome = await sharedFlush();
    if (onFailure === 'abort') {
      const { failed, unreadable } = outcome;
      const firstTime = isFirstRefusal(outcome);
      // Abgelehnt wird mit dem reinen Text, so wie es auch Tauri-Befehle tun.
      // eslint-disable-next-line @typescript-eslint/only-throw-error
      if (failed > 0 || firstTime) throw PENDING_DELETE_ABORTED;
      if (unreadable.length > 0) {
        carried = loadCarried().filter((m) => !unreadable.includes(m));
        persist();
      }
    }
    return await action();
  } finally {
    release();
  }
}

export function resetPendingDeletesForTests(): void {
  entries.forEach((entry) => clearTimeout(entry.timer));
  entries.clear();
  carried = null;
  running = null;
  removeStored();
  emit();
}
