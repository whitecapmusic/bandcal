import { useState, useEffect } from 'react';
import { useLocation } from 'react-router';
import { Sun, Moon, RefreshCw, X } from 'lucide-react';
import { formatDistanceToNow } from 'date-fns';
import { de } from 'date-fns/locale';
import { useTheme } from '../../hooks/useTheme';
import { useSyncState } from '../../hooks/useSyncState';
import { Button } from '../ui/button';

const routeTitles: Record<string, string> = {
  '/': 'Dashboard',
  '/members': 'Mitglieder',
  '/events': 'Termine',
  '/blockers': 'Sperrtermine',
  '/settings': 'Einstellungen',
};

export default function Header() {
  const { theme, toggle } = useTheme();
  const location = useLocation();
  const { isSyncing, lastSyncAt, triggerSync, cancel } = useSyncState();
  const [, setTick] = useState(0);

  useEffect(() => {
    if (isSyncing || !lastSyncAt) return;
    const id = setInterval(() => setTick((t) => t + 1), 60_000);
    return () => clearInterval(id);
  }, [isSyncing, lastSyncAt]);

  const pageTitle = routeTitles[location.pathname] ?? 'BandCal';

  return (
    <header className="flex items-center justify-between h-14 px-6 border-b border-border bg-background shrink-0">
      {/* Page title */}
      <h2 className="text-lg font-semibold text-foreground">{pageTitle}</h2>

      {/* Actions */}
      <div className="flex items-center gap-2">
        {/* Last sync label */}
        {lastSyncAt && (
          <span className="text-xs text-muted-foreground">
            Letzter Sync:{' '}
            {formatDistanceToNow(new Date(lastSyncAt), { addSuffix: true, locale: de })}
          </span>
        )}

        {/* Sync button OR Cancel button */}
        {isSyncing ? (
          <Button variant="outline" size="sm" onClick={cancel}>
            <X size={14} className="mr-1" />
            Abbrechen
          </Button>
        ) : (
          <Button variant="outline" size="sm" onClick={triggerSync}>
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
          className="text-muted-foreground hover:text-foreground"
        >
          {theme === 'dark' ? <Sun size={18} /> : <Moon size={18} />}
        </Button>
      </div>
    </header>
  );
}
