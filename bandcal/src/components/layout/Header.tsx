import { useLocation } from 'react-router';
import { Sun, Moon } from 'lucide-react';
import { useTheme } from '../../hooks/useTheme';
import { Button } from '../ui/button';

const routeTitles: Record<string, string> = {
  '/': 'Dashboard',
  '/settings': 'Einstellungen',
};

export default function Header() {
  const { theme, toggle } = useTheme();
  const location = useLocation();

  const pageTitle = routeTitles[location.pathname] ?? 'BandCal';

  return (
    <header className="flex items-center justify-between h-14 px-6 border-b border-border bg-background shrink-0">
      {/* Page title */}
      <h2 className="text-lg font-semibold text-foreground">{pageTitle}</h2>

      {/* Actions */}
      <div className="flex items-center gap-2">
        {/* Sync placeholder — hidden in Phase 1 */}
        {/* <Button variant="outline" size="sm" disabled>Alle Feeds synchen</Button> */}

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
