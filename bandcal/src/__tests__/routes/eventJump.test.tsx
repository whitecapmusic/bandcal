import { StrictMode } from 'react';
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import {
  act,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
  within,
} from '@testing-library/react';
import { createMemoryRouter, RouterProvider } from 'react-router';
import { toast } from 'sonner';
import AppShell from '@/components/layout/AppShell';
import Events from '@/routes/Events';
import { clearJumpTarget, setJumpTarget, useJumpTarget, type JumpTarget } from '@/lib/jumpTarget';
import { resetPendingDeletesForTests, scheduleEventDelete } from '@/lib/pendingDeletes';
import { resetSyncActivityForTests } from '@/lib/syncActivity';
import { mockEvent, mockSettings } from '@/__tests__/fixtures/fixtures';
import { settleFrames } from '@/test/settleFrames';
import type { BandEvent } from '@/lib/api';

// UX-12, D-26: Ein Suchtreffer führt zur Zeile des Termins. Naht: echte AppShell,
// echtes Suchfenster, echte Terminseite.

const mocks = vi.hoisted(() => ({
  listEvents: vi.fn(),
  listBlockers: vi.fn(),
  listMembers: vi.fn(),
  getEventMembersBatch: vi.fn(),
  getConflictsForEvents: vi.fn(),
  getSendStatusesBatch: vi.fn(),
  deleteEvent: vi.fn(),
  getSettings: vi.fn(),
}));

vi.mock('@/components/layout/Sidebar', () => ({ default: () => null }));
vi.mock('@/components/layout/Header', () => ({ default: () => null }));
vi.mock('@/components/ui/sonner', () => ({ Toaster: () => null }));
vi.mock('@/components/icloud/IcloudTransferDialog', () => ({ IcloudTransferDialog: () => null }));
vi.mock('@/components/icloud/ImportTab', () => ({ ImportTab: () => <div>Import-Ansicht</div> }));
vi.mock('@/hooks/useSyncState', () => ({
  SyncProvider: ({ children }: { children: React.ReactNode }) => <>{children}</>,
  useSyncState: () => ({ isSyncing: false, caldavSyncError: null, triggerFullSync: vi.fn() }),
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: () => Promise.resolve(() => undefined) }));
vi.mock('sonner', () => ({
  toast: Object.assign(vi.fn(), {
    dismiss: vi.fn(),
    success: vi.fn(),
    warning: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    custom: vi.fn(),
  }),
}));
vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      ...mocks,
      getStartupStatus: () => Promise.reject(new Error('nicht verfügbar')),
      getDbPath: () =>
        Promise.resolve({ path: 'C:/test/bandcal.sqlite', isNetwork: false, isCustom: false }),
    },
  };
});

const event = (id: number, title: string, overrides: Partial<BandEvent> = {}): BandEvent => ({
  ...mockEvent,
  id,
  uid: `uid-${id}`,
  title,
  start_at: `2099-06-0${id}T18:00:00.000Z`,
  end_at: `2099-06-0${id}T22:00:00.000Z`,
  ...overrides,
});

const FEST = event(1, 'Sommerfest');
const PROBE = event(2, 'Generalprobe');
const ALT = event(3, 'Winterfest', {
  start_at: '2001-01-05T18:00:00.000Z',
  end_at: '2001-01-05T22:00:00.000Z',
});
const NOT_FOUND = 'Der Termin wurde nicht gefunden.';

const scrolled = vi.fn();

const row = (title: string) => screen.getByText(title).closest<HTMLElement>('[role="button"]')!;
const button = (name: string) => screen.getByRole('button', { name });
const chip = (group: string, name: string) =>
  within(screen.getByRole('group', { name: group })).getByRole('button', { name });
const pressed = (el: HTMLElement) => el.getAttribute('aria-pressed') === 'true';
const jump = (id: number) => act(() => setJumpTarget({ kind: 'event', id }));
/**
 * Liest das offene Sprungziel. Die Sonde wird nur einmal gerendert: `renderHook` in
 * `waitFor` ändert das DOM und ruft die Prüfung damit endlos selbst auf.
 */
