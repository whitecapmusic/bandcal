import { useState, useEffect, type ComponentProps } from 'react';
import { NavLink } from 'react-router';
import {
  LayoutDashboard,
  Users,
  Calendar,
  Settings,
  ChevronLeft,
  ChevronRight,
  CalendarOff,
  CalendarDays,
  Keyboard,
} from 'lucide-react';
import { useSidebar } from '../../hooks/useSidebar';
import { api } from '../../lib/api';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '../ui/tooltip';
import { cn } from '../../lib/utils';
import { ShortcutsDialog } from './ShortcutsDialog';

const navItems = [
  { to: '/', label: 'Dashboard', icon: LayoutDashboard, end: true, shortcut: 'Strg+1' },
  { to: '/members', label: 'Mitglieder', icon: Users, end: false, shortcut: 'Strg+2' },
  { to: '/blockers', label: 'Sperrtermine', icon: CalendarOff, end: false, shortcut: 'Strg+3' },
  { to: '/events', label: 'Termine', icon: Calendar, end: false, shortcut: 'Strg+4' },
  { to: '/calendar', label: 'Kalender', icon: CalendarDays, end: false, shortcut: 'Strg+5' },
  { to: '/settings', label: 'Einstellungen', icon: Settings, end: false, shortcut: 'Strg+6' },
];

// `TooltipTrigger asChild` verbindet `className` als Zeichenkette. Die Klassen-Funktion
// steht deshalb hier unter dem Slot, dessen Props (ref, Handler, aria) an den Link gehen.
function SidebarLink({
  collapsed,
  ...props
}: Omit<ComponentProps<typeof NavLink>, 'className'> & { collapsed: boolean }) {
  return (
    <NavLink
      {...props}
      className={({ isActive }) =>
        cn(
          'relative flex items-center gap-3 h-10 px-4 rounded-none text-sm font-medium',
          'hover:bg-sidebar-accent/10 hover:text-sidebar-accent transition-colors',
          isActive ? 'text-sidebar-accent bg-sidebar-accent/10' : 'text-sidebar-foreground/70',
          collapsed && 'justify-center px-0',
        )
      }
    />
  );
}

export default function Sidebar() {
  const { collapsed, toggle } = useSidebar();
  const [logoData, setLogoData] = useState<string | null>(null);
  const [shortcutsOpen, setShortcutsOpen] = useState(false);

  useEffect(() => {
    function loadLogo() {
      api
        .getBandLogo()
        .then((data) => {
          setLogoData(data ? 'data:image/png;base64,' + data : null);
        })
        .catch(() => {
          /* silent — non-critical */
        });
    }
    loadLogo();
    window.addEventListener('bandcal:logo-changed', loadLogo);
    return () => window.removeEventListener('bandcal:logo-changed', loadLogo);
  }, []);

  return (
    <TooltipProvider delayDuration={300}>
      <aside
        className={cn(
          'relative flex flex-col h-full bg-sidebar border-r border-sidebar-border',
          'transition-all duration-200 ease-in-out shrink-0',
          collapsed ? 'w-[60px]' : 'w-[200px]',
        )}
      >
        {/* Logo */}
        <div className="flex items-center h-14 px-4 border-b border-sidebar-border shrink-0 overflow-hidden">
          {collapsed ? (
            logoData ? (
              <img src={logoData} alt="Logo" className="h-7 w-7 rounded object-cover mx-auto" />
            ) : (
              <span className="text-primary font-bold text-lg tracking-wider w-full text-center">
                BC
              </span>
            )
          ) : (
            <div className="flex items-center gap-2">
              {logoData && (
                <img src={logoData} alt="Logo" className="h-7 w-7 rounded object-cover shrink-0" />
              )}
              <span className="text-primary font-bold text-xl tracking-wide whitespace-nowrap">
                BandCal
              </span>
            </div>
          )}
        </div>

        {/* Nav items */}
        <nav className="flex-1 py-3 space-y-1 overflow-hidden">
          {navItems.map(({ to, label, icon: Icon, end, shortcut }) => (
            <Tooltip key={to}>
              <TooltipTrigger asChild>
                <SidebarLink
                  to={to}
                  end={end}
                  collapsed={collapsed}
                  aria-label={collapsed ? label : undefined}
                >
                  {({ isActive }) => (
                    <>
                      {/* Active accent bar */}
                      {isActive && (
                        <span className="absolute left-0 top-1 bottom-1 w-[3px] rounded-r-full bg-sidebar-accent" />
                      )}
                      <Icon size={18} strokeWidth={isActive ? 2.5 : 2} className="shrink-0" />
                      {!collapsed && <span className="truncate">{label}</span>}
                    </>
                  )}
                </SidebarLink>
              </TooltipTrigger>
              <TooltipContent side="right" sideOffset={8}>
                {collapsed ? `${label} (${shortcut})` : shortcut}
              </TooltipContent>
            </Tooltip>
          ))}
        </nav>

        <div className="shrink-0 py-3 space-y-1 border-t border-sidebar-border">
          {/* D-28: Übersicht der Tastenkürzel */}
          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                onClick={() => setShortcutsOpen(true)}
                className={cn(
                  'flex items-center justify-center h-8 w-8 mx-auto rounded-md',
                  'text-sidebar-foreground/50 hover:text-sidebar-foreground',
                  'hover:bg-sidebar-accent/10 transition-colors',
                )}
                aria-label="Tastenkürzel"
              >
                <Keyboard size={16} />
              </button>
            </TooltipTrigger>
            <TooltipContent side="right" sideOffset={8}>
              Tastenkürzel
            </TooltipContent>
          </Tooltip>

          {/* Collapse toggle button */}
          <button
            onClick={toggle}
            className={cn(
              'flex items-center justify-center h-8 w-8 mx-auto rounded-md',
              'text-sidebar-foreground/50 hover:text-sidebar-foreground',
              'hover:bg-sidebar-accent/10 transition-colors',
            )}
            title={collapsed ? 'Sidebar aufklappen' : 'Sidebar zuklappen'}
            aria-label={collapsed ? 'Sidebar aufklappen' : 'Sidebar zuklappen'}
          >
            {collapsed ? <ChevronRight size={16} /> : <ChevronLeft size={16} />}
          </button>
        </div>
      </aside>
      <ShortcutsDialog open={shortcutsOpen} onOpenChange={setShortcutsOpen} />
    </TooltipProvider>
  );
}
