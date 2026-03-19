import { useState, useEffect } from 'react';
import { api } from '../lib/api';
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
    api.updateSetting('sidebar_collapsed', newCollapsed ? '1' : '0').catch(console.error);
  }

  return { collapsed, toggle };
}
