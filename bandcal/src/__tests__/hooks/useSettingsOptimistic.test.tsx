import { describe, it, expect, vi, beforeEach } from 'vitest';
import { renderHook, act } from '@testing-library/react';
import { toast } from 'sonner';
import { SettingsProvider, useSettings } from '@/hooks/useSettings';
import { useSidebar } from '@/hooks/useSidebar';
import { useTheme } from '@/hooks/useTheme';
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

describe('Optimistisches Speichern: Theme', () => {
  beforeEach(() => {
    document.documentElement.classList.add('dark');
    localStorage.clear();
  });

  async function renderThemes() {
    const view = renderHook(() => ({ first: useTheme(), second: useTheme(), ctx: useSettings() }), {
      wrapper: SettingsProvider,
    });
    await flush();
    return view;
  }

  type View = Awaited<ReturnType<typeof renderThemes>>;

  async function click(view: View) {
    act(() => view.result.current.first.toggle());
    await flush();
  }

  /** Hook-Wert, Klasse am Dokument und localStorage müssen übereinstimmen. */
  function expectTheme(view: View, theme: 'dark' | 'light') {
    expect(view.result.current.first.theme).toBe(theme);
    expect(document.documentElement.classList.contains('dark')).toBe(theme === 'dark');
    expect(localStorage.getItem('bandcal-theme')).toBe(theme);
  }

  it('folgt bei einem fremden Patch dem Klick, nicht dem alten DB-Stand', async () => {
    const view = await renderThemes();
    expectTheme(view, 'dark');
    await click(view);

    act(() => view.result.current.ctx.applyLocalSettingsPatch({ sidebar_collapsed: 1 }));
    await flush();
    expectTheme(view, 'light');

    await resolveSave(0);
    expectTheme(view, 'light');
  });

  it('steht bei Speicherfehler wieder auf dem bestätigten Wert', async () => {
    const view = await renderThemes();
    await click(view);
    expectTheme(view, 'light');

    await rejectSave(0);

    expectTheme(view, 'dark');
    expect(toast.error).toHaveBeenCalledTimes(1);
    expect(toast.error).toHaveBeenCalledWith(
      'Theme konnte nicht gespeichert werden: DB gesperrt',
      expect.anything(),
    );
  });

  it('zeigt den Klick in allen Komponenten, ohne auf den Save zu warten', async () => {
    const view = await renderThemes();
    await click(view);

    expect(view.result.current.second.theme).toBe('light');
    expect(mockUpdateSetting).toHaveBeenCalledWith('theme', 'light');
  });

  it('fasst vor dem Laden Klasse und localStorage nicht an', async () => {
    // Stand, den index.html beim Start aus localStorage gesetzt hat.
    document.documentElement.classList.remove('dark');
    localStorage.setItem('bandcal-theme', 'light');
    const load = deferred<Settings>();
    mockGetSettings.mockReturnValueOnce(load.promise);

    const view = await renderThemes();
    expect(view.result.current.first.theme).toBe('dark');
    expect(document.documentElement.classList.contains('dark')).toBe(false);
    expect(localStorage.getItem('bandcal-theme')).toBe('light');

    load.resolve({ ...mockSettings, theme: 'light' });
    await flush();
    expectTheme(view, 'light');
  });
});

// D-25 (Plan 11-17): Nachladen nach Sync und Bestätigen darf keinen neueren Stand verdrängen.
describe('refreshSettings: überlappende Ladevorgänge', () => {
  const mount = () => renderHook(() => useSettings(), { wrapper: SettingsProvider });
  let loads: ReturnType<typeof deferred<Settings>>[] = [];

  beforeEach(() => {
    loads = [];
    mockGetSettings.mockImplementation(() => {
      const load = deferred<Settings>();
      loads.push(load);
      return load.promise;
    });
  });

  async function answer(index: number, band_name: string) {
    loads[index]?.resolve({ ...mockSettings, band_name });
    await flush();
  }

  it('die ältere Antwort, die zuletzt kommt, zählt nicht', async () => {
    const view = mount();
    await answer(0, 'Start');
    act(() => {
      void view.result.current.refreshSettings();
      void view.result.current.refreshSettings();
    });
    await answer(2, 'Neu');
    await answer(1, 'Alt');
    expect(view.result.current.settings?.band_name).toBe('Neu');
  });

  it('eine ältere Antwort zählt, solange noch nichts geladen ist', async () => {
    const view = mount();
    act(() => void view.result.current.refreshSettings());
    await answer(0, 'Erste');
    expect(view.result.current.settings?.band_name).toBe('Erste');
  });

  it('ein Speichern während des Ladens geht nicht verloren', async () => {
    const view = mount();
    await answer(0, 'Start');
    act(() => void view.result.current.refreshSettings());
    act(() => view.result.current.applyLocalSettingsPatch({ smtp_port: 2525 }));
    await answer(1, 'Danach');
    expect(view.result.current.settings?.smtp_port).toBe(2525);
    expect(view.result.current.settings?.band_name).toBe('Danach');

    act(() => void view.result.current.refreshSettings());
    await answer(2, 'Später');
    expect(view.result.current.settings?.smtp_port).toBe(587);
  });
});
