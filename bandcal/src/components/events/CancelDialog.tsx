import { useState, useRef, useEffect } from 'react';
import { AlertDialog } from 'radix-ui';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import { api, type BandEvent, type EventSendStatus, type SendProgress } from '@/lib/api';

interface CancelDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  event: BandEvent;
  onCancelled: () => void;
  /** Sendestatus des Termins (Events-Route: sendStatusMap). Unbekannt = undefined. */
  sendStatus?: EventSendStatus;
  /** Mitglieder-IDs des Termins (Events-Route: memberMap). Unbekannt = undefined. */
  eventMemberIds?: number[];
}

export function CancelDialog({ open, onOpenChange, event, onCancelled }: CancelDialogProps) {
  // [EVT-06 / D-05] Ein Dialog, zwei Modi: Der Termin ist noch nicht abgesagt
  // (Badge-Absage) oder bereits CANCELLED (nur die Absage-Mail nachholen).
  const mode: 'cancel' | 'mailOnly' = event.status === 'CANCELLED' ? 'mailOnly' : 'cancel';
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
      const { succeeded, failed, errors } = result;
      const total = succeeded + failed;

      if (total === 0) {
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
          duration: Infinity,
        });
      } else {
        setLiveStatus(`Absage fehlgeschlagen: 0 von ${total}`);
        toast.error(`Absage fehlgeschlagen: ${errors[0] ?? 'Unbekannter Fehler'}`, {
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

  function handleClose() {
    if (isCancelling) return;
    onOpenChange(false);
  }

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
        <AlertDialog.Content className="fixed left-1/2 top-1/2 z-[70] -translate-x-1/2 -translate-y-1/2 w-[440px] max-w-[95vw] rounded-lg border border-border bg-card p-6 shadow-xl">
          {/* aria-live Region — IMMER im DOM (nicht innerhalb von isCancelling), damit SR den Mount-stabilen Container sieht */}
          <div role="status" aria-live="polite" className="sr-only">
            {liveStatus}
          </div>

          <AlertDialog.Title className="text-base font-semibold mb-1">
            {mode === 'cancel' ? 'Termin absagen?' : 'Absage-E-Mail senden'}
          </AlertDialog.Title>

          <AlertDialog.Description className="text-sm text-muted-foreground mt-2 break-words">
            {mode === 'cancel'
              ? `„${event.title}“ wird auf „Abgesagt“ gesetzt. Das lässt sich nicht rückgängig machen.`
              : `„${event.title}“ ist bereits abgesagt. Die Absage-E-Mail geht an alle Mitglieder, die für diesen Termin eine Einladung erhalten haben.`}
          </AlertDialog.Description>

          <div className="mt-4 space-y-3">
            {/* Reason textarea */}
            <div className="space-y-1.5">
              <label htmlFor="cancel-reason" className="text-sm font-medium">
                Absagegrund{' '}
                <span className="text-muted-foreground text-xs font-normal">(optional)</span>
              </label>
              <textarea
                id="cancel-reason"
                value={cancelReason}
                onChange={(e) => setCancelReason(e.target.value)}
                placeholder="z.B. Krankheit, Termin verschoben..."
                rows={3}
                disabled={isCancelling}
                className="w-full rounded-md border border-input bg-transparent px-3 py-2 text-sm placeholder:text-muted-foreground focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px] resize-none disabled:opacity-50"
              />
            </div>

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

          <div className="mt-5 flex justify-end gap-2">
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
                  // Radix schließt den Dialog sonst bei jedem Action-Klick: beim Senden
                  // und nach einem Fehler muss er offen bleiben (Pitfall 4).
                  e.preventDefault();
                  void handleCancel();
                }}
                disabled={isCancelling}
                className="px-4 py-2 rounded-md bg-destructive text-white text-sm font-medium hover:bg-destructive/90 transition-colors disabled:opacity-50"
              >
                {isCancelling
                  ? 'Sende…'
                  : mode === 'cancel'
                    ? 'Absagen und E-Mail senden'
                    : 'Absage senden'}
              </button>
            </AlertDialog.Action>
          </div>
        </AlertDialog.Content>
      </AlertDialog.Portal>
    </AlertDialog.Root>
  );
}
