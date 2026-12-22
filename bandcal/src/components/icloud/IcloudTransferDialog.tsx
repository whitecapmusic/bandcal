import { useCallback, useEffect, useRef, useState } from 'react';
import { AlertDialog } from 'radix-ui';
import { Loader2, X } from 'lucide-react';
import { toast } from 'sonner';
import { useSettings } from '@/hooks/useSettings';
import { api, type IcloudTransferQuestion } from '@/lib/api';

const SECONDARY_BUTTON =
  'px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors disabled:opacity-50';

function questionText(count: number): string {
  return count === 1
    ? '1 früher weitergeleiteter Termin stammt aus dem Kalender des alten Kontos und fehlt im neuen. Soll er übertragen werden? In BandCal bleibt er in jedem Fall erhalten.'
    : `${count} früher weitergeleitete Termine stammen aus dem Kalender des alten Kontos und fehlen im neuen. Sollen sie übertragen werden? In BandCal bleiben sie in jedem Fall erhalten.`;
}

/**
 * D-32: Rückfrage nach einem iCloud-Kontowechsel. Gefragt wird beim App-Start
 * und sobald sich Verbindung oder Kalender ändern. Gespeichert wird nur eine
 * ausdrückliche Antwort; wer den Dialog schließt, wird später erneut gefragt.
 * `account` dient allein der Antwort und wird nirgends angezeigt.
 */
export function IcloudTransferDialog() {
  const { settings } = useSettings();
  const connected = settings?.caldav_connected === 1;
  const calendarName = settings?.caldav_calendar_name ?? '';

  const [question, setQuestion] = useState<IcloudTransferQuestion | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [isSaving, setIsSaving] = useState(false);
  // Sperrt schon den zweiten Klick vor dem nächsten Rendern.
  const savingRef = useRef(false);
  // Nur das Ergebnis der jüngsten Abfrage darf den Stand ändern.
  const requestRef = useRef(0);

  // Ein Fehlschlag ändert nichts: Er heißt nicht "keine Frage", der nächste
  // Auslöser oder App-Start fragt erneut.
  const loadQuestion = useCallback(async (apply: (next: IcloudTransferQuestion | null) => void) => {
    const request = ++requestRef.current;
    try {
      const next = await api.getIcloudTransferQuestion();
      if (request === requestRef.current) apply(next);
    } catch {
      // siehe oben
    }
  }, []);

  useEffect(() => {
    if (!connected) return;
    void loadQuestion((next) => {
      setQuestion(next);
      setError(null);
    });
    return () => {
      // Beim Trennen oder Wechsel gilt die alte Frage nicht mehr.
      requestRef.current += 1;
      setQuestion(null);
      setError(null);
    };
  }, [connected, calendarName, loadQuestion]);

  async function answer(allow: boolean) {
    if (!question || savingRef.current) return;
    savingRef.current = true;
    setIsSaving(true);
    setError(null);
    try {
      await api.answerIcloudTransfer(question.account, allow);
      setQuestion(null);
      if (allow) {
        toast.success(
          question.count === 1
            ? 'Der Termin wird beim nächsten Sync übertragen'
            : 'Die Termine werden beim nächsten Sync übertragen',
          { duration: 5000 },
        );
      }
    } catch (err) {
      setError(typeof err === 'string' ? err : 'Die Antwort konnte nicht gespeichert werden');
      // Das Backend lehnt ab, wenn sich die Verbindung geändert hat. Dann
      // braucht der nächste Versuch das Konto aus einer neuen Frage.
      await loadQuestion((next) => {
        if (next) setQuestion(next);
      });
    } finally {
      savingRef.current = false;
      setIsSaving(false);
    }
  }

  function dismiss() {
    if (savingRef.current) return;
    setQuestion(null);
    setError(null);
  }

  if (!question) return null;

  return (
    <AlertDialog.Root
      open
      onOpenChange={(open) => {
        if (!open) dismiss();
      }}
    >
      <AlertDialog.Portal>
        <AlertDialog.Overlay className="fixed inset-0 z-[70] bg-black/50" />
        <AlertDialog.Content className="fixed left-1/2 top-1/2 z-[70] -translate-x-1/2 -translate-y-1/2 w-[460px] max-w-[95vw] rounded-lg border border-border bg-card p-6 shadow-xl">
          <button
            type="button"
            onClick={dismiss}
            disabled={isSaving}
            aria-label="Schließen"
            className="absolute right-3 top-3 rounded-md p-1 text-muted-foreground hover:bg-muted hover:text-foreground transition-colors disabled:opacity-50"
          >
            <X size={16} />
          </button>
          <AlertDialog.Title className="pr-8 text-base font-semibold mb-1">
            Termine in den neuen Kalender übertragen?
          </AlertDialog.Title>
          <AlertDialog.Description className="text-sm text-muted-foreground mt-2">
            Du bist jetzt mit einem anderen iCloud-Konto verbunden. {questionText(question.count)}
          </AlertDialog.Description>

          {error && (
            <p role="alert" className="mt-3 text-sm text-red-600 dark:text-red-400 break-words">
              {error}
            </p>
          )}

          <div className="mt-5 flex flex-wrap justify-end gap-2">
            <AlertDialog.Cancel asChild>
              <button type="button" disabled={isSaving} className={SECONDARY_BUTTON}>
                Später entscheiden
              </button>
            </AlertDialog.Cancel>
            <button
              type="button"
              onClick={() => void answer(false)}
              disabled={isSaving}
              className={SECONDARY_BUTTON}
            >
              Nicht übertragen
            </button>
            <button
              type="button"
              onClick={() => void answer(true)}
              disabled={isSaving}
              className="px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-semibold hover:bg-primary/90 transition-colors flex items-center gap-2 disabled:opacity-50"
            >
              {isSaving && <Loader2 size={14} className="animate-spin" />}
              Übertragen
            </button>
          </div>
        </AlertDialog.Content>
      </AlertDialog.Portal>
    </AlertDialog.Root>
  );
}
