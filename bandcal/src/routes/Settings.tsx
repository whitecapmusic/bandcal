import { useState, useEffect, useRef } from 'react';
import { useLocation } from 'react-router';
import { Settings as SettingsIcon, Mail, Cloud } from 'lucide-react';
import { GeneralTab } from '@/components/settings/GeneralTab';
import { EmailTab } from '@/components/settings/EmailTab';
import { CalDavSection } from '@/components/settings/CalDavSection';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { showApiError } from '@/lib/errors';
import { useSettings } from '@/hooks/useSettings';
import { useSyncState } from '@/hooks/useSyncState';

type TabId = 'allgemein' | 'email' | 'icloud';

interface NavTab {
  id: TabId;
  label: string;
  icon: React.ReactNode;
}

const TABS: NavTab[] = [
  { id: 'allgemein', label: 'Allgemein', icon: <SettingsIcon size={16} /> },
  { id: 'email', label: 'E-Mail', icon: <Mail size={16} /> },
  { id: 'icloud', label: 'iCloud', icon: <Cloud size={16} /> },
];

// Überschreibt den Wrapper mit denselben Varianten-Präfixen, sonst behält tailwind-merge beide.
const TRIGGER_CLASSES = [
  'relative h-auto flex-none gap-2.5 border-0 px-3 py-2 transition-colors',
  'text-muted-foreground dark:text-muted-foreground hover:bg-secondary hover:text-foreground',
  'data-[state=active]:bg-primary/10 data-[state=active]:text-primary',
  'dark:data-[state=active]:bg-primary/10 dark:data-[state=active]:text-primary',
  'group-data-[variant=default]/tabs-list:data-[state=active]:shadow-none',
].join(' ');

/**
 * Radix wechselt schon beim Drücken der Maustaste und hängt das Panel aus, bevor das Feld
 * darin den Fokus verliert. Die Felder speichern aber erst beim Verlassen.
 */
function leaveFocusedField(event: React.MouseEvent) {
  if (event.button !== 0 || event.ctrlKey) return;
  if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
}

/** Der Reiter, den ein Verweis auf die Einstellungen mitgibt. */
function requestedTab(state: unknown): TabId | undefined {
  const tab = (state as { tab?: unknown } | null)?.tab;
  return TABS.find((t) => t.id === tab)?.id;
}

export default function SettingsPage() {
  const location = useLocation();
  const { isSyncing } = useSyncState();
  const [activeTab, setActiveTab] = useState<TabId>(
    () => requestedTab(location.state) ?? 'allgemein',
  );
  // Ein Stand für die ganze App: Gespeichertes ist sofort da, auch wenn das Speichern erst
  // nach einem Reiterwechsel fertig wird.
  const { settings, loading, loadError, refreshSettings } = useSettings();
  const error = loadError
    ? typeof loadError.error === 'string'
      ? loadError.error
      : 'Einstellungen konnten nicht geladen werden'
    : null;

  // Die Meldung kommt nur auf dieser Seite; ein Fehler von vor dem Öffnen zählt nicht.
  const seenErrorRef = useRef(loadError);
  useEffect(() => {
    if (loadError === seenErrorRef.current) return;
    seenErrorRef.current = loadError;
    if (loadError) showApiError(loadError.error, 'Einstellungen konnten nicht geladen werden');
  }, [loadError]);

  // Beim Öffnen und bei jeder neuen Navigation, auch auf dieselbe Seite.
  useEffect(() => {
    const tab = requestedTab(location.state);
    if (tab) setActiveTab(tab);
    void refreshSettings();
  }, [location.key, location.state, refreshSettings]);

  // Ein Sync kann die Datenbank verändert haben.
  const wasSyncingRef = useRef(isSyncing);
  useEffect(() => {
    if (wasSyncingRef.current && !isSyncing) void refreshSettings();
    wasSyncingRef.current = isSyncing;
  }, [isSyncing, refreshSettings]);

  // Nur das aktive Panel hat Kinder, deshalb tragen alle Ladehinweis und Fehlermeldung.
  function renderPanel(id: TabId) {
    return (
      <>
        {loading && <div className="text-muted-foreground text-sm">Lade Einstellungen...</div>}
        {error && <div className="text-red-400 text-sm">{error}</div>}
        {!loading && settings && (
          <>
            {id === 'allgemein' && <GeneralTab settings={settings} refresh={refreshSettings} />}
            {id === 'email' && <EmailTab settings={settings} refresh={refreshSettings} />}
            {id === 'icloud' && <CalDavSection settings={settings} onRefresh={refreshSettings} />}
          </>
        )}
      </>
    );
  }

  return (
    <Tabs
      orientation="vertical"
      value={activeTab}
      onValueChange={(value) => setActiveTab(value as TabId)}
      className="page-enter flex h-full gap-0"
    >
      {/* Vertical tab navigation */}
      <nav className="w-48 shrink-0 border-r border-border bg-card pt-2 pr-0">
        <TabsList
          aria-label="Einstellungsbereiche"
          className="w-full flex-col items-stretch gap-0.5 rounded-none bg-transparent px-2 py-0"
        >
          {TABS.map((tab) => {
            const isActive = activeTab === tab.id;
            return (
              // Radix merkt sich den zuletzt fokussierten Reiter. Nach einem Sprung über die
              // Navigation führte Shift+Tab sonst auf den alten und wählte ihn wieder aus.
              <TabsTrigger
                key={tab.id}
                value={tab.id}
                tabIndex={isActive ? 0 : -1}
                onMouseDown={leaveFocusedField}
                className={TRIGGER_CLASSES}
              >
                {/* Active indicator bar */}
                {isActive && (
                  <span className="absolute left-0 top-1/2 -translate-y-1/2 w-0.5 h-5 rounded-full bg-primary" />
                )}
                <span className={isActive ? 'text-primary' : ''}>{tab.icon}</span>
                {tab.label}
              </TabsTrigger>
            );
          })}
        </TabsList>
      </nav>

      {/* Tab content; das main dazu stellt AppShell. */}
      <div className="flex-1 min-w-0">
        {TABS.map((tab) => (
          <TabsContent
            key={tab.id}
            value={tab.id}
            className="h-full overflow-auto p-8 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
          >
            {renderPanel(tab.id)}
          </TabsContent>
        ))}
      </div>
    </Tabs>
  );
}