let targetProbe: { current: JumpTarget | null };
const pendingTarget = () => targetProbe.current;
/** Lässt Ladevorgänge und die Fokus-Rückgabe von Radix durchlaufen. */
const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 20)));

/** Fokus und Scroll auf der Zeile, Sprungziel verbraucht. */
async function expectJumpedTo(title: string) {
  await waitFor(() => expect(row(title)).toHaveFocus());
  expect(scrolled).toHaveBeenLastCalledWith(row(title), { block: 'center' });
  expect(pendingTarget()).toBeNull();
}

function renderShell(path = '/events', { strict = false } = {}) {
  const router = createMemoryRouter(
    [
      {
        path: '/',
        element: <AppShell />,
        children: [
          { path: 'events', element: <Events /> },
          { path: 'calendar', element: <Events defaultView="calendar" /> },
        ],
      },
    ],
    { initialEntries: [path] },
  );
  const app = <RouterProvider router={router} />;
  render(strict ? <StrictMode>{app}</StrictMode> : app);
  return router;
}

/** Seite ist geladen, die Zeile steht da. */
async function renderLoaded() {
  renderShell();
  await screen.findByText(FEST.title);
  await settle();
}

async function search(title: string) {
  act(() => {
    document.body.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'f', ctrlKey: true, bubbles: true, cancelable: true }),
    );
  });
  await waitFor(() => expect(screen.queryByText('Wird geladen')).toBeNull());
  const field = screen.getByRole('combobox');
  fireEvent.change(field, { target: { value: title } });
  await screen.findByRole('option');
  fireEvent.keyDown(field, { key: 'Enter' });
}

beforeEach(() => {
  // Radix positioniert Menü und Tooltip mit ResizeObserver, den jsdom nicht liefert.
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
  vi.clearAllMocks();
  targetProbe = renderHook(() => useJumpTarget('event')).result;
  // jsdom kennt scrollIntoView nicht.
  Element.prototype.scrollIntoView = function (this: Element, arg?: unknown) {
    if (this.getAttribute('role') !== 'option') scrolled(this, arg);
  };
  resetPendingDeletesForTests();
  resetSyncActivityForTests({ idle: true });
  mocks.getSettings.mockResolvedValue(mockSettings);
  mocks.listEvents.mockReset().mockResolvedValue([FEST, PROBE, ALT]);
  mocks.listBlockers.mockResolvedValue([]);
  mocks.listMembers.mockResolvedValue([]);
  mocks.getEventMembersBatch.mockResolvedValue({});
  mocks.getConflictsForEvents.mockResolvedValue([]);
  mocks.getSendStatusesBatch.mockResolvedValue({});
  mocks.deleteEvent.mockResolvedValue(undefined);
});

afterEach(() => {
  act(() => {
    resetPendingDeletesForTests();
    clearJumpTarget();
  });
  delete (Element.prototype as Partial<Element>).scrollIntoView;
});

