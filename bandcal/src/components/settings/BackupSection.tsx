import { useState } from 'react';
import { AlertDialog } from 'radix-ui';
import { Database, Download, Upload, Loader2 } from 'lucide-react';
import { toast } from 'sonner';
import { api } from '@/lib/api';

export function BackupSection() {
  const [isExporting, setIsExporting] = useState(false);
  const [isImporting, setIsImporting] = useState(false);
  const [open, setOpen] = useState(false);

  async function handleExport() {
    setIsExporting(true);
    try {
      const path = await api.exportDatabase();
      toast.success(`Sicherung gespeichert unter ${path}`);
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
      await api.importDatabase();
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
              disabled={isExporting}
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
              className="shrink-0 flex items-center gap-2 px-3 py-2 rounded-md border border-border bg-card hover:bg-secondary transition-colors text-sm font-medium text-foreground"
            >
              <Upload size={15} />
              Wiederherstellen
            </button>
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

                <div className="mt-4 rounded-md border border-border bg-muted/30 px-4 py-3">
                  <p className="text-xs text-muted-foreground">
                    Eine Sicherung der aktuellen Datenbank wird automatisch erstellt.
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
    </>
  );
}
