import { useState, useEffect, useCallback } from 'react';
import { Settings as SettingsIcon, Mail, Cloud } from 'lucide-react';
import { api, Settings } from '@/lib/api';
import { GeneralTab } from '@/components/settings/GeneralTab';
import { EmailTab } from '@/components/settings/EmailTab';
import { CalDavSection } from '@/components/settings/CalDavSection';
import { showApiError } from '@/lib/errors';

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

export default function SettingsPage() {
  const [activeTab, setActiveTab] = useState<TabId>('allgemein');
  const [settings, setSettings] = useState<Settings | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const loadSettings = useCallback(async () => {
    try {
      const s = await api.getSettings();
      setSettings(s);
      setError(null);
    } catch (err) {
      const msg = typeof err === 'string' ? err : 'Einstellungen konnten nicht geladen werden';
      setError(msg);
      showApiError(err, 'Einstellungen konnten nicht geladen werden');
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadSettings();
  }, [loadSettings]);

  return (
    <div className="page-enter flex h-full">
      {/* Vertical tab navigation */}
      <nav className="w-48 shrink-0 border-r border-border bg-card pt-2 pr-0">
        <ul role="tablist" aria-orientation="vertical" className="space-y-0.5 px-2">
          {TABS.map((tab) => {
            const isActive = activeTab === tab.id;
            return (
              <li key={tab.id} role="presentation">
                <button
                  type="button"
                  role="tab"
                  id={`settings-tab-${tab.id}`}
                  aria-selected={isActive}
                  aria-controls={`settings-panel-${tab.id}`}
                  tabIndex={isActive ? 0 : -1}
                  onClick={() => setActiveTab(tab.id)}
                  className={[
                    'relative w-full flex items-center gap-2.5 px-3 py-2 rounded-md text-sm font-medium transition-colors',
                    isActive
                      ? 'text-primary bg-primary/10'
                      : 'text-muted-foreground hover:text-foreground hover:bg-secondary',
                  ].join(' ')}
                >
                  {/* Active indicator bar */}
                  {isActive && (
                    <span className="absolute left-0 top-1/2 -translate-y-1/2 w-0.5 h-5 rounded-full bg-primary" />
                  )}
                  <span className={isActive ? 'text-primary' : ''}>{tab.icon}</span>
                  {tab.label}
                </button>
              </li>
            );
          })}
        </ul>
      </nav>

      {/* Tab content */}
      <main
        role="tabpanel"
        id={`settings-panel-${activeTab}`}
        aria-labelledby={`settings-tab-${activeTab}`}
        tabIndex={0}
        className="flex-1 overflow-auto p-8"
      >
        {loading && <div className="text-muted-foreground text-sm">Lade Einstellungen...</div>}
        {error && <div className="text-red-400 text-sm">{error}</div>}
        {!loading && !error && settings && (
          <>
            {activeTab === 'allgemein' && <GeneralTab settings={settings} refresh={loadSettings} />}
            {activeTab === 'email' && <EmailTab settings={settings} refresh={loadSettings} />}
            {activeTab === 'icloud' && (
              <CalDavSection settings={settings} onRefresh={loadSettings} />
            )}
          </>
        )}
      </main>
    </div>
  );
}
