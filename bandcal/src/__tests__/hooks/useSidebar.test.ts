import { describe, it, expect, vi, beforeEach } from 'vitest';
import { renderHook, act } from '@testing-library/react';
import { useSidebar } from '@/hooks/useSidebar';

const mockUpdateSetting = vi.fn();
const mockShowApiError = vi.fn();
const mockApplyLocalSettingsPatch = vi.fn();

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      updateSetting: (...args: unknown[]) => mockUpdateSetting(...args) as Promise<unknown>,
    },
  };
});

vi.mock('@/lib/errors', () => ({
  showApiError: (...args: unknown[]) => mockShowApiError(...args) as unknown,
}));

// useSidebar only reads `settings` from the settings context; a stable object
// keeps the sync effect from re-running on every render.
const stableSettings = { sidebar_collapsed: 0 };
vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({
    settings: stableSettings,
    applyLocalSettingsPatch: mockApplyLocalSettingsPatch,
  }),
}));

describe('useSidebar (UI-03)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('shows a German error toast when saving fails and keeps the toggled state', async () => {
    const err = 'DB gesperrt';
    mockUpdateSetting.mockRejectedValue(err);
    const { result } = renderHook(() => useSidebar());
    expect(result.current.collapsed).toBe(false);

    await act(async () => {
      result.current.toggle();
      await Promise.resolve();
    });

    expect(mockUpdateSetting).toHaveBeenCalledWith('sidebar_collapsed', '1');
    expect(mockShowApiError).toHaveBeenCalledTimes(1);
    expect(mockShowApiError).toHaveBeenCalledWith(
      err,
      'Seitenleiste konnte nicht gespeichert werden',
    );
    // optimistic state stays (no rollback)
    expect(result.current.collapsed).toBe(true);
    // G-05-2: ein fehlgeschlagener Save patcht den Context nicht
    expect(mockApplyLocalSettingsPatch).not.toHaveBeenCalled();
  });

  it('patches the SettingsContext with sidebar_collapsed after a successful toggle', async () => {
    mockUpdateSetting.mockResolvedValue(undefined);
    const { result } = renderHook(() => useSidebar());

    await act(async () => {
      result.current.toggle();
      await Promise.resolve();
    });
    expect(mockApplyLocalSettingsPatch).toHaveBeenLastCalledWith({ sidebar_collapsed: 1 });

    await act(async () => {
      result.current.toggle();
      await Promise.resolve();
    });
    expect(mockApplyLocalSettingsPatch).toHaveBeenLastCalledWith({ sidebar_collapsed: 0 });
    expect(mockShowApiError).not.toHaveBeenCalled();
  });

  it('two rapid failing toggles end in the last toggle state, one toast per failure', async () => {
    mockUpdateSetting.mockRejectedValue('Fehler');
    const { result } = renderHook(() => useSidebar());

    await act(async () => {
      result.current.toggle();
      await Promise.resolve();
    });
    await act(async () => {
      result.current.toggle();
      await Promise.resolve();
    });

    expect(mockUpdateSetting).toHaveBeenNthCalledWith(1, 'sidebar_collapsed', '1');
    expect(mockUpdateSetting).toHaveBeenNthCalledWith(2, 'sidebar_collapsed', '0');
    expect(mockShowApiError).toHaveBeenCalledTimes(2);
    expect(result.current.collapsed).toBe(false);
  });
});
