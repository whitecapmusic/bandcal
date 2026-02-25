import { useState, useEffect } from 'react';
import { api } from '../lib/api';

export function useSidebar() {
  const [collapsed, setCollapsed] = useState(false);

  useEffect(() => {
    // On mount: read from DB (DB is truth)
    api
      .getSettings()
      .then((settings) => {
        setCollapsed(settings.sidebar_collapsed === 1);
      })
      .catch(() => {
        // Default to expanded if DB unavailable
        setCollapsed(false);
      });
  }, []);

  function toggle() {
    const newCollapsed = !collapsed;
    setCollapsed(newCollapsed);
    api.updateSetting('sidebar_collapsed', newCollapsed ? '1' : '0').catch(console.error);
  }

  return { collapsed, toggle };
}
