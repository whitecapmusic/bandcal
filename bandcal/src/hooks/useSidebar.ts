import { useState, useEffect } from 'react';
import { api } from '../lib/api';
import { showApiError } from '@/lib/errors';
import { useSettings } from './useSettings';
import { settingsPatchFor } from '@/lib/settingsPatch';

export function useSidebar() {
  const [collapsed, setCollapsed] = useState(false);
  const { settings, applyLocalSettingsPatch } = useSettings();

  useEffect(() => {
    if (!settings) return;
    setCollapsed(settings.sidebar_collapsed === 1);
  }, [settings]);

  function toggle() {
    const newCollapsed = !collapsed;
    setCollapsed(newCollapsed);
    // UI-03: surface save failures as a German toast. Kein sofortiger Rollback: der
    // optimistische Zustand bleibt bis zum nächsten Context-Patch sichtbar; danach setzt
    // der Effekt oben ihn bewusst auf den DB-Stand zurück (DB-konsistent).
    // Erfolgreiche Saves patchen den Context, sonst würde der Effekt oben bei jedem
    // anderen Settings-Patch den eingeklappten Zustand wieder aufklappen.
    const value = newCollapsed ? '1' : '0';
    api
      .updateSetting('sidebar_collapsed', value)
      .then(() => applyLocalSettingsPatch(settingsPatchFor('sidebar_collapsed', value)))
      .catch((err) => showApiError(err, 'Seitenleiste konnte nicht gespeichert werden'));
  }

  return { collapsed, toggle };
}
