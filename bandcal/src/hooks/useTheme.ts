import { useState, useEffect } from 'react';
import { api } from '../lib/api';
import { showApiError } from '@/lib/errors';

type Theme = 'dark' | 'light';

export function useTheme() {
  const [theme, setTheme] = useState<Theme>('dark');

  useEffect(() => {
    // On mount: read from DB (DB is truth), then sync localStorage fast-path
    api
      .getSettings()
      .then((settings) => {
        const dbTheme = settings.theme === 'light' ? 'light' : 'dark';
        setTheme(dbTheme);
        applyTheme(dbTheme);
        // Sync localStorage so future FOWT-prevention script uses correct value
        try {
          localStorage.setItem('bandcal-theme', dbTheme);
        } catch {
          /* ignore */
        }
      })
      .catch(() => {
        // Fallback: read from localStorage if DB unavailable
        const stored = localStorage.getItem('bandcal-theme') as Theme | null;
        const fallback: Theme = stored === 'light' ? 'light' : 'dark';
        setTheme(fallback);
        applyTheme(fallback);
      });
  }, []);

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
      .catch((err) => showApiError(err, 'Theme konnte nicht gespeichert werden'));
  }

  return { theme, toggle };
}
