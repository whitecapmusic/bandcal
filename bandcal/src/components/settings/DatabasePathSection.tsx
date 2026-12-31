import { useState, useEffect } from 'react';
import { AlertDialog } from 'radix-ui';
import { HardDrive, FolderOpen, RotateCcw, Loader2, Info } from 'lucide-react';
import { toast } from 'sonner';
import { api } from '@/lib/api';
import { runAfterPendingDeletes } from '@/lib/pendingDeletes';

const DB_PATH_ADOPTED_FROM_KEY = 'bandcal:dbPathAdoptedFrom';
const DB_PATH_CHANGED_KEY = 'bandcal:dbPathChanged';

// D-13: das Backend merkt den gewählten Ordner nur bis zum ersten Versuch.
const CHOOSE_AGAIN = 'Bitte wähle den Speicherort erneut aus.';

function withChooseAgain(msg: string): string {
  if (msg.includes(CHOOSE_AGAIN)) return msg;
  return `${/[.!?]$/.test(msg) ? msg : `${msg}.`} ${CHOOSE_AGAIN}`;
}

export function DatabasePathSection() {
  const [dbPath, setDbPath] = useState('');
  const [dbIsNetwork, setDbIsNetwork] = useState(false);
  const [dbIsCustom, setDbIsCustom] = useState(false);
  const [isChanging, setIsChanging] = useState(false);
  const [resetOpen, setResetOpen] = useState(false);
  const [isResetting, setIsResetting] = useState(false);
  // PERS-06 (D-03): set when change_db_path reports a conflict (target
  // folder already has a bandcal.sqlite) -- the folder picker already ran
  // once, so we must resolve via applyDbPathChange, not re-call changeDbPath.
  const [conflictFolder, setConflictFolder] = useState<string | null>(null);
  const [isApplyingConflict, setIsApplyingConflict] = useState(false);
  // WR-03: im Fallback-Zustand ist state.db_path bereits der Standardort
  // (isCustom === false), die Config zeigt aber weiterhin auf den defekten
  // Custom-Pfad -- fallbackActive/fallbackRequestedPath speisen den
  // Sichtbarkeits-Guard des Reset-Links unten.
  const [fallbackActive, setFallbackActive] = useState(false);
  const [fallbackRequestedPath, setFallbackRequestedPath] = useState<string | null>(null);

  // Die Bestätigungsdialoge schließen beim Klick, deshalb sperren auch die Knöpfe
  // der Seite bis zum Ende der Aktion: Ein zweiter Klick gälte bei nicht prüfbarem
  // Merker als zweiter Versuch und liefe durch.
  const isBusy = isChanging || isApplyingConflict || isResetting;

  useEffect(() => {
    api
      .getDbPath()
      .then((info) => {
        setDbPath(info.path);
        setDbIsNetwork(info.isNetwork);
        setDbIsCustom(info.isCustom);
      })
      .catch(() => {});
    // WR-03: ein nicht erreichbarer Statuscommand darf die Seite nicht
    // blockieren -- gleiches .catch(() => {})-Muster wie beim getDbPath-Aufruf.
    api
      .getStartupStatus()
      .then((status) => {
        setFallbackActive(status.fallbackActive);
        setFallbackRequestedPath(status.requestedPath);
      })
      .catch(() => {});
  }, []);

  // PERS-06 (D-04): after "Vorhandene Datenbank übernehmen" the app restarts
  // before a toast could be shown -- show the deferred success toast once,
  // naming the old path, on the first mount after restart.
  useEffect(() => {
    const adoptedFrom = localStorage.getItem(DB_PATH_ADOPTED_FROM_KEY);
    if (adoptedFrom) {
      toast.success(`Deine bisherige Datenbank bleibt unter „${adoptedFrom}" erhalten.`);
      localStorage.removeItem(DB_PATH_ADOPTED_FROM_KEY);
    }
  }, []);

  // D-21 (erste Stelle): ein Pfadwechsel kann den Warntoast nicht direkt
  // zeigen -- bei Erfolg startet die App neu, bevor eine Meldung sichtbar
  // wäre. Der Marker aus handleChange/handleAdoptExisting/
  // handleOverwriteExisting überlebt den Neustart; hier wird er nach dem
  // Neustart ausgewertet und in jedem Fall entfernt, damit er nicht bis zum
  // übernächsten Start liegen bleibt. Keine zweite Bestätigung -- die Wahl
  // bleibt frei, der NAS-Sharing-Fall ist ein gewollter Flow.
  useEffect(() => {
    const changed = localStorage.getItem(DB_PATH_CHANGED_KEY);
    if (!changed) return;
    localStorage.removeItem(DB_PATH_CHANGED_KEY);
    api
      .getDbPath()
      .then((info) => {
        if (info.isNetwork) {
          toast.warning(
            'Netzlaufwerk erkannt — SQLite über SMB/NFS ist nicht vollständig zuverlässig.',
            {
              description:
                'Der Speicherort wird trotzdem übernommen. Greife nicht gleichzeitig von mehreren Rechnern zu.',
              duration: 10000,
            },
          );
        }
      })
      .catch(() => {});
  }, []);

  async function handleChange() {
    setIsChanging(true);
    localStorage.setItem(DB_PATH_CHANGED_KEY, '1');
    try {
      // PERS-06: null means either applied directly (app restarts, this call
      // never actually resolves in that case) or a self-copy no-op (D-05,
      // nothing changed -- no visible action needed). A conflict result opens
      // the confirm dialog below instead of re-calling changeDbPath.
      const result = await runAfterPendingDeletes('abort', () => api.changeDbPath());
      if (result) {
        setConflictFolder(result.folder);
      } else {
        // Ok(None): self-copy no-op -- nothing changed, the app does not
        // restart, so the marker must not linger until the next mount (IN-06).
        localStorage.removeItem(DB_PATH_CHANGED_KEY);
      }
      setIsChanging(false);
    } catch (err) {
      localStorage.removeItem(DB_PATH_CHANGED_KEY);
      const msg = typeof err === 'string' ? err : String(err);
      if (!msg.includes('Abgebrochen')) {
        toast.error(`Speicherort ändern fehlgeschlagen: ${msg}`);
      }
      setIsChanging(false);
    }
  }

  async function handleAdoptExisting() {
    if (!conflictFolder) return;
    setIsApplyingConflict(true);
    // D-04: persist the OLD path before applying -- the app restarts, so a
    // toast now would be lost; this survives the restart via localStorage.
    localStorage.setItem(DB_PATH_ADOPTED_FROM_KEY, dbPath);
    localStorage.setItem(DB_PATH_CHANGED_KEY, '1');
    try {
      // This call will not resolve on success -- app restarts
      await runAfterPendingDeletes('abort', () => api.applyDbPathChange('adopt'));
    } catch (err) {
      localStorage.removeItem(DB_PATH_ADOPTED_FROM_KEY);
      localStorage.removeItem(DB_PATH_CHANGED_KEY);
      const msg = typeof err === 'string' ? err : String(err);
      toast.error(`Übernehmen fehlgeschlagen: ${withChooseAgain(msg)}`);
      setConflictFolder(null);
      setIsApplyingConflict(false);
    }
  }

  async function handleOverwriteExisting() {
    if (!conflictFolder) return;
    setIsApplyingConflict(true);
    localStorage.setItem(DB_PATH_CHANGED_KEY, '1');
    try {
      // This call will not resolve on success -- app restarts
      await runAfterPendingDeletes('abort', () => api.applyDbPathChange('overwrite'));
    } catch (err) {
      localStorage.removeItem(DB_PATH_CHANGED_KEY);
      const msg = typeof err === 'string' ? err : String(err);
      toast.error(`Überschreiben fehlgeschlagen: ${withChooseAgain(msg)}`);
      setConflictFolder(null);
      setIsApplyingConflict(false);
    }
  }

  async function handleReset() {
    setIsResetting(true);
    try {
      // This call will not resolve on success -- app restarts
      await runAfterPendingDeletes('abort', () => api.resetDbPath());
    } catch (err) {
      const msg = typeof err === 'string' ? err : String(err);
      toast.error(`Zurücksetzen fehlgeschlagen: ${msg}`);
      setIsResetting(false);
      setResetOpen(false);
    }
  }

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

          {/* Network path warning -- D-22: dbIsNetwork is sourced from the
              backend flag (same origin as db.rs's journal-mode decision),
              not a local string heuristic */}
          {dbIsNetwork && (
            <div className="flex gap-2 rounded-md border border-amber-500/30 bg-amber-500/10 px-4 py-3">
              <Info size={16} className="shrink-0 mt-0.5 text-amber-600 dark:text-amber-400" />
              <p className="text-xs text-amber-700 dark:text-amber-300">
                Netzlaufwerk erkannt — SQLite über SMB/NFS ist nicht vollständig zuverlässig.
                WAL-Modus ist deshalb deaktiviert. Greife nicht gleichzeitig von mehreren Rechnern
                auf die Datenbank zu.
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
              disabled={isBusy}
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

          {/* Reset link -- shown on a custom path (Regelfall) UND im
              Fallback-Zustand (WR-03): dort ist dbIsCustom bereits false
              (state.db_path zeigt schon auf den Standardort), aber die
              Config traegt weiterhin den defekten Custom-Pfad -- ohne
              diesen Zweig war der Factory-Reset der einzige Ausweg. */}
          {(dbIsCustom || fallbackActive) && dbPath && (
            <div className="flex flex-col gap-1.5">
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  onClick={() => setResetOpen(true)}
                  disabled={isBusy}
                  className="flex items-center gap-1.5 text-sm text-muted-foreground hover:text-foreground transition-colors underline underline-offset-2 disabled:opacity-50"
                >
                  <RotateCcw size={13} />
                  Auf Standard zurücksetzen
                </button>
              </div>
              {fallbackActive && !dbIsCustom && (
                <p className="text-xs text-muted-foreground">
                  In den Einstellungen ist weiterhin „{fallbackRequestedPath}" als Speicherort
                  hinterlegt. Zurücksetzen entfernt diesen Eintrag.
                </p>
              )}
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
                  {dbIsCustom ? (
                    <>
                      Daten werden zurückkopiert...
                      <br />
                      Speicherort wird zurückgesetzt
                      <br />
                      App wird neu gestartet
                    </>
                  ) : (
                    <>
                      Speicherort wird zurückgesetzt
                      <br />
                      App wird neu gestartet
                    </>
                  )}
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
                  {dbIsCustom ? (
                    // CR-01: der aktuelle Datenstand wird an den Standardort
                    // zurueckkopiert; die Datenbank am bisherigen Speicherort
                    // bleibt erhalten. Liegt dort bereits eine Datenbank, wird
                    // sie dabei ersetzt -- vorher aber automatisch gesichert
                    // (ueber die Sicherungsliste wiederherstellbar).
                    <>
                      Die App verwendet wieder den Standard-Speicherort. Dein aktueller Datenstand
                      wird dorthin zurückkopiert; die Datenbank am bisherigen Speicherort bleibt
                      zusätzlich erhalten. Liegt am Standard-Speicherort bereits eine Datenbank,
                      wird sie dabei ersetzt — vorher aber automatisch gesichert (über die
                      Sicherungsliste wiederherstellbar).
                    </>
                  ) : (
                    // WR-03: reiner Fallback -- state.db_path ist bereits der
                    // Standardort, es werden also KEINE Daten kopiert. Nur der
                    // in der Config hinterlegte (defekte) Speicherort wird
                    // entfernt.
                    <>
                      Es werden keine Daten kopiert — die Datenbank läuft bereits am
                      Standard-Speicherort. Zurücksetzen entfernt lediglich den in den Einstellungen
                      hinterlegten Speicherort; danach startet die App neu.
                    </>
                  )}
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

      {/* PERS-06 (D-03): conflict dialog -- target folder already has a
          bandcal.sqlite. "Vorhandene Datenbank übernehmen" vs. "Überschreiben",
          separate from the reset-confirm dialog above. */}
      <AlertDialog.Root
        open={conflictFolder !== null}
        onOpenChange={(val) => {
          if (!isApplyingConflict && !val) {
            setConflictFolder(null);
            // IN-06: the marker was set in handleChange right before the
            // conflict dialog opened; aborting here means no restart is
            // coming, so it must not linger until the next mount.
            localStorage.removeItem(DB_PATH_CHANGED_KEY);
          }
        }}
      >
        <AlertDialog.Portal>
          <AlertDialog.Overlay className="fixed inset-0 z-[70] bg-black/50" />
          <AlertDialog.Content
            className="fixed left-1/2 top-1/2 z-[70] -translate-x-1/2 -translate-y-1/2 w-[460px] max-w-[95vw] rounded-lg border border-border bg-card p-6 shadow-xl"
            aria-describedby="db-path-conflict-description"
          >
            {isApplyingConflict ? (
              <div className="flex flex-col items-center justify-center py-8 gap-4">
                <Loader2 size={40} className="text-primary animate-spin" />
                <p className="text-sm text-muted-foreground text-center">
                  Speicherort wird geändert...
                  <br />
                  App wird neu gestartet
                </p>
              </div>
            ) : (
              <>
                <AlertDialog.Title className="text-base font-semibold mb-1">
                  Datenbank bereits vorhanden
                </AlertDialog.Title>
                <AlertDialog.Description
                  id="db-path-conflict-description"
                  className="text-sm text-muted-foreground mt-2 break-all"
                >
                  Im Ordner „{conflictFolder}" liegt bereits eine bandcal.sqlite. Soll die
                  vorhandene Datenbank übernommen werden (z. B. wenn ein anderes Bandmitglied diesen
                  Ordner bereits nutzt), oder soll sie überschrieben werden (vorherige Sicherung
                  wird automatisch erstellt)?
                </AlertDialog.Description>
                <div className="mt-5 flex flex-col gap-2">
                  <AlertDialog.Action asChild>
                    <button
                      type="button"
                      onClick={() => void handleAdoptExisting()}
                      className="px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
                    >
                      Vorhandene Datenbank übernehmen
                    </button>
                  </AlertDialog.Action>
                  <AlertDialog.Action asChild>
                    <button
                      type="button"
                      onClick={() => void handleOverwriteExisting()}
                      className="px-4 py-2 rounded-md border border-destructive/50 text-destructive text-sm font-medium hover:bg-destructive/10 transition-colors"
                    >
                      Überschreiben
                    </button>
                  </AlertDialog.Action>
                  <AlertDialog.Cancel asChild>
                    <button
                      type="button"
                      className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors"
                    >
                      Abbrechen
                    </button>
                  </AlertDialog.Cancel>
                </div>
              </>
            )}
          </AlertDialog.Content>
        </AlertDialog.Portal>
      </AlertDialog.Root>
    </>
  );
}
