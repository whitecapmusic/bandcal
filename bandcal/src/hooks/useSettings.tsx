import {
  createContext,
  useContext,
  useEffect,
  useState,
  useCallback,
  useMemo,
  useRef,
} from 'react';
import { api, type Settings } from '../lib/api';
import { showApiError } from '@/lib/errors';
import { settingsPatchFor } from '@/lib/settingsPatch';

/** Felder, die sofort angezeigt und im Hintergrund gespeichert werden (Toggles). */
type OptimisticKey = 'theme' | 'sidebar_collapsed';

interface SettingsContextValue {
  /** DB-Stand, überlagert mit den noch nicht bestätigten Werten. */
  settings: Settings | null;
  /**
   * Ausstehende und bestätigte Toggle-Werte. Nur lesen, solange `settings`
   * null ist, damit ein Klick schon vor dem ersten Laden sichtbar ist.
   */
  pendingSettings: Partial<Settings>;
  loading: boolean;
  refreshSettings: () => Promise<void>;
  /**
   * Apply an optimistic patch to the local settings cache without a DB round-trip.
   * Use after a successful `api.updateSetting(...)` to keep the context in sync
   * with the DB without paying for another full re-fetch.
   */
  applyLocalSettingsPatch: (patch: Partial<Settings>) => void;
  /**
   * Zeigt den Wert sofort an und speichert ihn. Saves eines Feldes laufen
   * nacheinander. Scheitert der letzte, erscheint wieder der bestätigte Wert.
   */
  saveSettingOptimistic: (key: OptimisticKey, value: string, errorContext: string) => void;
}

const SettingsContext = createContext<SettingsContextValue | null>(null);

export function SettingsProvider({ children }: { children: React.ReactNode }) {
  const [dbSettings, setDbSettings] = useState<Settings | null>(null);
  const [loading, setLoading] = useState(true);
  const [overlay, setOverlay] = useState<Partial<Settings>>({});
  const [confirmedPatch, setConfirmedPatch] = useState<Partial<Settings>>({});

  // Verwaltungsdaten der Speicherschicht; sie lösen selbst kein Rendern aus.
  const latestSeqRef = useRef<Partial<Record<OptimisticKey, number>>>({});
  const saveChainRef = useRef<Partial<Record<OptimisticKey, Promise<void>>>>({});
  const confirmCountRef = useRef(0);
  const confirmedRef = useRef<
    Partial<Record<OptimisticKey, { stamp: number; patch: Partial<Settings> }>>
  >({});

  const refreshSettings = useCallback(async () => {
    const startStamp = confirmCountRef.current;
    try {
      let s = await api.getSettings();
      // Die Antwort kann älter sein als ein inzwischen bestätigter Save.
      for (const confirmed of Object.values(confirmedRef.current)) {
        if (confirmed.stamp > startStamp) s = { ...s, ...confirmed.patch };
      }
      setDbSettings(s);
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
    setDbSettings((prev) => (prev ? { ...prev, ...patch } : prev));
  }, []);

  const saveSettingOptimistic = useCallback(
    (key: OptimisticKey, value: string, errorContext: string) => {
      const patch = settingsPatchFor(key, value);
      const seq = (latestSeqRef.current[key] ?? 0) + 1;
      latestSeqRef.current[key] = seq;
      setOverlay((prev) => ({ ...prev, ...patch }));

      // Nur der neueste Klick darf sein Overlay wieder abräumen.
      const dropOverlay = () => {
        if (latestSeqRef.current[key] !== seq) return;
        setOverlay((prev) => {
          const next = { ...prev };
          delete next[key];
          return next;
        });
      };

      const previous = saveChainRef.current[key] ?? Promise.resolve();
      saveChainRef.current[key] = previous
        .then(() => api.updateSetting(key, value))
        .then(
          () => {
            confirmCountRef.current += 1;
            confirmedRef.current[key] = { stamp: confirmCountRef.current, patch };
            setConfirmedPatch((prev) => ({ ...prev, ...patch }));
            setDbSettings((prev) => (prev ? { ...prev, ...patch } : prev));
            dropOverlay();
          },
          (err: unknown) => {
            dropOverlay();
            showApiError(err, errorContext);
          },
        );
    },
    [],
  );

  const settings = useMemo(
    () => (dbSettings ? { ...dbSettings, ...overlay } : null),
    [dbSettings, overlay],
  );
  const pendingSettings = useMemo(
    () => ({ ...confirmedPatch, ...overlay }),
    [confirmedPatch, overlay],
  );

  const value = useMemo(
    () => ({
      settings,
      pendingSettings,
      loading,
      refreshSettings,
      applyLocalSettingsPatch,
      saveSettingOptimistic,
    }),
    [
      settings,
      pendingSettings,
      loading,
      refreshSettings,
      applyLocalSettingsPatch,
      saveSettingOptimistic,
    ],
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
