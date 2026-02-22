import { Outlet, useLocation } from 'react-router';
import Sidebar from './Sidebar';
import Header from './Header';

export default function AppShell() {
  const location = useLocation();

  return (
    <div className="flex h-screen w-screen overflow-hidden bg-background text-foreground">
      <Sidebar />
      <div className="flex flex-col flex-1 min-w-0 overflow-hidden">
        <Header />
        {/* key causes remount on route change, triggering the page-enter CSS animation */}
        <main key={location.pathname} className="flex-1 overflow-y-auto page-enter">
          <Outlet />
        </main>
      </div>
    </div>
  );
}
