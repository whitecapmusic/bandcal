import { describe, it, expect, vi, beforeEach } from 'vitest';
import { renderHook, act } from '@testing-library/react';
import { useSidebar } from '@/hooks/useSidebar';

// Speichern, Rollback und Toast liegen im SettingsProvider und werden in
// useSettingsOptimistic.test.tsx mit dem echten Provider geprüft. Hier nur:
// woher der Hook seinen Wert liest und was er beim Klick übergibt.

const mockSaveSettingOptimistic = vi.fn();
let mockContext: {
  settings: { sidebar_collapsed: number } | null;
  pendingSettings: { sidebar_collapsed?: number };
};

vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({ ...mockContext, saveSettingOptimistic: mockSaveSettingOptimistic }),
}));

describe('useSidebar (UI-03, D-26)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockContext = { settings: { sidebar_collapsed: 0 }, pendingSettings: {} };
  });

  it('übergibt beim Klick den umgekehrten Wert mit deutschem Fehlerkontext', () => {
    const { result, rerender } = renderHook(() => useSidebar());
    expect(result.current.collapsed).toBe(false);

    act(() => result.current.toggle());
    expect(mockSaveSettingOptimistic).toHaveBeenLastCalledWith(
      'sidebar_collapsed',
      '1',
      'Seitenleiste konnte nicht gespeichert werden',
    );

    mockContext.settings = { sidebar_collapsed: 1 };
    rerender();
    expect(result.current.collapsed).toBe(true);

    act(() => result.current.toggle());
    expect(mockSaveSettingOptimistic).toHaveBeenLastCalledWith(
      'sidebar_collapsed',
      '0',
      'Seitenleiste konnte nicht gespeichert werden',
    );
  });

  it('liest vor dem ersten Laden den ausstehenden Wert', () => {
    mockContext = { settings: null, pendingSettings: { sidebar_collapsed: 1 } };
    const { result } = renderHook(() => useSidebar());
    expect(result.current.collapsed).toBe(true);
  });

  it('bevorzugt nach dem Laden den Stand aus settings', () => {
    mockContext = {
      settings: { sidebar_collapsed: 0 },
      pendingSettings: { sidebar_collapsed: 1 },
    };
    const { result } = renderHook(() => useSidebar());
    expect(result.current.collapsed).toBe(false);
  });
});
