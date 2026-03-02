import { useState, useEffect } from 'react';
import { AlertDialog } from 'radix-ui';
import { HardDrive, FolderOpen, RotateCcw, Loader2, Info } from 'lucide-react';
import { toast } from 'sonner';
import { api } from '@/lib/api';

export function DatabasePathSection() {
  const [dbPath, setDbPath] = useState('');
  const [isChanging, setIsChanging] = useState(false);
  const [resetOpen, setResetOpen] = useState(false);
  const [isResetting, setIsResetting] = useState(false);

  useEffect(() => {
    api
      .getDbPath()
      .then(setDbPath)
      .catch(() => {});
  }, []);

  const isNetworkPath = dbPath.startsWith('\\\\') || dbPath.startsWith('//');

  async function handleChange() {
    setIsChanging(true);
    try {
      // This call will not resolve on success -- app restarts
      await api.changeDbPath();
    } catch (err) {
      const msg = typeof err === 'string' ? err : String(err);
      if (!msg.includes('Abgebrochen')) {
        toast.error(`Speicherort ändern fehlgeschlagen: ${msg}`);
      }
      setIsChanging(false);
    }
  }

  async function handleReset() {
    setIsResetting(true);
    try {
      // This call will not resolve on success -- app restarts
      await api.resetDbPath();
    } catch (err) {
      const msg = typeof err === 'string' ? err : String(err);
      toast.error(`Zurücksetzen fehlgeschlagen: ${msg}`);
      setIsResetting(false);
      setResetOpen(false);
    }
  }

  // Detect if current path is custom (not the default app_data_dir)
  // Heuristic: default path contains "BandCal" in AppData/Roaming or Library/Application Support
  const isDefaultPath =
    dbPath.includes('BandCal') &&
    (dbPath.includes('AppData') ||
      dbPath.includes('Application Support') ||
      dbPath.includes('app.bandcal'));

  return (
    <>
      <section>
        <h3 className="text-sm font-semibold text-muted-foreground uppercase tracking-wider mb-4">
          <HardDrive size={16} className="inline mr-1.5 -mt-0.5" />
          Datenbank-Speicherort
        </h3>

        <div className="space-y-4">
          {/* Current path display */}
          <div>
            <p className="text-sm font-medium text-foreground mb-1.5">Aktueller Speicherort</p>
            <div className="px-3 py-2 rounded-md border border-border bg-muted/30 font-mono text-xs text-muted-foreground break-all select-all">
              {dbPath || '...'}
            </div>
          </div>

          {/* Network path warning */}
          {isNetworkPath && (
            <div className="flex gap-2 rounded-md border border-amber-500/30 bg-amber-500/10 px-4 py-3">
              <Info size={16} className="shrink-0 mt-0.5 text-amber-600 dark:text-amber-400" />
              <p className="text-xs text-amber-700 dark:text-amber-300">
                Netzwerk-Speicherort: WAL-Modus ist deaktiviert für bessere Kompatibilität. Nicht
                gleichzeitig von mehreren Rechnern zugreifen.
              </p>
            </div>
          )}

          {/* Change button */}
          <div className="flex items-start justify-between gap-4">
            <div>
              <p className="text-sm font-medium text-foreground">Speicherort ändern</p>
              <p className="text-xs text-muted-foreground mt-0.5">
                Die Datenbank wird zum neuen Ordner kopiert und die App neu gestartet.
              </p>
            </div>
            <button
              type="button"
              onClick={() => void handleChange()}
              disabled={isChanging}
              className="shrink-0 flex items-center gap-2 px-3 py-2 rounded-md border border-border bg-card hover:bg-secondary transition-colors text-sm font-medium text-foreground disabled:opacity-50"
            >
              {isChanging ? (
                <Loader2 size={15} className="animate-spin" />
              ) : (
                <FolderOpen size={15} />
              )}
              Speicherort ändern
            </button>
          </div>

          {/* Reset link -- only shown if NOT on default path */}
          {!isDefaultPath && dbPath && (
            <div className="flex items-center gap-2">
              <button
                type="button"
                onClick={() => setResetOpen(true)}
                className="flex items-center gap-1.5 text-sm text-muted-foreground hover:text-foreground transition-colors underline underline-offset-2"
              >
                <RotateCcw size={13} />
                Auf Standard zurücksetzen
              </button>
            </div>
          )}
        </div>
      </section>

      {/* Reset confirmation dialog */}
      <AlertDialog.Root
        open={resetOpen}
        onOpenChange={(val) => {
          if (!isResetting) setResetOpen(val);
        }}
      >
        <AlertDialog.Portal>
          <AlertDialog.Overlay className="fixed inset-0 z-[70] bg-black/50" />
          <AlertDialog.Content
            className="fixed left-1/2 top-1/2 z-[70] -translate-x-1/2 -translate-y-1/2 w-[460px] max-w-[95vw] rounded-lg border border-border bg-card p-6 shadow-xl"
            aria-describedby="reset-db-path-description"
          >
            {isResetting ? (
              <div className="flex flex-col items-center justify-center py-8 gap-4">
                <Loader2 size={40} className="text-primary animate-spin" />
                <p className="text-sm text-muted-foreground text-center">
                  Speicherort wird zurückgesetzt...
                  <br />
                  App wird neu gestartet
                </p>
              </div>
            ) : (
              <>
                <AlertDialog.Title className="text-base font-semibold mb-1">
                  Auf Standard zurücksetzen?
                </AlertDialog.Title>
                <AlertDialog.Description
                  id="reset-db-path-description"
                  className="text-sm text-muted-foreground mt-2"
                >
                  Die App wird den Standard-Speicherort verwenden. Die Datenbank am aktuellen
                  Speicherort bleibt erhalten.
                </AlertDialog.Description>
                <div className="mt-5 flex justify-end gap-2">
                  <AlertDialog.Cancel asChild>
                    <button
                      type="button"
                      className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors"
                    >
                      Abbrechen
                    </button>
                  </AlertDialog.Cancel>
                  <AlertDialog.Action asChild>
                    <button
                      type="button"
                      onClick={() => void handleReset()}
                      className="px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
                    >
                      Zurücksetzen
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
