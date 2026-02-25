import { useState, useEffect } from 'react';
import { AlertDialog } from 'radix-ui';
import { AlertTriangle, Loader2 } from 'lucide-react';
import { toast } from 'sonner';
import { api, type ResetCounts } from '@/lib/api';

export function FactoryResetSection() {
  const [open, setOpen] = useState(false);
  const [confirmText, setConfirmText] = useState('');
  const [isResetting, setIsResetting] = useState(false);
  const [counts, setCounts] = useState<ResetCounts | null>(null);
  const [countsError, setCountsError] = useState<string | null>(null);

  // Fetch counts whenever dialog opens; reset state on close
  useEffect(() => {
    if (open) {
      setConfirmText('');
      setCounts(null);
      setCountsError(null);

      api.getResetCounts()
        .then((c) => setCounts(c))
        .catch((err) =>
          setCountsError(
            typeof err === 'string' ? err : 'Zähler konnten nicht geladen werden.'
          )
        );
    }
  }, [open]);

  function handleOpenChange(val: boolean) {
    // Prevent closing while reset is running
    if (isResetting) return;
    setOpen(val);
  }

  async function handleReset() {
    setIsResetting(true);
    try {
      // Clear theme cache and any other localStorage keys before restart
      localStorage.clear();
      // This call will never resolve on success — the process restarts
      await api.factoryReset();
    } catch (err) {
      toast.error(
        `Reset fehlgeschlagen: ${typeof err === 'string' ? err : String(err)}`,
        { duration: Infinity }
      );
      setIsResetting(false);
    }
  }

  const canReset = confirmText === 'RESET' && !isResetting;

  return (
    <>
      {/* ------------------------------------------------------------------ */}
      {/* Gefahrenzone section — GitHub Danger Zone style                     */}
      {/* ------------------------------------------------------------------ */}
      <section className="mt-12 border border-red-300 dark:border-red-800 bg-red-50 dark:bg-red-950/20 rounded-lg p-5">
        {/* Header */}
        <div className="flex items-center gap-2 mb-4">
          <AlertTriangle size={16} className="text-red-400 shrink-0" />
          <h3 className="text-sm font-semibold text-red-400 uppercase tracking-wider">
            Gefahrenzone
          </h3>
        </div>

        {/* Content row */}
        <div className="flex items-start justify-between gap-4">
          <div>
            <p className="text-sm font-medium text-foreground">App zurücksetzen</p>
            <p className="text-xs text-muted-foreground mt-0.5">
              Löscht alle Daten und setzt die App auf Werkszustand zurück.
            </p>
          </div>
          <button
            type="button"
            onClick={() => setOpen(true)}
            className="shrink-0 px-3 py-1.5 rounded-md border border-red-600 text-red-400 text-sm font-medium hover:bg-red-600/10 transition-colors"
          >
            Zurücksetzen
          </button>
        </div>
      </section>

      {/* ------------------------------------------------------------------ */}
      {/* Confirmation AlertDialog                                            */}
      {/* ------------------------------------------------------------------ */}
      <AlertDialog.Root open={open} onOpenChange={handleOpenChange}>
        <AlertDialog.Portal>
          <AlertDialog.Overlay className="fixed inset-0 z-[70] bg-black/50" />
          <AlertDialog.Content
            className="fixed left-1/2 top-1/2 z-[70] -translate-x-1/2 -translate-y-1/2 w-[460px] max-w-[95vw] rounded-lg border border-border bg-card p-6 shadow-xl"
            aria-describedby="factory-reset-description"
          >
            {isResetting ? (
              /* ------------------------------------------------------------ */
              /* Loading overlay — shown while reset is running               */
              /* ------------------------------------------------------------ */
              <div className="flex flex-col items-center justify-center py-8 gap-4">
                <Loader2 size={40} className="text-red-400 animate-spin" />
                <p className="text-sm text-muted-foreground text-center">
                  Daten werden gelöscht...
                  <br />
                  App wird neu gestartet
                </p>
              </div>
            ) : (
              /* ------------------------------------------------------------ */
              /* Normal confirmation content                                  */
              /* ------------------------------------------------------------ */
              <>
                <AlertDialog.Title className="text-base font-semibold mb-1">
                  App zurücksetzen
                </AlertDialog.Title>

                <AlertDialog.Description
                  id="factory-reset-description"
                  className="text-sm text-muted-foreground mt-2"
                >
                  Diese Aktion ist{' '}
                  <span className="font-semibold text-red-400">nicht rückgängig zu machen</span>.
                  Alle Daten werden unwiederbringlich gelöscht und die App startet neu.
                </AlertDialog.Description>

                {/* Data count summary */}
                <div className="mt-4 rounded-md border border-border bg-muted/30 px-4 py-3">
                  <p className="text-xs font-medium text-muted-foreground uppercase tracking-wide mb-2">
                    Es werden gelöscht:
                  </p>
                  {countsError ? (
                    <p className="text-xs text-red-400">{countsError}</p>
                  ) : counts === null ? (
                    /* Loading skeleton */
                    <div className="space-y-1.5">
                      {[1, 2, 3, 4, 5, 6, 7, 8].map((i) => (
                        <div
                          key={i}
                          className="h-3.5 rounded bg-muted animate-pulse"
                          style={{ width: `${55 + i * 8}%` }}
                        />
                      ))}
                    </div>
                  ) : (
                    <ul className="space-y-1 text-sm text-foreground">
                      <li>{counts.members} Mitglieder</li>
                      <li>{counts.events} Termine</li>
                      <li>{counts.blockers} Sperrtermine</li>
                      <li>{counts.feeds} Kalender-Feeds</li>
                      <li>{counts.icloudEvents} iCloud-Termine</li>
                      <li>{counts.icloudEventForwards} Weiterleitungen</li>
                      <li>{counts.eventSendLog} E-Mail-Protokoll</li>
                      <li className="text-muted-foreground text-xs mt-1">
                        Alle Einstellungen (SMTP, Zeitzone, Absender)
                      </li>
                    </ul>
                  )}
                </div>

                {/* Typed confirmation input */}
                <div className="mt-4 space-y-1.5">
                  <label
                    htmlFor="reset-confirm-input"
                    className="text-sm font-medium text-foreground"
                  >
                    Zur Bestätigung{' '}
                    <span className="font-mono font-semibold text-red-400">RESET</span>{' '}
                    eintippen:
                  </label>
                  <input
                    id="reset-confirm-input"
                    type="text"
                    value={confirmText}
                    onChange={(e) => setConfirmText(e.target.value)}
                    placeholder='"RESET" eintippen zum Bestätigen'
                    autoComplete="off"
                    className="w-full rounded-md border border-input bg-transparent px-3 py-2 text-sm placeholder:text-muted-foreground focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px]"
                  />
                </div>

                {/* Button row */}
                <div className="mt-5 flex justify-end gap-2">
                  <AlertDialog.Cancel asChild>
                    <button
                      type="button"
                      disabled={isResetting}
                      className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors disabled:opacity-50"
                    >
                      Abbrechen
                    </button>
                  </AlertDialog.Cancel>
                  <AlertDialog.Action asChild>
                    <button
                      type="button"
                      onClick={() => void handleReset()}
                      disabled={!canReset}
                      className="px-4 py-2 rounded-md text-white text-sm font-medium transition-colors flex items-center gap-2 disabled:opacity-50 disabled:cursor-not-allowed"
                      style={{ backgroundColor: canReset ? '#DC2626' : undefined }}
                    >
                      {isResetting && <Loader2 size={14} className="animate-spin" />}
                      App zurücksetzen
                    </button>
                  </AlertDialog.Action>
                </div>
              </>
            )}
          </AlertDialog.Content>
        </AlertDialog.Portal>
      </AlertDialog.Root>
    </>
  );
}
