import { useState, useEffect, useLayoutEffect, useRef, useCallback } from 'react';
import { AlertDialog } from 'radix-ui';
import { Send, TriangleAlert } from 'lucide-react';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import {
  api,
  type BandEvent,
  type ConflictMember,
  type EventSendStatus,
  type SendProgress,
} from '@/lib/api';
import { showApiError } from '@/lib/errors';
import { useReturnFocus } from '@/hooks/useReturnFocus';
import { useReloadAfterSync } from '@/hooks/useReloadAfterSync';
import { formatEventWhen } from '@/lib/eventWhen';
import { sendErrorText, STALE_OPEN_AGAIN_TEXT, STALE_TEXT } from '@/lib/sendErrors';

interface SendDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  event: BandEvent;
  onSent: () => void;
  /** Fokusziel, falls der Öffner beim Schließen nicht mehr existiert (D-16). */
  returnFocusFallback?: () => HTMLElement | null;
  /** D-42: `stale`, aber dieser Dialog ist zu oder zeigt einen anderen Termin. */
  onStale?: (eventId: number) => void;
}

const MISSING_TEXT = 'Diesen Termin gibt es nicht mehr.';
const CANCELLED_TEXT = 'Der Termin wurde inzwischen abgesagt.';

/** Was sich gegenüber dem zuletzt gezeigten Stand geändert hat (D-39). */
function changeHintText(before: BandEvent, after: BandEvent): string {
  const changed = [
    before.title !== after.title && 'Titel',
    (before.start_at !== after.start_at ||
      before.end_at !== after.end_at ||
      before.all_day !== after.all_day) &&
      'Zeit',
    (before.location ?? '') !== (after.location ?? '') && 'Ort',
    (before.description ?? '') !== (after.description ?? '') && 'Beschreibung',
    before.status !== after.status && 'Status',
  ].filter(Boolean);
  // Bleibt nichts davon, hat nur die Teilnehmerliste die Sequenz erhöht.
  return `Der Termin hat sich geändert (${changed.join(', ') || 'Teilnehmer'}). Bitte prüfe ihn vor dem Senden.`;
}

/** Nur im offenen Inhalt eingehängt: Geschlossen braucht der Sendedialog keinen Sync-Kontext. */
function ReloadAfterSync({ reload }: { reload: () => Promise<unknown> }) {
  useReloadAfterSync(reload, () => null);
  return null;
}

