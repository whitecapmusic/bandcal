import { Suspense, useEffect, useRef, useState } from 'react';
import { Outlet, useLocation, useNavigate } from 'react-router';
import { ErrorBoundary } from 'react-error-boundary';
import { TriangleAlert } from 'lucide-react';
import { toast } from 'sonner';
import Sidebar from './Sidebar';
import Header from './Header';
import { ErrorFallback } from './ErrorFallback';
import { SearchDialog } from './SearchDialog';
import { Toaster } from '../ui/sonner';
import { IcloudTransferDialog } from '../icloud/IcloudTransferDialog';
import { SyncProvider, useSyncState } from '../../hooks/useSyncState';
import { SettingsProvider, useSettings } from '../../hooks/useSettings';
import { api, type Settings, type StartupStatus } from '../../lib/api';
import { fallbackBannerText } from '../../lib/startupBanner';
import { hasTextContextMenu, isAnyDialogOpen, isInputDialogOpen } from '../../lib/shortcuts';

// Nav paths matching sidebar order: Dashboard, Mitglieder, Sperrtermine, Termine, Kalender, Einstellungen
const NAV_PATHS = ['/', '/members', '/blockers', '/events', '/calendar', '/settings'];

interface UnconfirmedServer {
  tab: 'icloud' | 'email';
  text: string;
  server: string;
}

/**
 * D-25: die Kanäle, deren gespeichertes Passwort an einen nicht bestätigten Server ginge.
 * Ohne lesbares Passwort gibt es nichts zu senden.
 */
function unconfirmedServers(settings: Settings | null): UnconfirmedServer[] {
  if (!settings) return [];
  const found: UnconfirmedServer[] = [];
  const { caldav_server: caldav, smtp_server: smtp } = settings;
  if (caldav.state === 'unconfirmed' && settings.caldav_password_state === 'set') {
    const origins = [...new Set([caldav.entered, caldav.home].filter(Boolean))];
    found.push({
      tab: 'icloud',
      text: 'Der Kalenderserver ist noch nicht bestätigt. BandCal hat nichts gesendet.',
      server: origins.join(', ') || 'Adresse nicht lesbar',
    });
  }
  if (smtp.state === 'unconfirmed' && settings.smtp_password_state === 'set') {
    found.push({
      tab: 'email',
      text: 'Der Mailserver ist noch nicht bestätigt. BandCal hat nichts gesendet.',
      server: `${smtp.host} · Port ${smtp.port}`,
    });
  }
  return found;
}

