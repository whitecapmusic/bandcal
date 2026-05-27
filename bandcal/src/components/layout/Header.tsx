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

const routeTitles: Record<string, string> = {
  '/': 'Dashboard',
  '/members': 'Mitglieder',
  '/events': 'Termine',
  '/calendar': 'Kalender',
  '/blockers': 'Sperrtermine',
  '/settings': 'Einstellungen',
};

export default function Header() {
  const { theme, toggle } = useTheme();
  const location = useLocation();
  const { isSyncing, lastSyncAt, triggerSync, triggerSyncAndNotify, cancel } = useSyncState();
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
      void triggerSync();
    }
  }

  function handleSyncOnly() {
    setShowSyncConfirm(false);
    void triggerSync();
  }

  function handleSyncAndNotify() {
    setShowSyncConfirm(false);
    void triggerSyncAndNotify();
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
          <span
            aria-live="polite"
            aria-atomic="true"
            className="text-xs text-muted-foreground"
          >
            Letzter Sync:{' '}
            {formatDistanceToNow(new Date(lastSyncAt), { addSuffix: true, locale: de })}
          </span>
        )}

        {/* Sync button OR Cancel button */}
        {isSyncing ? (
          <Button
            variant="outline"
            size="sm"
            onClick={cancel}
            aria-label="Laufende Synchronisation abbrechen"
          >
            <X size={14} className="mr-1" />
            Abbrechen
          </Button>
        ) : (
          <Button
            variant="outline"
            size="sm"
            onClick={handleSyncClick}
            aria-label="Alle Feeds synchronisieren"
          >
            <RefreshCw size={14} className="mr-1" />
            Alle Feeds synchen
          </Button>
        )}

        {/* Theme toggle */}
        <Button
          variant="ghost"
          size="icon"
          onClick={toggle}
          title={theme === 'dark' ? 'Zu Hellmodus wechseln' : 'Zu Dunkelmodus wechseln'}
          aria-label={theme === 'dark' ? 'Zu Hellmodus wechseln' : 'Zu Dunkelmodus wechseln'}
          className="text-muted-foreground hover:text-foreground"
        >
          {theme === 'dark' ? <Sun size={18} /> : <Moon size={18} />}
        </Button>
      </div>

      {/* Sync confirmation dialog */}
      <AlertDialog.Root open={showSyncConfirm} onOpenChange={setShowSyncConfirm}>
        <AlertDialog.Portal>
          <AlertDialog.Overlay className="fixed inset-0 z-[70] bg-black/50" />
          <AlertDialog.Content className="fixed left-1/2 top-1/2 z-[70] -translate-x-1/2 -translate-y-1/2 w-[440px] rounded-lg border border-border bg-card p-6 shadow-xl">
            <AlertDialog.Title className="text-base font-semibold mb-2">
              Synchronisieren und E-Mails versenden
            </AlertDialog.Title>
            <AlertDialog.Description className="text-sm text-muted-foreground mb-5">
              Termine werden mit iCloud synchronisiert. Fuer neue und geaenderte Gig-Termine werden
              automatisch E-Mail-Einladungen an alle zugewiesenen Mitglieder versendet.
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
