import { useState, useEffect } from 'react';
import { api } from '../lib/api';
import { showApiError } from '@/lib/errors';
import { useSettings } from './useSettings';

type Theme = 'dark' | 'light';

export function useTheme() {
  const [theme, setTheme] = useState<Theme>('dark');
  const { settings, applyLocalSettingsPatch } = useSettings();

  useEffect(() => {
    if (!settings) return;
    const dbTheme = settings.theme === 'light' ? 'light' : 'dark';
    setTheme(dbTheme);
    applyTheme(dbTheme);
    try {
      localStorage.setItem('bandcal-theme', dbTheme);
    } catch {
      /* ignore */
    }
  }, [settings]);

  function applyTheme(t: Theme) {
    document.documentElement.classList.toggle('dark', t === 'dark');
  }

  function toggle() {
    const newTheme: Theme = theme === 'dark' ? 'light' : 'dark';
    setTheme(newTheme);
    applyTheme(newTheme);
    try {
      localStorage.setItem('bandcal-theme', newTheme);
    } catch {
      /* ignore */
    }
    api
      .updateSetting('theme', newTheme)
      .then(() => applyLocalSettingsPatch({ theme: newTheme }))
      .catch((err) => showApiError(err, 'Theme konnte nicht gespeichert werden'));
  }

  return { theme, toggle };
}