function AppShellInner() {
  const location = useLocation();
  const navigate = useNavigate();
  const { triggerFullSync, isSyncing } = useSyncState();
  const { settings, refreshSettings } = useSettings();
  const servers = unconfirmedServers(settings);
  const [startupStatus, setStartupStatus] = useState<StartupStatus | null>(null);
  const [searchOpen, setSearchOpen] = useState(false);
  // Guards against a double toast on React-StrictMode double-mount -- the
  // effect below must show the D-14 post-import warning exactly once.
  const credentialWarningShown = useRef(false);

  // D-05/D-14: Startzustand vom Backend holen -- ein nicht erreichbarer
  // Statuscommand darf die Oberflaeche nicht blockieren (Bestandsmuster
  // DatabasePathSection.tsx, `.catch(() => {})`).
  useEffect(() => {
    api
      .getStartupStatus()
      .then((status) => {
        setStartupStatus(status);
        if (status.credentialsUnreadable && !credentialWarningShown.current) {
          credentialWarningShown.current = true;
          toast.warning('Zugangsdaten nicht lesbar', {
            description:
              'Die importierten SMTP-/iCloud-Passwörter wurden auf einem anderen Windows-Benutzer oder Rechner verschlüsselt. Sie bleiben unverändert gespeichert und müssen in den Einstellungen neu eingegeben werden.',
            duration: Infinity,
            action: {
              label: 'Einstellungen öffnen',
              // Per Alt+T auch über einem offenen Dialog auslösbar: Navigieren baute ihn
              // samt Eingaben ab. Mit `preventDefault` lässt sonner die Meldung stehen.
              onClick: (e) => {
                if (isInputDialogOpen()) {
                  e.preventDefault();
                  return;
                }
                void navigate('/settings');
              },
            },
          });
          // D-14: Backend-Einmal-Flag quittieren -- ohne Quittung erscheint
          // die Meldung beim naechsten Start erneut (sichere Seite).
          void api.ackCredentialWarning();
        }
      })
      .catch(() => {});
  }, [navigate]);

  // Ein Sync kann die Datenbank verändert haben: danach neu laden.
  const wasSyncingRef = useRef(isSyncing);
  useEffect(() => {
    if (wasSyncingRef.current && !isSyncing) void refreshSettings();
    wasSyncingRef.current = isSyncing;
  }, [isSyncing, refreshSettings]);

  useEffect(() => {
    function handleKeyDown(e: KeyboardEvent) {
      if (!e.ctrlKey) return;

      // Guard: do not fire when focus is in input/textarea/select or contentEditable
      const tag = (e.target as HTMLElement).tagName;
      if (['INPUT', 'TEXTAREA', 'SELECT'].includes(tag)) return;
      if ((e.target as HTMLElement).isContentEditable) return;

      const isNew = e.key === 'n' || e.key === 'N';
      const isSync = e.key === 's' || e.key === 'S';
      const num = Number(e.key);
      const isNav = e.key.length === 1 && num >= 1 && num <= 6;
      if (!isNew && !isSync && !isNav) return;

      // UI-01 (D-04/D-08): bei offenem Dialog bleibt das Kuerzel stumm inert
      // (kein Toast, UI-SPEC S3). preventDefault verhindert Browser-Defaults
      // wie Strg+S/Strg+N. Entscheidung zur Tastenzeit aus dem DOM.
      if (isAnyDialogOpen()) {
        e.preventDefault();
        return;
      }

      if (isNew) {
        e.preventDefault();
        void navigate('/events?new=true');
        return;
      }

      if (isSync) {
        e.preventDefault();
        void triggerFullSync(false);
        return;
      }

      e.preventDefault();
      void navigate(NAV_PATHS[num - 1]);
    }

    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [navigate, triggerFullSync]);

  // D-27: Strg+F sucht, auch aus Eingabefeldern. F3 und Strg+G werden nur
  // unterdrückt, damit sich die eingebaute Suche von WebView2 nie öffnet. Eigener
  // Effekt in der Capture-Phase, damit kein Feld die Taste vorher abfängt.
  // `altKey` ausgenommen: AltGr meldet sich als Strg+Alt.
  useEffect(() => {
    function handleFindKey(e: KeyboardEvent) {
      const ctrl = e.ctrlKey && !e.altKey;
      const key = e.key.toLowerCase();
      const isSearch = ctrl && key === 'f';
      if (!isSearch && !(ctrl && key === 'g') && e.key !== 'F3') return;
      e.preventDefault();
      if (isSearch && !isAnyDialogOpen()) setSearchOpen(true);
    }

    window.addEventListener('keydown', handleFindKey, true);
    return () => window.removeEventListener('keydown', handleFindKey, true);
  }, []);

  // D-11: "Zurück" und "Vorwärts" von WebView2 (Alt+Pfeil, Seitentasten der Maus)
  // würden den offenen Dialog samt Eingaben abbauen. Eigener Effekt, weil
  // handleKeyDown ohne Strg sofort aussteigt. Capture-Phase, damit kein Feld das
  // Ereignis vorher abfängt. Gegen den Seitenwechsel wirkt bei der Maus nur
  // `preventDefault` auf `mouseup` (Probe in 15-01). Radix schließt neben dem Dialog
  // aber schon beim `pointerdown`, danach wäre beim `mouseup` keiner mehr offen.
  // Deshalb dort nur die Weitergabe stoppen: `preventDefault` auf `pointerdown`
  // würde `mousedown` und `mouseup` unterdrücken.
  useEffect(() => {
    function blockHistoryKey(e: KeyboardEvent) {
      if (!e.altKey || (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight')) return;
      if (isAnyDialogOpen()) e.preventDefault();
    }

    const isHistoryButton = (e: MouseEvent) => e.button === 3 || e.button === 4;

    function keepDialogOpen(e: PointerEvent) {
      if (isHistoryButton(e) && isAnyDialogOpen()) e.stopPropagation();
    }

    function blockHistoryButton(e: MouseEvent) {
      if (isHistoryButton(e) && isAnyDialogOpen()) e.preventDefault();
    }

    // „Zurück“ und „Aktualisieren“ im Menü von WebView2 verwürfen die Eingaben ohne Rückfrage.
    function blockPageMenu(e: MouseEvent) {
      if (isInputDialogOpen() && !hasTextContextMenu(e)) e.preventDefault();
    }

    window.addEventListener('keydown', blockHistoryKey, true);
    window.addEventListener('pointerdown', keepDialogOpen, true);
    window.addEventListener('mouseup', blockHistoryButton, true);
    window.addEventListener('contextmenu', blockPageMenu, true);
    return () => {
      window.removeEventListener('keydown', blockHistoryKey, true);
      window.removeEventListener('pointerdown', keepDialogOpen, true);
      window.removeEventListener('mouseup', blockHistoryButton, true);
      window.removeEventListener('contextmenu', blockPageMenu, true);
    };
  }, []);

  return (
    <div className="flex h-screen w-screen overflow-hidden bg-background text-foreground">
      <Sidebar />
      <div className="flex flex-col flex-1 min-w-0 overflow-hidden">
        <Header />
        {/* D-05: eigenes Geschwisterelement zwischen Header und main -- main
            remountet bei jedem Routenwechsel (key={location.pathname}),
            dieser Banner soll die Navigation strukturell überleben. Nicht
            schließbar, solange die Sitzung läuft. */}
        {startupStatus?.fallbackActive === true && (
          <div
            role="status"
            aria-live="polite"
            className="shrink-0 flex items-start gap-2 border-b border-amber-500/30 bg-amber-500/10 px-6 py-2"
          >
            <TriangleAlert
              size={16}
              className="shrink-0 mt-0.5 text-amber-600 dark:text-amber-400"
            />
            <div className="min-w-0 flex-1">
              <p className="text-xs text-amber-700 dark:text-amber-300">
                {fallbackBannerText(startupStatus.fallbackReason)}
              </p>
              <p className="font-mono text-xs text-amber-700/80 dark:text-amber-300/80 break-all">
                {startupStatus.requestedPath}
              </p>
            </div>
            <button
              type="button"
              onClick={() => void navigate('/settings')}
              className="ml-auto shrink-0 whitespace-nowrap text-xs text-amber-700 dark:text-amber-300 underline underline-offset-2"
            >
              Einstellungen öffnen
            </button>
          </div>
        )}
        {/* D-25: nicht schließbar, bis der Server bestätigt oder geändert ist. */}
        {servers.length > 0 && (
          <div
            role="status"
            aria-label="Server noch nicht bestätigt"
            className="shrink-0 border-b border-amber-500/30 bg-amber-500/10 px-6 py-2 space-y-2"
          >
            {servers.map((entry) => (
              <div key={entry.tab} className="flex items-start gap-2">
                <TriangleAlert
                  size={16}
                  className="shrink-0 mt-0.5 text-amber-600 dark:text-amber-400"
                />
                <div className="min-w-0 flex-1">
                  <p className="text-xs text-amber-700 dark:text-amber-300">{entry.text}</p>
                  <p className="font-mono text-xs text-foreground break-all">{entry.server}</p>
                </div>
                <button
                  type="button"
                  onClick={() => {
                    // Hinweis und Seite sollen denselben Server zeigen.
                    void refreshSettings();
                    void navigate('/settings', { state: { tab: entry.tab } });
                  }}
                  className="ml-auto shrink-0 whitespace-nowrap text-xs text-amber-700 dark:text-amber-300 underline underline-offset-2"
                >
                  Server prüfen
                </button>
              </div>
            ))}
          </div>
        )}
        {/* key causes remount on route change, triggering the page-enter CSS animation */}
        <main key={location.pathname} className="flex-1 overflow-y-auto page-enter">
          <ErrorBoundary
            FallbackComponent={ErrorFallback}
            onReset={() => window.location.reload()}
            resetKeys={[location.pathname]}
          >
            {/* D-15: leer, solange eine Seite lädt. Ladefehler fängt die Grenze darüber. */}
            <Suspense fallback={null}>
              <Outlet />
            </Suspense>
          </ErrorBoundary>
        </main>
      </div>
      <SearchDialog open={searchOpen} onOpenChange={setSearchOpen} />
    </div>
  );
}

export default function AppShell() {
  return (
    <SettingsProvider>
      <SyncProvider>
        <AppShellInner />
        {/* D-32: neben `main`, damit ein Routenwechsel die Rückfrage nicht neu aufbaut. */}
        <IcloudTransferDialog />
        <Toaster position="bottom-right" richColors />
      </SyncProvider>
    </SettingsProvider>
  );
}
