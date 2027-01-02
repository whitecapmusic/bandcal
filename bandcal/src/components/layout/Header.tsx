import { useState, useEffect, useMemo } from 'react';
import { useLocation } from 'react-router';
import { Sun, Moon, RefreshCw, X } from 'lucide-react';
import { AlertDialog } from 'radix-ui';
import { formatDistanceToNow } from 'date-fns';
import { de } from 'date-fns/locale';
import { useTheme } from '../../hooks/useTheme';
import { useSyncState } from '../../hooks/useSyncState';
import { useSettings } from '@/hooks/useSettings';
import { Button } from '../ui/button';
import { cn } from '@/lib/utils';

const routeTitles: Record<string, string> = {
  '/': 'Dashboard',
  '/members': 'Mitglieder',
  '/events': 'Termine',
  '/calendar': 'Kalender',
  '/blockers': 'Sperrtermine',
  '/settings': 'Einstellungen',
};

/** Eines von zwei übereinanderliegenden Symbolen ist zu sehen. */
function iconState(visible: boolean) {
  return visible ? 'opacity-100 scale-100' : 'opacity-0 scale-75';
}

export default function Header() {
  const { theme, toggle } = useTheme();
  const location = useLocation();
  const { isSyncing, lastSyncAt, triggerFullSync, cancel } = useSyncState();
  const [, setTick] = useState(0);
  const [showSyncConfirm, setShowSyncConfirm] = useState(false);

  useEffect(() => {
    if (isSyncing || !lastSyncAt) return;
    const id = setInterval(() => setTick((t) => t + 1), 60_000);
    return () => clearInterval(id);
  }, [isSyncing, lastSyncAt]);

  // Check if auto-send should be offered (setting on + SMTP configured + CalDAV connected).
  // useMemo (not useState + useEffect): the prior pattern introduced one render
  // frame where autoSendEnabled was stale relative to settings, so handleSyncClick
  // could trigger the no-confirmation path right after auto-send was turned on.
  const { settings } = useSettings();
  const autoSendEnabled = useMemo(() => {
    if (!settings) return false;
    const smtpConfigured = settings.smtp_host.trim() !== '';
    const caldavConnected = settings.caldav_connected === 1;
    return settings.auto_send_mail_on_sync === 1 && smtpConfigured && caldavConnected;
  }, [settings]);

  function handleSyncClick() {
    if (autoSendEnabled) {
      setShowSyncConfirm(true);
    } else {
      void triggerFullSync(false);
    }
  }

  function handleSyncOnly() {
    setShowSyncConfirm(false);
    void triggerFullSync(false);
  }

  function handleSyncAndNotify() {
    setShowSyncConfirm(false);
    void triggerFullSync(true);
  }

  const pageTitle = routeTitles[location.pathname] ?? 'BandCal';

  return (
    <header className="flex items-center justify-between h-14 px-6 border-b border-border bg-background shrink-0">
      {/* Page title */}
      <h2 className="text-lg font-semibold text-foreground">{pageTitle}</h2>

      {/* Actions */}
      <div className="flex items-center gap-2">
        {/* Last sync label */}
        {lastSyncAt && (
          <span aria-live="polite" aria-atomic="true" className="text-xs text-muted-foreground">
            Letzter Sync:{' '}
            {formatDistanceToNow(new Date(lastSyncAt), { addSuffix: true, locale: de })}
          </span>
        )}

        {/* Ein Knopf für beide Zustände, damit die Symbole überblenden können (D-20).
            px-2.5, weil has-[>svg] durch die Symbolhülle nicht mehr greift. */}
        <Button
          variant="outline"
          size="sm"
          onClick={isSyncing ? cancel : handleSyncClick}
          aria-label={
            isSyncing ? 'Laufende Synchronisation abbrechen' : 'Alle Feeds synchronisieren'
          }
          className="px-2.5"
        >
          <span aria-hidden="true" className="relative size-4 mr-1">
            <RefreshCw
              size={14}
              className={cn('icon-crossfade absolute inset-0', iconState(!isSyncing))}
            />
            <X size={14} className={cn('icon-crossfade absolute inset-0', iconState(isSyncing))} />
          </span>
          {isSyncing ? 'Abbrechen' : 'Alle Feeds synchen'}
        </Button>

        {/* Theme toggle */}
        <Button
          variant="ghost"
          size="icon"
          onClick={toggle}
          title={theme === 'dark' ? 'Zu Hellmodus wechseln' : 'Zu Dunkelmodus wechseln'}
          aria-label={theme === 'dark' ? 'Zu Hellmodus wechseln' : 'Zu Dunkelmodus wechseln'}
          className="text-muted-foreground hover:text-foreground"
        >
          <span aria-hidden="true" className="relative size-4">
            <Sun
              size={18}
              className={cn('icon-crossfade absolute inset-0', iconState(theme === 'dark'))}
            />
            <Moon
              size={18}
              className={cn('icon-crossfade absolute inset-0', iconState(theme !== 'dark'))}
            />
          </span>
        </Button>
      </div>

      {/* Sync confirmation dialog */}
      <AlertDialog.Root open={showSyncConfirm} onOpenChange={setShowSyncConfirm}>
        <AlertDialog.Portal>
          <AlertDialog.Overlay className="fixed inset-0 z-[70] bg-black/50" />
          <AlertDialog.Content className="fixed left-1/2 top-1/2 z-[70] -translate-x-1/2 -translate-y-1/2 w-[600px] rounded-lg border border-border bg-card p-6 shadow-xl">
            <AlertDialog.Title className="text-base font-semibold mb-2">
              Synchronisieren und E-Mails versenden
            </AlertDialog.Title>
            <AlertDialog.Description className="text-sm text-muted-foreground mb-5">
              Termine werden mit iCloud synchronisiert. Für neue und geänderte Gig-Termine werden
              automatisch E-Mail-Einladungen an alle zugewiesenen Mitglieder versendet. Termine, die
              in iCloud gelöscht wurden, werden in BandCal abgesagt. Dafür gehen Absagen per E-Mail
              raus, auch wenn du den Termin nur in einen anderen Kalender verschoben hast.
            </AlertDialog.Description>
            <div className="flex justify-end gap-2">
              <AlertDialog.Cancel asChild>
                <Button variant="outline" size="sm">
                  Abbrechen
                </Button>
              </AlertDialog.Cancel>
              <Button variant="outline" size="sm" onClick={handleSyncOnly}>
                Nur synchronisieren
              </Button>
              <AlertDialog.Action asChild>
                <Button size="sm" onClick={handleSyncAndNotify}>
                  Synchronisieren & E-Mails senden
                </Button>
              </AlertDialog.Action>
            </div>
          </AlertDialog.Content>
        </AlertDialog.Portal>
      </AlertDialog.Root>
    </header>
  );
}