describe('Sprung zum Termin', () => {
  it.each([false, true])(
    'vor dem Öffnen gesetzt (StrictMode: %s): Zeile hat nach dem Laden den Fokus',
    async (strict) => {
      jump(PROBE.id);
      renderShell('/events', { strict });
      await screen.findByText(PROBE.title);
      await expectJumpedTo(PROBE.title);
      expect(screen.queryByRole('dialog')).toBeNull();
    },
  );

  it('bei offener Seite', async () => {
    await renderLoaded();
    jump(PROBE.id);
    await expectJumpedTo(PROBE.title);
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it.each(['Kalender', 'iCloud-Import'])('wechselt aus „%s“ zur Liste', async (view) => {
    await renderLoaded();
    fireEvent.click(button(view));
    jump(PROBE.id);
    await expectJumpedTo(PROBE.title);
  });

  it('Naht: Strg+F von /calendar aus', async () => {
    const router = renderShell('/calendar');
    await screen.findByRole('button', { name: 'Heute' });
    await search('General');
    await waitFor(() => expect(router.state.location.pathname).toBe('/events'));
    await settle();
    await expectJumpedTo(PROBE.title);
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('Naht: Strg+F bei offener Terminseite', async () => {
    await renderLoaded();
    await search('General');
    await settle();
    await expectJumpedTo(PROBE.title);
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('Enter öffnet den Termin, eine noch gehaltene Enter-Taste nicht', async () => {
    jump(PROBE.id);
    renderShell();
    await screen.findByText(PROBE.title);
    await expectJumpedTo(PROBE.title);

    fireEvent.keyDown(row(PROBE.title), { key: 'Enter', repeat: true });
    expect(screen.queryByRole('dialog')).toBeNull();

    fireEvent.keyDown(row(PROBE.title), { key: 'Enter' });
    expect(await screen.findByRole('dialog')).toBeInTheDocument();
  });

  it('vergangener Termin: schaltet „Vergangene anzeigen“ ein, passende Filter bleiben', async () => {
    await renderLoaded();
    fireEvent.click(chip('Status-Filter', 'Abgesagt'));
    fireEvent.click(chip('Typ-Filter', 'Meeting'));
    jump(ALT.id);
    await screen.findByText(ALT.title);
    await expectJumpedTo(ALT.title);
    expect(pressed(button('Vergangene anzeigen'))).toBe(true);
    expect(pressed(chip('Status-Filter', 'Abgesagt'))).toBe(false);
    expect(pressed(chip('Typ-Filter', 'Meeting'))).toBe(false);
  });

  it.each([
    ['Status-Filter', 'Option'],
    ['Typ-Filter', 'Probe'],
  ])('weggefiltert (%s): setzt die Filter zurück', async (group, name) => {
    await renderLoaded();
    fireEvent.click(chip(group, name));
    expect(screen.queryByText(PROBE.title)).toBeNull();
    jump(PROBE.id);
    await screen.findByText(PROBE.title);
    await expectJumpedTo(PROBE.title);
    expect(pressed(chip(group, name))).toBe(true);
  });

  it('derselbe Treffer zweimal springt zweimal', async () => {
    await renderLoaded();
    jump(PROBE.id);
    await expectJumpedTo(PROBE.title);
    act(() => row(PROBE.title).blur());
    jump(PROBE.id);
    await expectJumpedTo(PROBE.title);
    expect(scrolled).toHaveBeenCalledTimes(2);
  });

  it('fehlt im gezeigten Stand: lädt neu und springt', async () => {
    mocks.listEvents.mockResolvedValueOnce([FEST]);
    await renderLoaded();
    jump(PROBE.id);
    await screen.findByText(PROBE.title);
    await expectJumpedTo(PROBE.title);
    expect(toast.error).not.toHaveBeenCalled();
  });

  it('gibt es nicht: Meldung nach genau einem Neuladen, Ansicht unverändert', async () => {
    await renderLoaded();
    fireEvent.click(button('Kalender'));
    mocks.listEvents.mockClear();
    jump(99);
    await waitFor(() => expect(toast.error).toHaveBeenCalledWith(NOT_FOUND));
    await settle();
    expect(toast.error).toHaveBeenCalledTimes(1);
    expect(mocks.listEvents).toHaveBeenCalledTimes(1);
    expect(pendingTarget()).toBeNull();
    expect(button('Heute')).toBeInTheDocument();
  });

  it('ausgeblendet: dieselbe Meldung', async () => {
    await renderLoaded();
    await act(async () => {
      await scheduleEventDelete(PROBE);
    });
    jump(PROBE.id);
    await waitFor(() => expect(toast.error).toHaveBeenCalledWith(NOT_FOUND));
    expect(pendingTarget()).toBeNull();
    expect(scrolled).not.toHaveBeenCalled();
  });

  it('erstes Laden scheitert: Ziel gelöscht, kein Sprung nach „Erneut versuchen“', async () => {
    mocks.listEvents.mockRejectedValueOnce('kaputt');
    jump(PROBE.id);
    renderShell();
    const retry = await screen.findByRole('button', { name: /Erneut/ });
    await settle();
    expect(pendingTarget()).toBeNull();
    expect(mocks.listEvents).toHaveBeenCalledTimes(1);

    fireEvent.click(retry);
    await screen.findByText(PROBE.title);
    await settle();
    expect(scrolled).not.toHaveBeenCalled();
  });

  it('Neuladen für den Treffer scheitert: Ziel gelöscht, keine „nicht gefunden“-Meldung', async () => {
    mocks.listEvents.mockResolvedValueOnce([FEST]);
    await renderLoaded();
    mocks.listEvents.mockRejectedValueOnce('kaputt');
    jump(PROBE.id);
    await waitFor(() => expect(pendingTarget()).toBeNull());
    await settle();
    expect(toast.error).not.toHaveBeenCalled();
    expect(scrolled).not.toHaveBeenCalled();
  });

  it('Treffer auf einer Seite mit Ladefehler: lädt neu und springt', async () => {
    mocks.listEvents.mockRejectedValueOnce('kaputt');
    renderShell();
    await screen.findByRole('button', { name: /Erneut/ });
    jump(PROBE.id);
    await screen.findByText(PROBE.title);
    await expectJumpedTo(PROBE.title);
  });
});

describe('Terminseite verlassen, bevor geladen ist', () => {
  /** Lässt `listEvents` warten, bis die zurückgegebene Funktion gerufen wird. */
  function hold(): (fail?: boolean) => Promise<void> {
    let open = (_fail: boolean) => {};
    const gate = new Promise<BandEvent[]>((resolve, reject) => {
      open = (fail) => (fail ? reject(new Error('kaputt')) : resolve([FEST, PROBE, ALT]));
    });
    mocks.listEvents.mockReturnValue(gate);
    return async (fail = false) => {
      mocks.listEvents.mockResolvedValue([FEST, PROBE, ALT]);
      open(fail);
      await settleFrames();
    };
  }

  it.each(['/', '/calendar'])('nach „%s“: Das Ziel bleibt nicht liegen', async (away) => {
    const release = hold();
    jump(PROBE.id);
    const router = renderShell('/events', { strict: true });
    await act(() => router.navigate(away));
    await release();
    expect(pendingTarget()).toBeNull();

    await act(() => router.navigate('/events'));
    await screen.findByText(PROBE.title);
    await settleFrames();
    expect(row(PROBE.title)).not.toHaveFocus();
    expect(scrolled).not.toHaveBeenCalled();
  });

  it.each([false, true])(
    'die Kalenderseite verbraucht das Ziel nicht (StrictMode: %s)',
    async (strict) => {
      jump(PROBE.id);
      const router = renderShell('/calendar', { strict });
      await screen.findByRole('button', { name: 'Heute' });
      await settleFrames();
      expect(pendingTarget()).toEqual({ kind: 'event', id: PROBE.id });

      await act(() => router.navigate('/events'));
      await screen.findByText(PROBE.title);
      await expectJumpedTo(PROBE.title);
    },
  );

  it('ein inzwischen gesetztes Ziel für eine andere Seite bleibt', async () => {
    const release = hold();
    jump(PROBE.id);
    const router = renderShell();
    const blockerProbe = renderHook(() => useJumpTarget('blocker')).result;
    // In einem Durchgang: Die Seite verschwindet, ohne vorher neu zu rendern.
    await act(async () => {
      setJumpTarget({ kind: 'blocker', id: 7 });
      await router.navigate('/');
    });
    await release();
    expect(blockerProbe.current).toEqual({ kind: 'blocker', id: 7 });
  });

  it('ein Ladefehler nach dem Verlassen löscht kein neueres Ziel', async () => {
    const release = hold();
    jump(PROBE.id);
    const router = renderShell();
    await act(() => router.navigate('/'));
    const blockerProbe = renderHook(() => useJumpTarget('blocker')).result;
    act(() => setJumpTarget({ kind: 'blocker', id: 7 }));
    await release(true);
    expect(blockerProbe.current).toEqual({ kind: 'blocker', id: 7 });
  });
});
