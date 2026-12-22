import { useSettings } from './useSettings';

export function useSidebar() {
  const { settings, pendingSettings, saveSettingOptimistic } = useSettings();
  // Vor dem ersten Laden steht ein Klick nur in `pendingSettings`.
  const collapsed = (settings ?? pendingSettings)?.sidebar_collapsed === 1;

  function toggle() {
    saveSettingOptimistic(
      'sidebar_collapsed',
      collapsed ? '0' : '1',
      'Seitenleiste konnte nicht gespeichert werden',
    );
  }

  return { collapsed, toggle };
}
