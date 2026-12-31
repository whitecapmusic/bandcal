import { useState, useEffect } from 'react';
import { AlertDialog } from 'radix-ui';
import { Database, Download, Upload, Loader2, TriangleAlert } from 'lucide-react';
import { toast } from 'sonner';
import { api } from '@/lib/api';
import type { BackupEntry, BackupList } from '@/lib/api';
import { showApiError } from '@/lib/errors';
import { runAfterPendingDeletes } from '@/lib/pendingDeletes';

function formatBackupDate(createdAt: string): string | null {
  const d = new Date(createdAt);
  if (Number.isNaN(d.getTime())) return null;
  return d.toLocaleString('de-DE', { dateStyle: 'short', timeStyle: 'short' });
}

function formatBackupSize(sizeBytes: number): string {
  return (sizeBytes / (1024 * 1024)).toFixed(1).replace('.', ',');
}

export function BackupSection() {
  const [isExporting, setIsExporting] = useState(false);
  const [isImporting, setIsImporting] = useState(false);
  const [open, setOpen] = useState(false);

  // PERS-10/D-23/D-25: recent automatic import backups, shown below the
  // existing export/import rows.
  const [backups, setBackups] = useState<BackupList | null>(null);
  const [backupsError, setBackupsError] = useState<string | null>(null);
  const [isLoadingBackups, setIsLoadingBackups] = useState(true);

  // D-25: which row's restore was clicked (drives the confirmation dialog).
  const [restoreTarget, setRestoreTarget] = useState<BackupEntry | null>(null);
  const [isRestoring, setIsRestoring] = useState(false);

  // Ein zweiter Klick während des Wartens auf ausstehende Löschungen gälte bei
  // nicht prüfbarem Merker als zweiter Versuch und liefe durch.
  const isBusy = isExporting || isImporting || isRestoring;

  async function loadBackups() {
    setIsLoadingBackups(true);
    try {
      const list = await api.listBackups();
      setBackups(list);
      setBackupsError(null);
    } catch (err) {
      setBackupsError(typeof err === 'string' ? err : String(err));
    } finally {
      setIsLoadingBackups(false);
    }
  }

  useEffect(() => {
    void loadBackups();
  }, []);

  async function handleExport() {
    setIsExporting(true);
    try {
      const path = await runAfterPendingDeletes('abort', () => api.exportDatabase());
      // D-13: exported backups do not travel with credentials -- the toast
      // says so explicitly so the user does not assume a fully portable copy.
      toast.success(`Sicherung gespeichert unter ${path}`, {
        description:
          'Gespeicherte Zugangsdaten (SMTP, iCloud) sind an diesen Windows-Benutzer gebunden ' +
          'und müssen nach einer Wiederherstellung auf einem anderen Rechner neu eingegeben werden.',
        duration: 10000,
      });
    } catch (err) {
      const msg = typeof err === 'string' ? err : String(err);
      // Don't show toast if user cancelled the dialog
      if (!msg.includes('Abgebrochen')) {
        toast.error(`Sicherung fehlgeschlagen: ${msg}`);
      }
    } finally {
      setIsExporting(false);
    }
  }

  async function handleImport() {
    setIsImporting(true);
    try {
      // This call will never resolve on success -- the app restarts
      await runAfterPendingDeletes('abort', () => api.importDatabase());
    } catch (err) {
      const msg = typeof err === 'string' ? err : String(err);
      // Don't show toast if user cancelled the file picker
      if (!msg.includes('Abgebrochen')) {
        toast.error(`Import fehlgeschlagen: ${msg}`);
      }
      setIsImporting(false);
      setOpen(false);
    }
  }

  function handleOpenChange(val: boolean) {
    // Prevent closing while import is running
    if (isImporting) return;
    setOpen(val);
  }

  async function handleRestore() {
    if (!restoreTarget) return;
    setIsRestoring(true);
    try {
      // This call will never resolve on success -- the app restarts.
      // Always the path of the clicked row, never one reconstructed from
      // date or index (T-04-36).
      await runAfterPendingDeletes('abort', () => api.restoreBackup(restoreTarget.path));
    } catch (err) {
      showApiError(err, 'Wiederherstellen fehlgeschlagen');
      setIsRestoring(false);
      setRestoreTarget(null);
    }
  }

  function handleRestoreOpenChange(val: boolean) {
    // Prevent closing while restore is running
    if (isRestoring) return;
    setRestoreTarget(val ? restoreTarget : null);
  }

  return (
    <>
      <section>
        <h3 className="text-sm font-semibold text-muted-foreground uppercase tracking-wider mb-4">
          <Database size={16} className="inline mr-1.5 -mt-0.5" />
          Datenbank-Sicherung
        </h3>

        <div className="space-y-4">
          {/* Row 1: Export */}
          <div className="flex items-start justify-between gap-4">
            <div>
              <p className="text-sm font-medium text-foreground">Sicherung erstellen</p>
              <p className="text-xs text-muted-foreground mt-0.5">
                Speichert eine Kopie der aktuellen Datenbank als Datei.
              </p>
            </div>
            <button
              type="button"
              onClick={() => void handleExport()}
              disabled={isBusy}
              className="shrink-0 flex items-center gap-2 px-3 py-2 rounded-md border border-border bg-card hover:bg-secondary transition-colors text-sm font-medium text-foreground disabled:opacity-50"
            >
              {isExporting ? (
                <Loader2 size={15} className="animate-spin" />
              ) : (
                <Download size={15} />
              )}
              Sicherung erstellen
            </button>
          </div>

          {/* Row 2: Import */}
          <div className="flex items-start justify-between gap-4">
            <div>
              <p className="text-sm font-medium text-foreground">Aus Sicherung wiederherstellen</p>
              <p className="text-xs text-muted-foreground mt-0.5">
                Ersetzt die aktuelle Datenbank. Die App wird neu gestartet.
              </p>
            </div>
            <button
              type="button"
              onClick={() => setOpen(true)}
              disabled={isBusy}
              className="shrink-0 flex items-center gap-2 px-3 py-2 rounded-md border border-border bg-card hover:bg-secondary transition-colors text-sm font-medium text-foreground disabled:opacity-50"
            >
              <Upload size={15} />
              Wiederherstellen
            </button>
          </div>

          {/* Row 3: recent automatic backups (PERS-10/D-23/D-25) */}
          <div>
            <p className="text-sm font-medium text-foreground">Letzte automatische Sicherungen</p>
            <p className="text-xs text-muted-foreground mt-0.5">
              Werden vor jedem Import automatisch angelegt. Es werden die letzten 3 aufbewahrt.
            </p>
            {backups?.dbIsCustom === true && (
              <>
                <p className="text-xs text-muted-foreground mt-0.5 font-mono break-all">
                  Ablageort: {backups.directory}
                </p>
                <p className="text-xs text-muted-foreground mt-0.5">
                  Die Sicherungen liegen bewusst lokal auf diesem Rechner — nicht am Speicherort
                  deiner Datenbank. So sind sie auch dann erreichbar, wenn der Netzwerkpfad das
                  Problem war.
                </p>
              </>
            )}

            <div className="mt-2 space-y-2">
              {isLoadingBackups ? (
                <>
                  <div className="h-9 rounded bg-muted animate-pulse" />
                  <div className="h-9 rounded bg-muted animate-pulse" />
                  <div className="h-9 rounded bg-muted animate-pulse" />
                </>
              ) : backupsError !== null ? (
                <div
                  role="status"
                  className="flex items-start gap-2 rounded-md border border-amber-500/30 bg-amber-500/10 px-3 py-2"
                >
                  <TriangleAlert
                    size={14}
                    className="text-amber-600 dark:text-amber-400 shrink-0 mt-0.5"
                  />
                  <div className="min-w-0 flex-1">
                    <p className="text-xs text-amber-700 dark:text-amber-300">
                      Sicherungen konnten nicht gelesen werden.
                    </p>
                    <p className="text-xs text-amber-700/80 dark:text-amber-300/80 break-all">
                      {backupsError}
                    </p>
                  </div>
                  <button
                    type="button"
                    onClick={() => void loadBackups()}
                    className="ml-auto shrink-0 whitespace-nowrap text-xs underline underline-offset-2"
                  >
                    Erneut laden
                  </button>
                </div>
              ) : backups && backups.entries.length === 0 ? (
                <div className="rounded-md border border-border bg-muted/30 px-3 py-2">
                  <p className="text-xs text-muted-foreground">
                    Noch keine automatischen Sicherungen vorhanden.
                  </p>
                  <p className="text-xs text-muted-foreground">
                    Sie entstehen automatisch, sobald du eine Datenbank importierst.
                  </p>
                </div>
              ) : (
                backups?.entries.map((entry) => {
                  const datum = formatBackupDate(entry.createdAt);
                  return (
                    <div
                      key={entry.path}
                      className="flex items-center justify-between gap-4 rounded-md border border-border bg-muted/30 px-3 py-2"
                    >
                      <div className="flex items-center gap-2 min-w-0">
                        <Database size={15} className="text-muted-foreground shrink-0" />
                        <span className="text-sm text-foreground tabular-nums">
                          {datum ?? 'Unbekanntes Datum'}
                        </span>
                        <span className="text-xs text-muted-foreground tabular-nums">
                          {formatBackupSize(entry.sizeBytes)} MB
                        </span>
                      </div>
                      <button
                        type="button"
                        onClick={() => setRestoreTarget(entry)}
                        disabled={isBusy}
                        aria-label={
                          datum
                            ? `Sicherung vom ${datum} wiederherstellen`
                            : 'Sicherung mit unbekanntem Datum wiederherstellen'
                        }
                        className="shrink-0 px-3 py-1.5 rounded-md border border-border bg-card hover:bg-secondary text-sm font-medium disabled:opacity-50"
                      >
                        Wiederherstellen
                      </button>
                    </div>
                  );
                })
              )}
            </div>
          </div>
        </div>
      </section>

      {/* Import confirmation dialog */}
      <AlertDialog.Root open={open} onOpenChange={handleOpenChange}>
        <AlertDialog.Portal>
          <AlertDialog.Overlay className="fixed inset-0 z-[70] bg-black/50" />
          <AlertDialog.Content
            className="fixed left-1/2 top-1/2 z-[70] -translate-x-1/2 -translate-y-1/2 w-[460px] max-w-[95vw] rounded-lg border border-border bg-card p-6 shadow-xl"
            aria-describedby="import-db-description"
          >
            {isImporting ? (
              <div className="flex flex-col items-center justify-center py-8 gap-4">
                <Loader2 size={40} className="text-primary animate-spin" />
                <p className="text-sm text-muted-foreground text-center">
                  Datenbank wird importiert...
                  <br />
                  App wird neu gestartet
                </p>
              </div>
            ) : (
              <>
                <AlertDialog.Title className="text-base font-semibold mb-1">
                  Datenbank wiederherstellen?
                </AlertDialog.Title>

                <AlertDialog.Description
                  id="import-db-description"
                  className="text-sm text-muted-foreground mt-2"
                >
                  Die aktuelle Datenbank wird durch die ausgewählte Sicherung ersetzt. Die App wird
                  danach automatisch neu gestartet.
                </AlertDialog.Description>

                <div className="mt-4 rounded-md border border-border bg-muted/30 px-4 py-3 space-y-1">
                  <p className="text-xs text-muted-foreground">
                    Eine Sicherung der aktuellen Datenbank wird automatisch erstellt.
                  </p>
                  <p className="text-xs text-muted-foreground">
                    Es werden die letzten 3 Sicherungen aufbewahrt.
                  </p>
                </div>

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
                      onClick={() => void handleImport()}
                      className="px-4 py-2 rounded-md bg-red-600 text-white text-sm font-medium hover:bg-red-700 transition-colors flex items-center gap-2"
                    >
                      Wiederherstellen
                    </button>
                  </AlertDialog.Action>
                </div>
              </>
            )}
          </AlertDialog.Content>
        </AlertDialog.Portal>
      </AlertDialog.Root>

      {/* Restore confirmation dialog (D-25) -- always the clicked row's path */}
      <AlertDialog.Root open={restoreTarget !== null} onOpenChange={handleRestoreOpenChange}>
        <AlertDialog.Portal>
          <AlertDialog.Overlay className="fixed inset-0 z-[70] bg-black/50" />
          <AlertDialog.Content
            className="fixed left-1/2 top-1/2 z-[70] -translate-x-1/2 -translate-y-1/2 w-[460px] max-w-[95vw] rounded-lg border border-border bg-card p-6 shadow-xl"
            aria-describedby="restore-backup-description"
          >
            {isRestoring ? (
              <div className="flex flex-col items-center justify-center py-8 gap-4">
                <Loader2 size={40} className="text-primary animate-spin" />
                <p className="text-sm text-muted-foreground text-center">
                  Sicherung wird wiederhergestellt...
                  <br />
                  App wird neu gestartet
                </p>
              </div>
            ) : (
              <>
                <AlertDialog.Title className="text-base font-semibold mb-1">
                  Sicherung wiederherstellen?
                </AlertDialog.Title>

                <AlertDialog.Description
                  id="restore-backup-description"
                  className="text-sm text-muted-foreground mt-2"
                >
                  {restoreTarget && formatBackupDate(restoreTarget.createdAt)
                    ? `Die aktuelle Datenbank wird durch die Sicherung vom ${formatBackupDate(restoreTarget.createdAt)} ersetzt. Die App wird danach automatisch neu gestartet.`
                    : 'Die aktuelle Datenbank wird durch die ausgewählte Sicherung ersetzt. Die App wird danach automatisch neu gestartet.'}
                </AlertDialog.Description>

                <div className="mt-4 rounded-md border border-border bg-muted/30 px-4 py-3">
                  <p className="text-xs text-muted-foreground">
                    {
                      'Vom aktuellen Stand wird vorher eine Sicherung angelegt — der Schritt ist umkehrbar.'
                    }
                  </p>
                </div>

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
                      onClick={() => void handleRestore()}
                      className="px-4 py-2 rounded-md bg-red-600 text-white text-sm font-medium hover:bg-red-700 transition-colors flex items-center gap-2"
                    >
                      Wiederherstellen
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
