import { useState, useEffect } from 'react';
import { AlertDialog } from 'radix-ui';
import { AlertTriangle, Loader2 } from 'lucide-react';
import { toast } from 'sonner';
import { api, isFactoryResetError, type ResetCounts, type ResetFiles } from '@/lib/api';
import { PENDING_DELETE_ABORTED, runAfterPendingDeletes } from '@/lib/pendingDeletes';

export function FactoryResetSection() {
  const [open, setOpen] = useState(false);
  const [confirmText, setConfirmText] = useState('');
  const [isResetting, setIsResetting] = useState(false);
  const [counts, setCounts] = useState<ResetCounts | null>(null);
  const [countsError, setCountsError] = useState<string | null>(null);
  // D-15: default AUS, die eigene Datenbank außerhalb des App-Datenordners
  // wird nur nach ausdrücklichem Klick gelöscht.
  const [deleteCustomDb, setDeleteCustomDb] = useState(false);
  // SEC-09/D-18: das Häkchen erscheint erst mit geladener Liste, damit niemand
  // Dateien löscht, die er nicht gesehen hat.
  const [resetFiles, setResetFiles] = useState<ResetFiles | null>(null);
  const [filesError, setFilesError] = useState<string | null>(null);
  // CR-01: set when the backend reports poolClosed === true -- the dialog
  // becomes permanently locked (Variante D), the only way out is the
  // "Neu starten"-Button below.
  const [fatalError, setFatalError] = useState<string | null>(null);
  // SEC-09/D-18: nach einem gelungenen Reset liegen gebliebene Dateien. Der
  // Dialog bleibt gesperrt, bis der Nutzer sie gelesen hat und neu startet.
  const [leftovers, setLeftovers] = useState<string[] | null>(null);

  // Fetch counts whenever dialog opens; reset state on close
  useEffect(() => {
    if (open) {
      setConfirmText('');
      setCounts(null);
      setCountsError(null);
      setDeleteCustomDb(false);
      setResetFiles(null);
      setFilesError(null);
      setFatalError(null);
      setLeftovers(null);

      api
        .getResetCounts()
        .then((c) => setCounts(c))
        .catch((err) =>
          setCountsError(typeof err === 'string' ? err : 'Zähler konnten nicht geladen werden.'),
        );

      api
        .getResetFiles()
        .then((f) => setResetFiles(f))
        .catch((err) =>
          setFilesError(
            typeof err === 'string' ? err : 'Die Dateiliste konnte nicht geladen werden.',
          ),
        );
    }
  }, [open]);

  function handleOpenChange(val: boolean) {
    // Prevent closing while reset is running, or while the dialog is locked
    // because the pool is closed (fatal state or leftover files) -- the only
    // way out is the "Neu starten"-Button.
    if (isResetting || fatalError || leftovers) return;
    setOpen(val);
  }

  async function handleReset() {
    setIsResetting(true);
    try {
      // D-17/PERS-11 (AUD-067-Korrektur): der Backend-Call laeuft ZUERST --
      // localStorage.clear() darf nicht mehr vorher laufen, sonst ueberlebt
      // ein fehlgeschlagener Reset nicht mehr in der Oberflaeche erkennbar.
      const { notDeleted } = await runAfterPendingDeletes('abort', () =>
        api.factoryReset(deleteCustomDb),
      );
      // Erfolgsfall: erst jetzt Theme-Cache und alle anderen localStorage-Keys
      // leeren, danach der separate Neustart-Call (D-17).
      localStorage.clear();
      if (notDeleted.length > 0) {
        setIsResetting(false);
        setLeftovers(notDeleted);
        return;
      }
      await api.restartApp();
    } catch (err) {
      // CR-01/D-16/D-20a: der Backend-Fehler entscheidet ueber poolClosed,
      // nicht ein Teilstring der Meldung. Ein unbekannt geformter Fehler
      // (weder FactoryResetError noch String) gilt bewusst als poolClosed --
      // lieber ein ueberfluessiger Neustart als ein Weiterlaufen auf einem
      // moeglicherweise toten Pool.
      // Ausnahme D-36: Beim Abbruch wegen einer ausstehenden Löschung lief
      // factory_reset gar nicht, der Pool lebt.
      const normalized = isFactoryResetError(err)
        ? err
        : {
            message: typeof err === 'string' ? err : String(err),
            poolClosed: err !== PENDING_DELETE_ABORTED,
          };

      toast.error(`Reset fehlgeschlagen: ${normalized.message}`, {
        duration: Infinity,
      });

      if (normalized.poolClosed) {
        // D-16/D-20a: der Pool ist bereits tot -- die Meldung bleibt
        // dauerhaft lesbar, der Dialog wird gesperrt, der einzige Ausweg ist
        // der explizite "Neu starten"-Button (kein automatischer Neustart
        // mehr im catch).
        setIsResetting(false);
        setFatalError(normalized.message);
        return;
      }

      // Fehler VOR state.db.close() (z. B. Pfadaufloesung) -- der Pool lebt
      // noch, nichts wurde veraendert. Dialog bleibt bedienbar, kein
      // erzwungener Neustart.
      setIsResetting(false);
    }
  }

  const canReset = confirmText === 'RESET' && !isResetting;

  const inDataDir = resetFiles?.customDbInDataDir ?? false;
  // Die eigene Datenbank in Benutzung, falls sie den Reset übersteht. Ohne
  // geladene Liste ist offen, ob sie im App-Datenordner liegt: dann wird nichts
  // zugesagt.
  const keptDbPath = inDataDir || deleteCustomDb ? null : (resetFiles?.customDbPath ?? null);
  // SEC-09/D-21: was nach dem Reset sicher noch da ist.
  const preservedDbPath = resetFiles?.fallbackDbPath ?? keptDbPath;
  // Die Zähler stammen aus der Datenbank in Benutzung; bleibt sie erhalten,
  // werden sie nicht gelöscht.
  const countsHeading = !resetFiles
    ? 'Inhalt der aktuellen Datenbank:'
    : keptDbPath
      ? 'Nur mit dem Häkchen werden gelöscht:'
      : 'Es werden gelöscht:';
  // CR-B1: verschwindet mit dem App-Datenordner, obwohl es erhalten scheinen
  // könnte.
  const previousDbPath = resetFiles?.previousDbPath ?? null;
  const dataDirLosses = [
    ...(previousDbPath ? [previousDbPath] : []),
    ...(resetFiles?.dataDirBackups ?? []),
  ];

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
              Setzt die App auf den Werkszustand zurück.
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
            className="fixed left-1/2 top-1/2 z-[70] -translate-x-1/2 -translate-y-1/2 w-[460px] max-w-[95vw] max-h-[90vh] overflow-y-auto rounded-lg border border-border bg-card p-6 shadow-xl"
            aria-describedby="factory-reset-description"
          >
            {fatalError ? (
              /* ------------------------------------------------------------ */
              /* Fatal state — pool already closed, app cannot continue       */
              /* running (D-16/D-20a). Ton der UI-SPEC-Variante D; einziger   */
              /* Ausweg ist der Neustart-Button, kein Abbrechen/Schließen.    */
              /* ------------------------------------------------------------ */
              <>
                <AlertDialog.Title className="text-base font-semibold mb-1">
                  Zurücksetzen fehlgeschlagen
                </AlertDialog.Title>
                <AlertDialog.Description
                  id="factory-reset-description"
                  role="alert"
                  className="text-sm text-red-400 mt-2"
                >
                  {fatalError}
                </AlertDialog.Description>
                <p className="text-sm text-muted-foreground mt-3">
                  Die Datenbankverbindung ist bereits geschlossen — BandCal muss neu gestartet
                  werden, damit keine Daten verloren gehen.
                </p>
                <div className="mt-5 flex justify-end">
                  <button
                    type="button"
                    onClick={() => void api.restartApp()}
                    className="px-4 py-2 rounded-md text-white text-sm font-medium transition-colors flex items-center gap-2"
                    style={{ backgroundColor: '#DC2626' }}
                  >
                    Neu starten
                  </button>
                </div>
              </>
            ) : leftovers ? (
              <>
                <AlertDialog.Title className="text-base font-semibold mb-1">
                  App zurückgesetzt
                </AlertDialog.Title>
                <AlertDialog.Description
                  id="factory-reset-description"
                  className="text-sm text-muted-foreground mt-2"
                >
                  BandCal wurde zurückgesetzt. Diese Dateien ließen sich nicht löschen, bitte
                  entferne sie selbst:
                </AlertDialog.Description>
                <ul
                  aria-label="Nicht gelöschte Dateien"
                  className="mt-3 max-h-40 overflow-y-auto font-mono text-xs break-all"
                >
                  {leftovers.map((path) => (
                    <li key={path}>{path}</li>
                  ))}
                </ul>
                <div className="mt-5 flex justify-end">
                  <button
                    type="button"
                    onClick={() => void api.restartApp()}
                    className="px-4 py-2 rounded-md text-white text-sm font-medium transition-colors flex items-center gap-2"
                    style={{ backgroundColor: '#DC2626' }}
                  >
                    Neu starten
                  </button>
                </div>
              </>
            ) : isResetting ? (
              /* ------------------------------------------------------------ */
              /* Loading overlay — shown while reset is running               */
              /* ------------------------------------------------------------ */
              <div className="flex flex-col items-center justify-center py-8 gap-4">
                <Loader2 size={40} className="text-red-400 animate-spin" />
                <p className="text-sm text-muted-foreground text-center">
                  Daten werden gelöscht...
                  {preservedDbPath && (
                    <>
                      <br />
                      Die Datenbank unter „{preservedDbPath}“ bleibt erhalten.
                    </>
                  )}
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
                  BandCal wird auf den Werkszustand zurückgesetzt und startet neu. Was erhalten
                  bleibt, steht unten.
                </AlertDialog.Description>

                {/* Data count summary */}
                <div className="mt-4 rounded-md border border-border bg-muted/30 px-4 py-3">
                  <p className="text-xs font-medium text-muted-foreground uppercase tracking-wide mb-2">
                    {countsHeading}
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
                        Alle Einstellungen (SMTP, Absender)
                      </li>
                    </ul>
                  )}
                </div>

                {/* Custom-DB checkbox -- D-15: amber, not red, the option is
                    not the dangerous part, the reset is. Default AUS: ohne
                    Klick bleibt erhalten, was am Custom-Pfad liegt (siehe
                    Ladetext unten, der genau das sagt). */}
                {filesError && (
                  <div className="mt-4 text-xs">
                    <p className="text-red-400">{filesError}</p>
                    <p className="text-muted-foreground">
                      Eine eigene Datenbank außerhalb des App-Datenordners und die Sicherungen
                      daneben werden deshalb nicht gelöscht.
                    </p>
                  </div>
                )}
                {resetFiles?.customDbPath && inDataDir && (
                  <p className="mt-4 text-xs text-foreground break-all">
                    {`Deine eigene Datenbank unter „${resetFiles.customDbPath}“ liegt im App-Datenordner und wird in jedem Fall gelöscht, die Sicherungen daneben ebenfalls.`}
                  </p>
                )}
                {resetFiles?.fallbackDbPath && (
                  <p className="mt-4 text-xs text-foreground break-all">
                    {`Deine eigene Datenbank unter „${resetFiles.fallbackDbPath}“ ist gerade nicht in Benutzung und bleibt erhalten. Nach dem Zurücksetzen verwendet BandCal sie nicht mehr automatisch.`}
                  </p>
                )}
                {resetFiles?.customDbPath && !inDataDir && (
                  <div className="mt-4 rounded-md border border-amber-500/30 bg-amber-500/10 px-4 py-3">
                    <label htmlFor="delete-custom-db-checkbox" className="flex items-start gap-3">
                      <input
                        id="delete-custom-db-checkbox"
                        type="checkbox"
                        checked={deleteCustomDb}
                        onChange={(e) => setDeleteCustomDb(e.target.checked)}
                        aria-describedby="delete-custom-db-explainer"
                        className="h-4 w-4 rounded border-border text-primary focus:ring-primary accent-primary mt-0.5"
                      />
                      <span className="text-sm text-foreground">
                        Datenbank unter „
                        <span className="font-mono text-xs break-all">
                          {resetFiles.customDbPath}
                        </span>
                        “ und die Sicherungen daneben ebenfalls löschen
                      </span>
                    </label>
                    {resetFiles.files.length > 0 && (
                      <ul
                        aria-label="Dateien, die mitgelöscht werden"
                        className={`ml-7 my-1 font-mono text-xs text-foreground break-all${
                          resetFiles.files.length >= 8 ? ' max-h-32 overflow-y-auto' : ''
                        }`}
                      >
                        {resetFiles.files.map((name) => (
                          <li key={name}>{name}</li>
                        ))}
                      </ul>
                    )}
                    <p
                      id="delete-custom-db-explainer"
                      className="text-xs text-muted-foreground ml-7"
                    >
                      Ohne Häkchen bleiben diese Datenbank und die Sicherungen daneben erhalten —
                      sie können auch von einem anderen Bandmitglied genutzt werden.{' '}
                      <span>
                        Öffnest du sie später wieder, fragt BandCal einmal nach, ob es den
                        eingetragenen Servern deine Passwörter senden darf.
                      </span>
                    </p>
                  </div>
                )}

                {/* CR-B1: der Hinweis steht auch da, wenn die Liste fehlt. */}
                <div className="mt-4 text-xs text-foreground">
                  {dataDirLosses.length > 0 && (
                    <>
                      <p className="font-medium">
                        Im App-Datenordner werden in jedem Fall gelöscht:
                      </p>
                      <ul
                        aria-label="Dateien im App-Datenordner"
                        className={`my-1 font-mono break-all${
                          dataDirLosses.length >= 8 ? ' max-h-32 overflow-y-auto' : ''
                        }`}
                      >
                        {dataDirLosses.map((file) => (
                          <li key={file}>{file}</li>
                        ))}
                      </ul>
                    </>
                  )}
                  {previousDbPath && (
                    <p className="mb-1 text-red-400 break-all">
                      {`Die frühere Datenbank unter „${previousDbPath}“ ist gerade nicht in Benutzung, kann aber eigene Daten enthalten. Wenn du sie behalten willst, kopiere sie vorher in einen anderen Ordner, zusammen mit allen Dateien daneben, die mit „bandcal.sqlite-“ beginnen. Darin können die letzten Änderungen stehen.`}
                    </p>
                  )}
                  <p>
                    Der App-Datenordner wird beim Zurücksetzen immer gelöscht, samt automatischen
                    Sicherungen, einer dort liegenden früheren Datenbank und allem, was du selbst
                    dort abgelegt hast.
                  </p>
                </div>

                {/* D-20: gilt immer. */}
                <p className="mt-4 text-xs text-muted-foreground">
                  Andere Datenbanken und exportierte Sicherungen außerhalb des App-Datenordners
                  bleiben erhalten. BandCal kennt ihre Speicherorte nicht.
                </p>

                {/* Typed confirmation input */}
                <div className="mt-4 space-y-1.5">
                  <label
                    htmlFor="reset-confirm-input"
                    className="text-sm font-medium text-foreground"
                  >
                    Zur Bestätigung{' '}
                    <span className="font-mono font-semibold text-red-400">RESET</span> eintippen:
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
                  {/* CR-01-Fix (Rule 1): kein `AlertDialog.Action` -- das ist
                      intern `Dialog.Close` und schliesst per
                      `@radix-ui/react-slot`-`mergeProps` UNBEDINGT (kein
                      `preventDefault`-Check), sobald `handleReset` synchron
                      zurueckkehrt -- die `isResetting`/`fatalError`-Gates in
                      `handleOpenChange` sehen wegen React-Batching noch den
                      Stand VOR dem Klick und verhindern das Schliessen nicht.
                      Ein einfacher Button haelt den Dialog offen, bis der
                      Erfolgsfall die App neu startet oder ein Fehlerfall den
                      Dialog bewusst offen laesst (D-16/D-20a). */}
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
                </div>
              </>
            )}
          </AlertDialog.Content>
        </AlertDialog.Portal>
      </AlertDialog.Root>
    </>
  );
}
