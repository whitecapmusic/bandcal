import { useEffect } from 'react';
import { useSettings } from './useSettings';

type Theme = 'dark' | 'light';

export function useTheme() {
  const { settings, pendingSettings, saveSettingOptimistic } = useSettings();
  // Vor dem ersten Laden steht ein Klick nur in `pendingSettings`.
  const stored = (settings ?? pendingSettings)?.theme;
  const theme: Theme = stored === 'light' ? 'light' : 'dark';

  useEffect(() => {
    // Solange nichts bekannt ist, bleibt der Stand aus index.html stehen.
    if (stored === undefined) return;
    document.documentElement.classList.toggle('dark', theme === 'dark');
    try {
      localStorage.setItem('bandcal-theme', theme);
    } catch {
      /* ignore */
    }
  }, [stored, theme]);

  function toggle() {
    saveSettingOptimistic(
      'theme',
      theme === 'dark' ? 'light' : 'dark',
      'Theme konnte nicht gespeichert werden',
    );
  }

  return { theme, toggle };
}
