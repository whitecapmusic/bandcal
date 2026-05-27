import { createContext, useContext, useEffect, useState, useCallback, useMemo } from 'react';
import { api, type Settings } from '../lib/api';

interface SettingsContextValue {
  settings: Settings | null;
  loading: boolean;
  refreshSettings: () => Promise<void>;
  /**
   * Apply an optimistic patch to the local settings cache without a DB round-trip.
   * Use after a successful `api.updateSetting(...)` to keep the context in sync
   * with the DB without paying for another full re-fetch.
   */
  applyLocalSettingsPatch: (patch: Partial<Settings>) => void;
}

const SettingsContext = createContext<SettingsContextValue | null>(null);

export function SettingsProvider({ children }: { children: React.ReactNode }) {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [loading, setLoading] = useState(true);

  const refreshSettings = useCallback(async () => {
    try {
      const s = await api.getSettings();
      setSettings(s);
    } catch {
      // Settings unavailable — consumers handle null
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refreshSettings();
  }, [refreshSettings]);

  const applyLocalSettingsPatch = useCallback((patch: Partial<Settings>) => {
    setSettings((prev) => (prev ? { ...prev, ...patch } : prev));
  }, []);

  const value = useMemo(
    () => ({ settings, loading, refreshSettings, applyLocalSettingsPatch }),
    [settings, loading, refreshSettings, applyLocalSettingsPatch],
  );

  return <SettingsContext.Provider value={value}>{children}</SettingsContext.Provider>;
}

export function useSettings(): SettingsContextValue {
  const ctx = useContext(SettingsContext);
  if (!ctx) {
    throw new Error('useSettings must be used inside SettingsProvider');
  }
  return ctx;
}
