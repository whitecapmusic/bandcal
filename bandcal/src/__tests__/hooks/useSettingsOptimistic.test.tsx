import { describe, it, expect, vi, beforeEach } from 'vitest';
import { renderHook, act } from '@testing-library/react';
import { toast } from 'sonner';
import { SettingsProvider, useSettings } from '@/hooks/useSettings';
import { useSidebar } from '@/hooks/useSidebar';
import { mockSettings } from '@/__tests__/fixtures/fixtures';
import type { Settings } from '@/lib/api';

// D-26 (INT-13): Naht-Tests mit echtem SettingsProvider und echten Hooks.
// Gemockt sind nur die beiden Backend-Aufrufe (steuerbare Promises) und die
// Toast-Bibliothek zum Zählen der Fehlermeldungen.

const mockGetSettings = vi.fn();
const mockUpdateSetting = vi.fn();

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getSettings: () => mockGetSettings() as Promise<unknown>,
      updateSetting: (...args: unknown[]) => mockUpdateSetting(...args) as Promise<unknown>,
    },
  };
});

vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), custom: vi.fn() },
}));

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** Ein Eintrag je begonnenem `updateSetting`-Aufruf, in Aufrufreihenfolge. */
let saves: ReturnType<typeof deferred<void>>[] = [];

/** Lässt alle anstehenden Promise-Ketten durchlaufen. */
async function flush() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

async function resolveSave(index: number) {
  saves[index]?.resolve();
  await flush();
}

async function rejectSave(index: number) {
  saves[index]?.reject('DB gesperrt');
  await flush();
}

beforeEach(() => {
  vi.clearAllMocks();
  saves = [];
  // Wie das Backend: jedes Laden liefert ein neues Objekt.
  mockGetSettings.mockImplementation(() => Promise.resolve({ ...mockSettings }));
  mockUpdateSetting.mockImplementation(() => {
    const save = deferred<void>();
    saves.push(save);
    return save.promise;
  });
});

describe('Optimistisches Speichern: Seitenleiste', () => {
  async function renderSidebar() {
    const view = renderHook(() => ({ sidebar: useSidebar(), ctx: useSettings() }), {
      wrapper: SettingsProvider,
    });
    await flush();
    return view;
  }

  type View = Awaited<ReturnType<typeof renderSidebar>>;

  async function click(view: View) {
    act(() => view.result.current.sidebar.toggle());
    await flush();
  }

  async function patchTheme(view: View) {
    act(() => view.result.current.ctx.applyLocalSettingsPatch({ theme: 'light' }));
    await flush();
  }

  it('bleibt eingeklappt, wenn während des Speicherns ein fremder Patch kommt', async () => {
    const view = await renderSidebar();
    await click(view);

    await patchTheme(view);
    expect(view.result.current.ctx.settings?.theme).toBe('light');
    expect(view.result.current.sidebar.collapsed).toBe(true);

    await resolveSave(0);
    expect(view.result.current.sidebar.collapsed).toBe(true);
    expect(view.result.current.ctx.settings?.sidebar_collapsed).toBe(1);
  });

  it('bleibt eingeklappt, wenn während des Speicherns neu geladen wird', async () => {
    const view = await renderSidebar();
    await click(view);

    await act(() => view.result.current.ctx.refreshSettings());
    expect(mockGetSettings).toHaveBeenCalledTimes(2);
    expect(view.result.current.sidebar.collapsed).toBe(true);

    await resolveSave(0);
    expect(view.result.current.sidebar.collapsed).toBe(true);
  });

  it('springt bei Speicherfehler nur im eigenen Feld zurück, mit einem Toast', async () => {
    const view = await renderSidebar();
    await click(view);
    expect(view.result.current.sidebar.collapsed).toBe(true);

    await rejectSave(0);

    expect(view.result.current.sidebar.collapsed).toBe(false);
    expect(view.result.current.ctx.settings?.theme).toBe('dark');
    expect(toast.error).toHaveBeenCalledTimes(1);
    expect(toast.error).toHaveBeenCalledWith(
      'Seitenleiste konnte nicht gespeichert werden: DB gesperrt',
      expect.anything(),
    );
  });

  it('speichert nacheinander: erster Save scheitert, zweiter gelingt', async () => {
    const view = await renderSidebar();
    await click(view);
    await click(view);
    expect(mockUpdateSetting).toHaveBeenCalledTimes(1);

    await rejectSave(0);
    expect(mockUpdateSetting).toHaveBeenCalledTimes(2);
    expect(mockUpdateSetting).toHaveBeenNthCalledWith(2, 'sidebar_collapsed', '0');

    await resolveSave(1);
    expect(view.result.current.sidebar.collapsed).toBe(false);
  });

  // Drei Klicks, weil zwei Klicks eines Toggles wieder beim bestätigten Wert
  // landen: ein fälschliches Zurücksetzen wäre dann unsichtbar.
  it('ein überholter Save setzt einen neueren Klick nicht zurück', async () => {
    const view = await renderSidebar();
    await click(view);
    await click(view);
    await click(view);
    expect(view.result.current.sidebar.collapsed).toBe(true);

    await rejectSave(0);
    expect(view.result.current.sidebar.collapsed).toBe(true);

    await resolveSave(1);
    expect(view.result.current.sidebar.collapsed).toBe(true);

    await resolveSave(2);
    expect(view.result.current.sidebar.collapsed).toBe(true);
    expect(view.result.current.ctx.settings?.sidebar_collapsed).toBe(1);
  });

  it('endet nach zwei Fehlschlägen beim bestätigten DB-Wert', async () => {
    const view = await renderSidebar();
    await click(view);
    await click(view);

    await rejectSave(0);
    await rejectSave(1);

    expect(view.result.current.sidebar.collapsed).toBe(false);
    expect(toast.error).toHaveBeenCalledTimes(2);
  });

  it('wirkt vor dem ersten Laden sofort und übersteht das Laden', async () => {
    const load = deferred<Settings>();
    mockGetSettings.mockReturnValueOnce(load.promise);
    const view = await renderSidebar();
    expect(view.result.current.ctx.settings).toBeNull();

    await click(view);
    expect(view.result.current.sidebar.collapsed).toBe(true);

    load.resolve({ ...mockSettings });
    await flush();
    expect(view.result.current.ctx.settings).not.toBeNull();
    expect(view.result.current.sidebar.collapsed).toBe(true);
  });

  it('Save endet vor dem ersten Laden: die alte Antwort verdrängt den Klick nicht', async () => {
    const load = deferred<Settings>();
    mockGetSettings.mockReturnValueOnce(load.promise);
    const view = await renderSidebar();

    await click(view);
    await resolveSave(0);
    expect(view.result.current.sidebar.collapsed).toBe(true);

    load.resolve({ ...mockSettings });
    await flush();
    expect(view.result.current.sidebar.collapsed).toBe(true);

    await patchTheme(view);
    expect(view.result.current.sidebar.collapsed).toBe(true);
  });

  it('Save endet vor einem Reload: alte Antwort verliert, spätere gewinnt', async () => {
    const view = await renderSidebar();
    const reload = deferred<Settings>();
    mockGetSettings.mockReturnValueOnce(reload.promise);
    act(() => {
      void view.result.current.ctx.refreshSettings();
    });

    await click(view);
    await resolveSave(0);
    reload.resolve({ ...mockSettings });
    await flush();
    expect(view.result.current.sidebar.collapsed).toBe(true);

    await act(() => view.result.current.ctx.refreshSettings());
    expect(view.result.current.sidebar.collapsed).toBe(false);
  });
});
