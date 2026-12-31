import { useState, useRef, useEffect } from 'react';
import { AlertDialog } from 'radix-ui';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import { api, type BandEvent, type EventSendStatus, type SendProgress } from '@/lib/api';
import { useSettings } from '@/hooks/useSettings';
import { showApiError } from '@/lib/errors';
import { useReturnFocus } from '@/hooks/useReturnFocus';
import { sendErrorText } from '@/lib/sendErrors';

interface CancelDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  event: BandEvent;
  onCancelled: () => void;
  /** Sendestatus des Termins (Events-Route: sendStatusMap). Unbekannt = undefined. */
  sendStatus?: EventSendStatus;
  /** Mitglieder-IDs des Termins (Events-Route: memberMap). Unbekannt = undefined. */
  eventMemberIds?: number[];
  /** D-24: Nach gescheiterter Absage. `true`: Termin ist weg, der Aufrufer hat gemeldet. */
  reportIfGone?: () => Promise<boolean>;
  /** Fokusziel, falls der Öffner beim Schließen nicht mehr existiert (D-16). */
  returnFocusFallback?: () => HTMLElement | null;
}

/**
 * Varianten des Modus „Absagen + Mail“ (UI-SPEC S4). `VU` = „unbekannt“: eine
 * Eingabe, ohne die der Dialog über den Sync-Mailweg nichts sagen kann.
 */
type CancelVariant = 'V1a' | 'V1b' | 'V2' | 'V3' | 'VU';

type Tri = 'yes' | 'no' | 'unknown';

