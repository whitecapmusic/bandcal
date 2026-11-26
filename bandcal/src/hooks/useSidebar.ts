import { useState, useEffect } from 'react';
import { api } from '../lib/api';
import { showApiError } from '@/lib/errors';
import { useSettings } from './useSettings';

export function useSidebar() {
  const [collapsed, setCollapsed] = useState(false);
  const { settings } = useSettings();

  useEffect(() => {
    if (!settings) return;
    setCollapsed(settings.sidebar_collapsed === 1);
  }, [settings]);

  function toggle() {
    const newCollapsed = !collapsed;
    setCollapsed(newCollapsed);
    // UI-03: surface save failures as a German toast; no rollback (optimistic state stays).
    api
      .updateSetting('sidebar_collapsed', newCollapsed ? '1' : '0')
      .catch((err) => showApiError(err, 'Seitenleiste konnte nicht gespeichert werden'));
  }

  return { collapsed, toggle };
}
