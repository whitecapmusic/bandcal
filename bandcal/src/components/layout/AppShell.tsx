import { useEffect } from 'react';
import { Outlet, useLocation, useNavigate } from 'react-router';
import { ErrorBoundary } from 'react-error-boundary';
import Sidebar from './Sidebar';
import Header from './Header';
import { ErrorFallback } from './ErrorFallback';
import { Toaster } from '../ui/sonner';
import { SyncProvider, useSyncState } from '../../hooks/useSyncState';
import { SettingsProvider } from '../../hooks/useSettings';

// Nav paths matching sidebar order: Dashboard, Mitglieder, Sperrtermine, Termine, Kalender, Einstellungen
const NAV_PATHS = ['/', '/members', '/blockers', '/events', '/calendar', '/settings'];

function AppShellInner() {
  const location = useLocation();
  const navigate = useNavigate();
  const { triggerFullSync } = useSyncState();

  useEffect(() => {
    function handleKeyDown(e: KeyboardEvent) {
      if (!e.ctrlKey) return;

      // Guard: do not fire when focus is in input/textarea/select or contentEditable
      const tag = (e.target as HTMLElement).tagName;
      if (['INPUT', 'TEXTAREA', 'SELECT'].includes(tag)) return;
      if ((e.target as HTMLElement).isContentEditable) return;

      if (e.key === 'n' || e.key === 'N') {
        e.preventDefault();
        void navigate('/events?new=true');
        return;
      }

      if (e.key === 's' || e.key === 'S') {
        e.preventDefault();
        void triggerFullSync(false);
        return;
      }

      const num = Number(e.key);
      if (num >= 1 && num <= 6) {
        e.preventDefault();
        void navigate(NAV_PATHS[num - 1]);
      }
    }

    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [navigate, triggerFullSync]);

  return (
    <div className="flex h-screen w-screen overflow-hidden bg-background text-foreground">
      <Sidebar />
      <div className="flex flex-col flex-1 min-w-0 overflow-hidden">
        <Header />
        {/* key causes remount on route change, triggering the page-enter CSS animation */}
        <main key={location.pathname} className="flex-1 overflow-y-auto page-enter">
          <ErrorBoundary
            FallbackComponent={ErrorFallback}
            onReset={() => window.location.reload()}
            resetKeys={[location.pathname]}
          >
            <Outlet />
          </ErrorBoundary>
        </main>
      </div>
    </div>
  );
}

export default function AppShell() {
  return (
    <SettingsProvider>
      <SyncProvider>
        <AppShellInner />
        <Toaster position="bottom-right" richColors />
      </SyncProvider>
    </SettingsProvider>
  );
}