export function SendDialog({
  open,
  onOpenChange,
  event,
  onSent,
  returnFocusFallback,
  onStale,
}: SendDialogProps) {
  const returnFocus = useReturnFocus(returnFocusFallback);
  const [conflicts, setConflicts] = useState<ConflictMember[]>([]);
  const [sendStatus, setSendStatus] = useState<EventSendStatus | null>(null);
  const [loading, setLoading] = useState(false);

  const [isSending, setIsSending] = useState(false);
  const [progress, setProgress] = useState<{
    current: number;
    total: number;
    memberName: string;
  } | null>(null);

  const [liveStatus, setLiveStatus] = useState('');

  // Zeile aus der Datenbank. `undefined`: noch nicht oder nicht gelesen, `null`: gelöscht.
  const [row, setRow] = useState<BandEvent | null | undefined>(undefined);
  const [changeHint, setChangeHint] = useState<string | null>(null);
  // Nach `stale` darf der alte Stand nicht wieder sendbar werden: gesperrt, bis die Zeile
  // neu gelesen ist.
  const [staleLock, setStaleLock] = useState<'laden' | 'gescheitert' | null>(null);

  const eventRef = useRef(event);
  eventRef.current = event;
  /** Vergleichsstand für den Hinweis. */
  const lastShownRef = useRef(event);
  /** Nur die Antwort des jüngsten Ladens zählt. */
  const loadRunRef = useRef(0);

  // Gezeigt und verschickt wird immer dasselbe Objekt (D-39). Das übergebene ist nur der
  // Ersatz, wenn die Datenbank nicht gelesen werden konnte.
  const missing = row === null;
  const shown = row && row.id === event.id ? row : event;
  const cancelled = shown.status === 'CANCELLED';

  const unlistenRef = useRef<(() => void) | null>(null);

  // Termin, für den dieser Dialog gerade offen ist. „Erneut senden“ aus einer stehenden
  // Meldung läuft auch dann noch, wenn er längst zu ist oder ein anderer offen steht.
  const shownEventIdRef = useRef<number | null>(null);
  useLayoutEffect(() => {
    shownEventIdRef.current = open ? event.id : null;
    return () => {
      shownEventIdRef.current = null;
    };
  }, [open, event.id]);

  /** Liest Zeile, Konflikte und Versandstand. Beim Öffnen und nach jedem Sync-Ende. */
  const load = useCallback(async () => {
    const target = eventRef.current;
    const run = ++loadRunRef.current;
    // Einzeln ausgewertet: Für einen gelöschten Termin lehnt die Konfliktprüfung ab, und
    // trotzdem muss „gibt es nicht mehr“ erscheinen.
    const [rows, details] = await Promise.allSettled([
      api.listEvents(),
      Promise.all([api.checkSendConflicts(target.id), api.getEventSendStatus(target.id)]),
    ]);
    if (run !== loadRunRef.current) return;
    setLoading(false);

    const found =
      rows.status === 'fulfilled'
        ? (rows.value.find((r) => r.id === target.id && r.uid === target.uid) ?? null)
        : undefined;
    if (details.status === 'fulfilled') {
      setConflicts(details.value[0]);
      setSendStatus(details.value[1]);
    }
    // Scheitert das Nachladen, bleibt der zuletzt gezeigte Stand stehen.
    if (found !== undefined) {
      setRow(found);
      setStaleLock(null);
    } else {
      setStaleLock((lock) => lock && 'gescheitert');
    }
    if (found) {
      if (found.sequence !== lastShownRef.current.sequence) {
        const hint = changeHintText(lastShownRef.current, found);
        setChangeHint(hint);
        setLiveStatus(hint);
      }
      lastShownRef.current = found;
      if (found.status === 'CANCELLED') setLiveStatus(CANCELLED_TEXT);
    } else if (found === null) {
      setLiveStatus(MISSING_TEXT);
    }

    const failure = [rows, details].find((r) => r.status === 'rejected');
    if (failure && found !== null) {
      showApiError(failure.reason, 'Sende-Dialog konnte nicht geladen werden');
    }
  }, []);

  useEffect(() => {
    if (!open) return;

    setConflicts([]);
    setSendStatus(null);
    setProgress(null);
    setIsSending(false);
    setRow(undefined);
    setChangeHint(null);
    setStaleLock(null);
    setLiveStatus('');
    setLoading(true);
    lastShownRef.current = eventRef.current;
    void load();

    return () => {
      loadRunRef.current += 1;
    };
  }, [open, event.id, load]);

  // Cleanup unlisten on unmount
  useEffect(() => {
    return () => {
      if (unlistenRef.current) {
        unlistenRef.current();
        unlistenRef.current = null;
      }
    };
  }, []);

  async function retrySend() {
    await handleSend();
  }

  function reloadAfterStale() {
    setStaleLock('laden');
    void load();
  }

  /** D-39: Das Backend hat nichts gesendet, der Nutzer muss den neuen Stand bestätigen. */
  function handleStale(target: BandEvent) {
    if (shownEventIdRef.current !== target.id) {
      if (onStale) onStale(target.id);
      else toast.warning(STALE_OPEN_AGAIN_TEXT, { duration: Infinity });
      return;
    }
    // Der Hinweis nennt, was sich seit dem abgeschickten Stand geändert hat.
    lastShownRef.current = target;
    setLiveStatus(STALE_TEXT);
    reloadAfterStale();
  }

  // G-09-1: has_pending_update heißt "Termin schuldet Mail", auch bei nie versendeten
  // Terminen. "Erneut senden" gilt nur, wenn schon einmal eine Einladung rausging.
  const isUpdate =
    (sendStatus?.has_sent_request ?? false) && (sendStatus?.has_pending_update ?? false);
  // IN-03: reine Absage-Schuld an ausgetragene Mitglieder, alle aktuellen Mitglieder haben den
  // Stand (has_pending_member kommt aus pending_member_sql). Der Dialog öffnet für abgesagte
  // Termine nie (EventModal, EventDetailPopup); die Kopplung an den Status ist defensiv.
  const cancelOnly = isUpdate && sendStatus?.has_pending_member === false && !cancelled;

  async function handleSend() {
    // Der Stand beim Klick: Lädt während des Versands etwas nach, ändert das den Auftrag nicht.
    const target = shown;
    // „Erneut senden“ aus einer stehenden Meldung läuft auch bei geschlossenem oder fremdem
    // Dialog. Dessen Anzeige gehört dann nicht zu diesem Versand.
    const isShown = () => shownEventIdRef.current === target.id;
    const announce = (text: string) => {
      if (isShown()) setLiveStatus(text);
    };
    const startedHere = isShown();

    if (startedHere) {
      setChangeHint(null);
      setIsSending(true);
      setProgress({ current: 0, total: 0, memberName: '' });
      setLiveStatus(''); // Reset live-Region

      // [FE-BUG-02 / D-05] Cleanup vorherigen Listener vor Re-Registration
      // (verhindert Listener-Leak bei Retry via Toast-Action oder Doppelklick).
      if (unlistenRef.current) {
        unlistenRef.current();
        unlistenRef.current = null;
      }

      // Register Tauri event listener for send progress
      unlistenRef.current = await listen<SendProgress>('send_progress', (ev) => {
        const p = ev.payload;
        // [MAIL-10] send_progress ist ein globaler Bus: Fortschritt fremder
        // Termine (z.B. Mail-Phase von full_sync) darf diesen Dialog nicht bewegen.
        if (p.event_id !== target.id) return;
        setProgress({ current: p.current, total: p.total, memberName: p.member_name });
      });
    }

    // Ankündigung: Versand startet (nach Listener-Registrierung, vor API-Call)
    const currentRecipientCount = sendStatus?.recipients.length ?? recipientCount;
    announce(
      cancelOnly
        ? 'Versand startet: offene Absagen'
        : `Versand startet, ${currentRecipientCount} Empfänger`,
    );

    let apiSucceeded = false;
    try {
      const result = await api.sendEventInvitation(target.id, target.sequence);
      // Vor jeder Zahlenauswertung: Bei `stale` sind alle Zähler 0.
      if (result.stale) {
        handleStale(target);
        return;
      }
      const { succeeded, failed, skipped, errors } = result;
      const total = succeeded + failed;

      if (total === 0 && skipped > 0) {
        // [MAIL-06 / UI-SPEC S6] Alle Empfänger hatten den Stand schon: nichts versendet.
        announce('Versand abgeschlossen: Alle Einladungen bereits aktuell');
        toast.info('Alle Einladungen bereits aktuell', {
          description:
            'Alle Empfänger haben den aktuellen Stand schon erhalten. Es wurde keine E-Mail versendet.',
          duration: 4000,
        });
      } else if (total === 0) {
        // Kein Empfänger und nichts übersprungen: darf nicht „bereits aktuell“ behaupten.
        announce('Versand abgeschlossen: Keine Empfänger');
        toast.info('Keine Empfänger. Es wurde keine E-Mail versendet.', { duration: 4000 });
      } else if (failed === 0) {
        announce(`Versand abgeschlossen: ${succeeded} von ${total} erfolgreich`);
        toast.success(`${succeeded}/${total} ${cancelOnly ? 'Absagen' : 'Einladungen'} gesendet`, {
          ...(skipped > 0 ? { description: `${skipped} bereits aktuell, übersprungen` } : {}),
          duration: 4000,
        });
      } else if (succeeded > 0) {
        announce(
          `Versand abgeschlossen: ${succeeded} von ${total} erfolgreich, ${failed} fehlgeschlagen`,
        );
        toast.warning(`${succeeded}/${total} gesendet, ${failed} fehlgeschlagen`, {
          description: sendErrorText(errors),
          duration: Infinity,
          action: {
            label: 'Erneut senden',
            onClick: () => void retrySend(),
          },
        });
      } else {
        announce(`Versand fehlgeschlagen: 0 von ${total}`);
        toast.error(`Versand fehlgeschlagen: ${sendErrorText(errors)}`, {
          duration: Infinity,
        });
      }

      apiSucceeded = true;
    } catch (err) {
      announce('Versand fehlgeschlagen');
      toast.error(`Versand fehlgeschlagen: ${typeof err === 'string' ? err : String(err)}`, {
        duration: Infinity,
      });
      // Inzwischen abgesagte oder gelöschte Termine lehnt das Backend mit einem Fehler ab, nicht mit
      // `stale`. Ohne Nachladen bliebe der alte Stand samt bedienbarem „Senden“ stehen.
      if (isShown()) void load();
    } finally {
      if (startedHere) {
        setIsSending(false);
        if (unlistenRef.current) {
          unlistenRef.current();
          unlistenRef.current = null;
        }
      }
    }

    // [send-status-refresh-chain / D-01] onSent() IMMER nach erfolgreichem
    // Backend-Call aufrufen — auch bei succeeded === 0. Grund: das Backend
    // kann Empfaenger via per-member Duplicate-Guard (mail.rs:1129-1149)
    // ueberspringen, wenn bereits an der aktuellen Sequenz gesendet wurde.
    // In diesem Fall ist succeeded=0, aber der Backend-Status koennte sich
    // dennoch geaendert haben — onSent() refresht sendStatusMap.
    //
    // Callbacks AUSSERHALB des try/catch (FE-B02 / LOW-002): eine Exception
    // im Caller-Handler darf nicht als Versand-Fehler gemeldet werden.
    if (apiSucceeded) {
      const own = shownEventIdRef.current === target.id;
      onSent();
      if (own) onOpenChange(false);
    }
  }

  function handleClose() {
    if (isSending) return;
    if (unlistenRef.current) {
      unlistenRef.current();
      unlistenRef.current = null;
    }
    onOpenChange(false);
  }

  const failedRecipients = sendStatus?.recipients.filter((r) => r.status === 'failed') ?? [];

  // Count non-manager recipients from sendStatus if available, otherwise show all
  const recipientCount = sendStatus?.recipients.length ?? 0;

  const progressPercent =
    progress && progress.total > 0 ? Math.round((progress.current / progress.total) * 100) : 0;

  return (
    <AlertDialog.Root
      open={open}
      onOpenChange={(val) => {
        if (!val) handleClose();
      }}
    >
      <AlertDialog.Portal>
        <AlertDialog.Overlay className="fixed inset-0 z-[70] bg-black/50" />
        <AlertDialog.Content
          {...returnFocus}
          className="fixed left-1/2 top-1/2 z-[70] -translate-x-1/2 -translate-y-1/2 w-[440px] max-w-[95vw] rounded-lg border border-border bg-card p-6 shadow-xl"
        >
          {/* aria-live Region — IMMER im DOM (nicht innerhalb von isSending), damit SR den Mount-stabilen Container sieht */}
          <div role="status" aria-live="polite" className="sr-only">
            {liveStatus}
          </div>

          <AlertDialog.Title className="text-base font-semibold mb-1">
            {cancelOnly
              ? 'Offene Absage senden'
              : isUpdate
                ? 'Einladung erneut senden'
                : 'Einladung senden'}
          </AlertDialog.Title>

          <AlertDialog.Description className="text-sm text-muted-foreground mt-2">
            {cancelOnly
              ? 'Versende die Absage mit ICS-Anhang an ausgetragene Mitglieder.'
              : 'Versende E-Mail-Einladungen mit ICS-Anhang an die ausgewählten Mitglieder.'}
          </AlertDialog.Description>

          <ReloadAfterSync reload={load} />

          {loading ? (
            <p className="text-sm text-muted-foreground mt-3">Lade...</p>
          ) : missing ? (
            <p className="text-sm text-destructive mt-3">{MISSING_TEXT}</p>
          ) : (
            <div className="mt-3 space-y-3">
              {/* Event info */}
              <div>
                <p className="text-sm font-semibold">{shown.title}</p>
                <p className="text-xs text-muted-foreground mt-0.5">{formatEventWhen(shown)}</p>
                <p className="text-xs text-muted-foreground break-words">
                  Ort: {shown.location?.trim() || 'nicht angegeben'}
                </p>
                {/* Im Absage-Fall werden alle aktuellen Mitglieder übersprungen; ihre Zahl
                    neben "Offene Absage senden" wäre falsch, die Zahl der Absage-Empfänger
                    liefert das Backend nicht (Gegencheck 261213-0ki). */}
                {!cancelOnly && (
                  <p className="text-xs text-muted-foreground">{recipientCount} Empfänger</p>
                )}
              </div>

              {cancelled && <p className="text-xs text-destructive">{CANCELLED_TEXT}</p>}

              {/* Seit dem zuletzt gezeigten Stand geändert (D-39) */}
              {changeHint && !cancelled && (
                <p className="text-xs font-medium text-amber-700 dark:text-amber-200">
                  {changeHint}
                </p>
              )}

              {staleLock === 'gescheitert' && (
                <div className="flex items-center justify-between gap-2">
                  <p className="text-xs text-destructive">{STALE_TEXT}</p>
                  <button
                    type="button"
                    onClick={reloadAfterStale}
                    className="flex-shrink-0 px-3 py-1 rounded-md border border-border text-xs hover:bg-muted transition-colors"
                  >
                    Neu laden
                  </button>
                </div>
              )}

              {/* Conflict warning */}
              {conflicts.length > 0 && (
                <div className="flex items-start gap-2 rounded-md border border-amber-400 bg-amber-50 px-3 py-2 text-amber-800 dark:bg-amber-900/20 dark:border-amber-600 dark:text-amber-200">
                  <TriangleAlert size={15} className="mt-0.5 flex-shrink-0" />
                  <p className="text-xs leading-snug">
                    <span className="font-medium">Warnung:</span>{' '}
                    {conflicts.map((c) => c.name).join(', ')} haben Sperrterminkonflikte
                  </p>
                </div>
              )}

              {/* Pending update info */}
              {isUpdate && (
                <p className="text-xs text-muted-foreground">
                  {cancelOnly
                    ? 'Alle aktuellen Mitglieder haben den aktuellen Stand. Offen ist nur noch die Absage an ausgetragene Mitglieder.'
                    : 'Noch nicht alle Mitglieder haben den aktuellen Stand erhalten'}
                </p>
              )}

              {/* Failed recipients retry info */}
              {failedRecipients.length > 0 && !isSending && (
                <p className="text-xs text-destructive">
                  {failedRecipients.length} fehlgeschlagen — erneut senden?
                </p>
              )}

              {/* Send progress */}
              {isSending && progress && (
                <div className="space-y-1.5">
                  <div
                    role="progressbar"
                    aria-valuemin={0}
                    aria-valuemax={progress.total > 0 ? progress.total : 1}
                    aria-valuenow={progress.current}
                    aria-label="Versand-Fortschritt"
                    className="h-2 w-full rounded-full bg-muted overflow-hidden"
                  >
                    <div
                      className="h-full rounded-full bg-primary transition-all duration-300"
                      style={{ width: `${progressPercent}%` }}
                    />
                  </div>
                  <p className="text-xs text-muted-foreground">
                    {progress.total === 0 ? (
                      'Wird vorbereitet…'
                    ) : (
                      <>
                        {progress.current}/{progress.total} gesendet
                        {progress.memberName ? ` — ${progress.memberName}` : ''}
                      </>
                    )}
                  </p>
                </div>
              )}
            </div>
          )}

          {/* Actions */}
          <div className="mt-5 flex justify-end gap-2">
            <AlertDialog.Cancel asChild>
              <button
                type="button"
                onClick={handleClose}
                disabled={isSending}
                className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors disabled:opacity-50"
              >
                Abbrechen
              </button>
            </AlertDialog.Cancel>
            <button
              type="button"
              onClick={() => void handleSend()}
              disabled={isSending || loading || missing || cancelled || staleLock !== null}
              className="inline-flex items-center gap-2 px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors disabled:opacity-50"
            >
              <Send size={14} />
              {isSending ? 'Sende...' : 'Senden'}
            </button>
          </div>
        </AlertDialog.Content>
      </AlertDialog.Portal>
    </AlertDialog.Root>
  );
}