export function CancelDialog({
  open,
  onOpenChange,
  event,
  onCancelled,
  sendStatus,
  eventMemberIds,
  reportIfGone,
  returnFocusFallback,
}: CancelDialogProps) {
  const returnFocus = useReturnFocus(returnFocusFallback);
  // [EVT-06 / D-05] Ein Dialog, zwei Modi: Der Termin ist noch nicht abgesagt
  // (Badge-Absage) oder bereits CANCELLED (nur die Absage-Mail nachholen).
  const mode: 'cancel' | 'mailOnly' = event.status === 'CANCELLED' ? 'mailOnly' : 'cancel';
  const { settings } = useSettings();

  // [T-05-33] Der Text darf nie mehr versprechen, als der Code tut, und nie
  // etwas verneinen, was der Code tut. „Unbekannt“ (undefined/null) ist deshalb
  // weder „ja“ noch „nein“: Ein Satz über den Sync-Mailweg erscheint nur, wenn
  // alle Eingaben dafür bekannt sind, sonst gilt der neutrale Text (VU).
  //  - Sendestatus unbekannt (undefined) -> unbekannt, ob eingeladen wurde
  //  - Einstellungen unbekannt (null) -> Sync-Nachholweg unbekannt
  //  - Mitglieder unbekannt (undefined; [] = bekannt leer) -> Nachholweg unbekannt
  // „Nein“ steht fest, sobald EINE bekannte Bedingung fehlt, auch wenn andere
  // Eingaben unbekannt sind (z. B. kein CalDAV: dann gibt es keinen Sync-Weg).
  const smtpConfigured = settings !== null && settings.smtp_host.trim() !== '';
  const smtpMissing = settings !== null && !smtpConfigured;
  // Eingeladen = es existiert eine gesendete Einladung an IRGENDEIN Mitglied
  // (auch an später entfernte oder deaktivierte). Das ist die Bedingung der
  // Absage-Wege (sync.rs: EXISTS REQUEST gesendet; Direktversand: Mitglieder
  // mit gesendetem REQUEST). `recipients` taugt dafür nicht: es listet nur
  // aktuelle aktive Zugewiesene mit ihrer letzten Zeile.
  const invitedKnown = sendStatus !== undefined;
  const notInvited = sendStatus !== undefined && !sendStatus.has_sent_request;
  // Nachholweg Sync = full_sync(notify=true) über den Header-Dialog. Gleiche
  // Normalisierung der Eventtypen wie sync.rs (trim + lowercase), sonst verspräche
  // oder verneinte der Text einen Nachholweg, den das Backend anders entscheidet.
  const catchUpPath: Tri = (() => {
    if (settings !== null) {
      const typeEnabled = settings.enabled_event_types
        .split(',')
        .map((t) => t.trim().toLowerCase())
        .filter(Boolean)
        .includes(event.event_type.trim().toLowerCase());
      if (
        settings.auto_send_mail_on_sync !== 1 ||
        !smtpConfigured ||
        settings.caldav_connected !== 1 ||
        !typeEnabled
      ) {
        return 'no';
      }
    }
    if (eventMemberIds !== undefined && eventMemberIds.length === 0) return 'no';
    return settings === null || eventMemberIds === undefined ? 'unknown' : 'yes';
  })();
  // [EVT-06 / T-05-33] Der Sync holt eine Absage nach, solange bei mindestens
  // einem Nicht-Manager-Mitglied die letzte gesendete Zeile ein REQUEST ist
  // (mail.rs `cancelled_event_owes_cancel_sql`, D-19), ohne Sequenzvergleich.
  // has_pending_update nutzt für abgesagte Termine dieselbe Definition (D-21).
  // Daraus folgt: „Absage an alle gesendet“ ergibt false. Ohne Sendestatus gibt
  // es keine Zusage („unbekannt“). has_sent_request bleibt als Vorbedingung.
  const catchUpPending: Tri =
    sendStatus === undefined
      ? 'unknown'
      : sendStatus.has_sent_request && sendStatus.has_pending_update
        ? 'yes'
        : 'no';
  const variant: CancelVariant =
    mode === 'mailOnly'
      ? catchUpPath === 'no' || catchUpPending === 'no'
        ? 'V1b'
        : catchUpPath === 'yes' && catchUpPending === 'yes'
          ? 'V1a'
          : 'VU'
      : notInvited
        ? 'V3'
        : smtpMissing
          ? 'V2'
          : catchUpPath === 'no'
            ? 'V1b'
            : catchUpPath === 'yes' && invitedKnown
              ? 'V1a'
              : 'VU';
  // Mail-Weg (und damit Absagegrund) nur dort, wo eine Mail ihn tragen kann.
  const canSendMail =
    mode === 'mailOnly' || variant === 'V1a' || variant === 'V1b' || variant === 'VU';

  const [cancelReason, setCancelReason] = useState('');
  const [isCancelling, setIsCancelling] = useState(false);
  const [progress, setProgress] = useState<{
    current: number;
    total: number;
    memberName: string;
  } | null>(null);

  const [liveStatus, setLiveStatus] = useState('');

  const unlistenRef = useRef<(() => void) | null>(null);

  // Reset state on open
  useEffect(() => {
    if (open) {
      setCancelReason('');
      setProgress(null);
      setIsCancelling(false);
      setLiveStatus('');
    }
  }, [open]);

  // Cleanup on unmount
  useEffect(() => {
    return () => {
      if (unlistenRef.current) {
        unlistenRef.current();
        unlistenRef.current = null;
      }
    };
  }, []);

  /**
   * [D-09 / Pitfall 10] Fehler beim Absagen mit Mailversand. Das Backend setzt
   * CANCELLED erst nach dem SMTP-Gate; ein späterer Fehler lässt den Status
   * stehen. Deshalb wird der Status frisch gelesen, bevor irgendetwas über ihn
   * behauptet wird.
   */
  async function reportSendFailure(err: unknown) {
    if (await reportIfGone?.()) return;
    const headline = `Absage fehlgeschlagen: ${typeof err === 'string' ? err : String(err)}`;
    if (mode === 'mailOnly') {
      // Der Termin war schon abgesagt, es gibt nichts über den Status zu sagen.
      toast.error(headline, { duration: Infinity });
      return;
    }
    const fresh = await api.listEvents().catch(() => null);
    const current = fresh?.find((e) => e.id === event.id);
    if (!current) {
      // Status nicht lesbar: keine Aussage darüber, Dialog bleibt offen.
      toast.error(headline, { duration: Infinity });
    } else if (current.status === 'CANCELLED') {
      toast.error(headline, {
        description:
          'Der Termin ist abgesagt. Die Absage-E-Mail lässt sich über „Absage senden“ am Termin nachholen.',
        duration: Infinity,
      });
      onCancelled();
      onOpenChange(false);
    } else {
      toast.error(headline, {
        description: 'Der Termin wurde nicht abgesagt.',
        duration: Infinity,
      });
    }
  }

  async function handleCancel() {
    setIsCancelling(true);
    setProgress({ current: 0, total: 0, memberName: '' });
    setLiveStatus(''); // Reset live-Region

    // [FE-BUG-02 / D-05] Cleanup vorherigen Listener vor Re-Registration
    // (verhindert Listener-Leak bei Retry oder Doppelklick).
    if (unlistenRef.current) {
      unlistenRef.current();
      unlistenRef.current = null;
    }

    const unlisten = await listen<SendProgress>('send_progress', (ev) => {
      const p = ev.payload;
      // [MAIL-10] globaler Bus: Fortschritt fremder Termine ignorieren.
      if (p.event_id !== event.id) return;
      setProgress({ current: p.current, total: p.total, memberName: p.member_name });
    });
    unlistenRef.current = unlisten;

    // Ankündigung: Absage startet (nach Listener-Registrierung, vor API-Call)
    setLiveStatus('Absage startet');

    try {
      const result = await api.sendEventCancel(event.id, cancelReason.trim() || undefined);
      const { succeeded, failed, skipped, errors } = result;
      const total = succeeded + failed;

      if (total === 0 && mode === 'mailOnly') {
        // [IN-01] Im Modus mailOnly war der Termin schon abgesagt: kein „Termin abgesagt.“.
        // skipped > 0 = Empfänger haben die Absage bei der aktuellen Sequenz schon
        // (mail.rs MAIL-06); bei skipped 0 hat niemand eine erhalten, der Satz wäre falsch.
        if (skipped > 0) {
          setLiveStatus('Absage-E-Mail: Alle eingeladenen Mitglieder haben sie bereits erhalten');
          toast.info('Alle eingeladenen Mitglieder haben die Absage bereits erhalten.', {
            duration: 4000,
          });
        } else {
          setLiveStatus('Absage-E-Mail: Keine Absage-E-Mail nötig');
          toast.info('Es war keine Absage-E-Mail nötig.', { duration: 4000 });
        }
      } else if (total === 0) {
        // [MAIL-06 / UI-SPEC S4] weder keine Empfänger noch „alle bereits informiert“ als 0/0 melden.
        setLiveStatus('Absage abgeschlossen: Keine Absage-E-Mail nötig');
        toast.info('Termin abgesagt. Es war keine Absage-E-Mail nötig.', { duration: 4000 });
      } else if (failed === 0) {
        setLiveStatus(`Absage abgeschlossen: ${succeeded} von ${total} erfolgreich`);
        toast.success(`${succeeded}/${total} Absagen gesendet`, { duration: 4000 });
      } else if (succeeded > 0) {
        setLiveStatus(
          `Absage abgeschlossen: ${succeeded} von ${total} erfolgreich, ${failed} fehlgeschlagen`,
        );
        toast.warning(`${succeeded}/${total} Absagen gesendet, ${failed} fehlgeschlagen`, {
          description: sendErrorText(errors),
          duration: Infinity,
        });
      } else {
        setLiveStatus(`Absage fehlgeschlagen: 0 von ${total}`);
        toast.error(`Absage fehlgeschlagen: ${sendErrorText(errors)}`, {
          duration: Infinity,
        });
      }

      // Backend hat den Termin bereits auf CANCELLED gesetzt, bevor Mails
      // verschickt werden — UI muss reconcilen, auch wenn alle Mails fehlschlugen
      // (sonst bleibt Liste/Badge stale).
      onCancelled();
      onOpenChange(false);
    } catch (err) {
      setLiveStatus('Absage fehlgeschlagen');
      await reportSendFailure(err);
    } finally {
      setIsCancelling(false);
      if (unlistenRef.current) {
        unlistenRef.current();
        unlistenRef.current = null;
      }
    }
  }

  /** „Absagen, E-Mail jetzt nicht“ (V1) und „Termin absagen“ (V2/V3): nur der Status, nie eine Mail. */
  async function handleCancelWithoutMail() {
    setIsCancelling(true);
    try {
      await api.updateEventStatus(event.id, 'CANCELLED');
      setLiveStatus('Termin abgesagt');
      toast.success('Termin abgesagt.', { duration: 4000 });
      onCancelled();
      onOpenChange(false);
    } catch (err) {
      // Status bleibt unverändert, Dialog bleibt offen.
      setLiveStatus('Absage fehlgeschlagen');
      if (await reportIfGone?.()) return;
      showApiError(err, 'Termin konnte nicht abgesagt werden');
    } finally {
      setIsCancelling(false);
    }
  }

  function handleClose() {
    if (isCancelling) return;
    onOpenChange(false);
  }

  const progressPercent =
    progress && progress.total > 0 ? Math.round((progress.current / progress.total) * 100) : 0;

  const infoParagraphs = infoParagraphsFor(mode, variant, settings !== null);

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
          {/* aria-live Region — IMMER im DOM (nicht innerhalb von isCancelling), damit SR den Mount-stabilen Container sieht */}
          <div role="status" aria-live="polite" className="sr-only">
            {liveStatus}
          </div>

          <AlertDialog.Title className="text-base font-semibold mb-1">
            {mode === 'cancel' ? 'Termin absagen?' : 'Absage-E-Mail senden'}
          </AlertDialog.Title>

          {/* Die Info-Box liegt in der Description: Screenreader hören die Mail-Folge vor der Entscheidung. */}
          <AlertDialog.Description asChild>
            <div className="text-sm text-muted-foreground mt-2 break-words">
              <p>
                {mode === 'cancel'
                  ? `„${event.title}“ wird auf „Abgesagt“ gesetzt. Das lässt sich nicht rückgängig machen.`
                  : `„${event.title}“ ist bereits abgesagt. Die Absage-E-Mail geht an alle Mitglieder, die für diesen Termin eine Einladung erhalten haben.`}
              </p>
              <div className="mt-4 rounded-md border border-border bg-muted/30 px-4 py-2 space-y-2">
                {infoParagraphs.map((text) => (
                  <p key={text} className="text-xs text-muted-foreground leading-relaxed">
                    {text}
                  </p>
                ))}
              </div>
            </div>
          </AlertDialog.Description>

          <div className="mt-4 space-y-3">
            {/* Reason textarea: nur dort, wo eine Mail den Grund tragen kann */}
            {canSendMail && (
              <div className="space-y-1.5">
                <label htmlFor="cancel-reason" className="text-sm font-medium">
                  Absagegrund{' '}
                  <span className="text-muted-foreground text-xs font-normal">(optional)</span>
                </label>
                <textarea
                  id="cancel-reason"
                  value={cancelReason}
                  onChange={(e) => setCancelReason(e.target.value)}
                  placeholder="z. B. Krankheit, Termin verschoben…"
                  rows={3}
                  disabled={isCancelling}
                  className="w-full rounded-md border border-input bg-transparent px-3 py-2 text-sm placeholder:text-muted-foreground focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px] resize-none disabled:opacity-50"
                />
              </div>
            )}

            {/* Progress */}
            {isCancelling && progress && (
              <div className="space-y-1.5">
                <div
                  role="progressbar"
                  aria-valuemin={0}
                  aria-valuemax={progress.total > 0 ? progress.total : 1}
                  aria-valuenow={progress.current}
                  aria-valuetext={
                    progress.total > 0
                      ? `${progress.current} von ${progress.total} Absagen versendet`
                      : 'Absage wird vorbereitet'
                  }
                  aria-label="Absage-Fortschritt"
                  className="h-2 w-full rounded-full bg-muted overflow-hidden"
                >
                  <div
                    className="h-full rounded-full bg-destructive transition-all duration-300"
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

          {mode === 'cancel' && canSendMail ? (
            // V1a/V1b: drei gestapelte Schaltflächen, die ungefährliche hat den Fokus.
            <div className="mt-6 flex flex-col gap-2">
              <AlertDialog.Action asChild>
                <button
                  type="button"
                  onClick={(e) => {
                    // Radix schließt den Dialog sonst bei jedem Action-Klick: beim Senden
                    // und nach einem Fehler muss er offen bleiben (Pitfall 4).
                    e.preventDefault();
                    void handleCancel();
                  }}
                  disabled={isCancelling}
                  className="w-full px-4 py-2 rounded-md bg-destructive text-destructive-foreground text-sm hover:bg-destructive/90 transition-colors disabled:opacity-50"
                >
                  {isCancelling ? 'Sende…' : 'Absagen und E-Mail senden'}
                </button>
              </AlertDialog.Action>
              <AlertDialog.Action asChild>
                <button
                  type="button"
                  onClick={(e) => {
                    e.preventDefault();
                    void handleCancelWithoutMail();
                  }}
                  disabled={isCancelling}
                  className="w-full px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors disabled:opacity-50"
                >
                  Absagen, E-Mail jetzt nicht
                </button>
              </AlertDialog.Action>
              <AlertDialog.Cancel asChild>
                <button
                  type="button"
                  onClick={handleClose}
                  disabled={isCancelling}
                  className="w-full px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors disabled:opacity-50"
                >
                  Termin behalten
                </button>
              </AlertDialog.Cancel>
            </div>
          ) : (
            // V2/V3 und „Nur Mail“: Reihe, Behalten/Aufschieben links, Hauptaktion rechts.
            <div className="mt-6 flex justify-end gap-2">
              <AlertDialog.Cancel asChild>
                <button
                  type="button"
                  onClick={handleClose}
                  disabled={isCancelling}
                  className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors disabled:opacity-50"
                >
                  {mode === 'cancel' ? 'Termin behalten' : 'Jetzt nicht'}
                </button>
              </AlertDialog.Cancel>
              <AlertDialog.Action asChild>
                <button
                  type="button"
                  onClick={(e) => {
                    e.preventDefault();
                    if (mode === 'mailOnly') void handleCancel();
                    else void handleCancelWithoutMail();
                  }}
                  disabled={isCancelling}
                  className="px-4 py-2 rounded-md bg-destructive text-destructive-foreground text-sm hover:bg-destructive/90 transition-colors disabled:opacity-50"
                >
                  {mode === 'cancel' ? 'Termin absagen' : isCancelling ? 'Sende…' : 'Absage senden'}
                </button>
              </AlertDialog.Action>
            </div>
          )}
        </AlertDialog.Content>
      </AlertDialog.Portal>
    </AlertDialog.Root>
  );
}

/** „Unbekannt“-Texte (VU): weder Zusage noch Verneinung eines späteren Mailwegs. */
const NEUTRAL_CANCEL =
  '„Absagen, E-Mail jetzt nicht“ setzt den Termin nur auf „Abgesagt“. Ob BandCal die Absage-E-Mail später beim Sync verschickt, lässt sich gerade nicht feststellen. Über „Absage senden“ am Termin lässt sie sich bei Bedarf verschicken.';
const NEUTRAL_MAIL_ONLY =
  '„Jetzt nicht“ verschickt keine Absage-E-Mail. Ob BandCal sie später beim Sync nachholt, lässt sich gerade nicht feststellen. Über „Absage senden“ am Termin lässt sie sich bei Bedarf verschicken.';

/** Absätze der Info-Box je Modus und Variante (UI-SPEC S4, wörtlich). */
function infoParagraphsFor(
  mode: 'cancel' | 'mailOnly',
  variant: CancelVariant,
  settingsKnown: boolean,
): string[] {
  if (mode === 'mailOnly') {
    if (variant === 'VU') return [NEUTRAL_MAIL_ONLY];
    return variant === 'V1a'
      ? [
          '„Jetzt nicht“ lässt die Absage-E-Mail ausstehend. Sie geht erst beim nächsten „Synchronisieren & E-Mails senden“ oder über „Absage senden“ am Termin raus.',
        ]
      : [
          '„Jetzt nicht“ lässt die Absage-E-Mail ausstehend. Beim Sync wird sie nicht verschickt, sie lässt sich nur über „Absage senden“ am Termin nachholen.',
        ];
  }
  // [T-05-33] Nie mehr versprechen als der Code tut: Bei unbekannten Einstellungen ist
  // offen, ob der E-Mail-Versand eingerichtet ist, also kein „sofort“.
  const sendNow = settingsKnown
    ? '„Absagen und E-Mail senden“ verschickt die Absage sofort an alle Mitglieder, die für diesen Termin eine Einladung erhalten haben.'
    : '„Absagen und E-Mail senden“ verschickt die Absage an alle Mitglieder, die für diesen Termin eine Einladung erhalten haben, sofern der E-Mail-Versand eingerichtet ist.';
  switch (variant) {
    case 'V1a':
      return [
        sendNow,
        '„Absagen, E-Mail jetzt nicht“ setzt den Termin nur auf „Abgesagt“. Die Absage-E-Mail bleibt ausstehend und geht erst beim nächsten „Synchronisieren & E-Mails senden“ oder über „Absage senden“ am Termin raus.',
      ];
    case 'V1b':
      return [
        sendNow,
        '„Absagen, E-Mail jetzt nicht“ setzt den Termin nur auf „Abgesagt“. Es wird keine Absage-E-Mail verschickt, auch nicht beim Sync. Sie lässt sich nur über „Absage senden“ am Termin nachholen.',
      ];
    case 'VU':
      return [sendNow, NEUTRAL_CANCEL];
    case 'V2':
      return [
        'Der E-Mail-Versand ist nicht eingerichtet. Die Mitglieder erhalten deshalb keine Absage per E-Mail.',
      ];
    case 'V3':
      return [
        'Für diesen Termin wurde noch keine Einladung versendet. Es geht deshalb keine Absage-E-Mail raus.',
      ];
  }
}
