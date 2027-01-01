import { describe, it, expect, vi, beforeEach } from 'vitest';
import { useState, useSyncExternalStore } from 'react';
import { render, screen, act, fireEvent, waitFor, within } from '@testing-library/react';
import { createMemoryRouter, RouterProvider, useLocation } from 'react-router';
import { Dialog } from 'radix-ui';
import { toast } from 'sonner';
import AppShell from '@/components/layout/AppShell';
import SettingsPage from '@/routes/Settings';
import { mockSettings } from '@/__tests__/fixtures/fixtures';
import type { Settings } from '@/lib/api';

// Seam-Test UI-01: echter AppShell-keydown-Handler + echter Radix Dialog +
// Memory-Router. Nur Sidebar/Header (irrelevant) und der Sync-Hook (Spy fuer
// triggerFullSync) sind gestubbt.
vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), custom: vi.fn() },
}));
vi.mock('@/components/layout/Sidebar', () => ({ default: () => null }));
vi.mock('@/components/layout/Header', () => ({ default: () => null }));
vi.mock('@/components/ui/sonner', () => ({ Toaster: () => null }));

const mockTriggerFullSync = vi.fn();
const sync = vi.hoisted(() => ({ running: false, listeners: new Set<() => void>() }));
vi.mock('@/hooks/useSyncState', () => ({
  SyncProvider: ({ children }: { children: React.ReactNode }) => <>{children}</>,
  useSyncState: () => ({
    triggerFullSync: mockTriggerFullSync,
    isSyncing: useSyncExternalStore(
      (listener) => {
        sync.listeners.add(listener);
        return () => sync.listeners.delete(listener);
      },
      () => sync.running,
    ),
  }),
}));
function setSyncing(running: boolean) {
  act(() => {
    sync.running = running;
    sync.listeners.forEach((listener) => listener());
  });
}

const mockGetSettings = vi.fn();
const mockGetStartupStatus = vi.fn(
  (): Promise<unknown> => Promise.reject(new Error('nicht verfügbar')),
);
const mockConfirmCaldavServer = vi.fn();
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getSettings: () => mockGetSettings() as Promise<unknown>,
      confirmCaldavServer: (...args: unknown[]) =>
        mockConfirmCaldavServer(...args) as Promise<unknown>,
      getStartupStatus: () => mockGetStartupStatus(),
    },
  };
});
vi.mock('@/components/icloud/IcloudTransferDialog', () => ({ IcloudTransferDialog: () => null }));

function LocationProbe() {
  const loc = useLocation();
  return <div data-testid="loc">{loc.pathname + loc.search}</div>;
}

function HomePage({ open: initiallyOpen }: { open: boolean }) {
  const [open, setOpen] = useState(initiallyOpen);
  return (
    <div>
      <LocationProbe />
      <Dialog.Root open={open} onOpenChange={setOpen}>
        <Dialog.Portal>
          <Dialog.Overlay data-testid="overlay" />
          <Dialog.Content aria-describedby={undefined}>
            <Dialog.Title>Test-Dialog</Dialog.Title>
            <input aria-label="Testfeld" />
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog.Root>
    </div>
  );
}

function renderShell(dialogOpen: boolean) {
  const router = createMemoryRouter(
    [
      {
        path: '/',
        element: <AppShell />,
        children: [
          { index: true, element: <HomePage open={dialogOpen} /> },
          { path: 'members', element: <LocationProbe /> },
          { path: 'events', element: <LocationProbe /> },
          { path: 'settings', element: <SettingsPage /> },
        ],
      },
    ],
    { initialEntries: ['/'] },
  );
  render(<RouterProvider router={router} />);
  return router;
}

function pressCtrl(key: string): KeyboardEvent {
  const ev = new KeyboardEvent('keydown', { key, ctrlKey: true, bubbles: true, cancelable: true });
  act(() => {
    document.body.dispatchEvent(ev);
  });
  return ev;
}

describe('AppShell Tastenkuerzel (UI-01)', () => {
  beforeEach(() => {
    mockTriggerFullSync.mockReset();
    mockGetSettings.mockRejectedValue('nicht verfügbar');
  });

  it('(a) Ctrl+2 navigiert nicht, solange ein Dialog offen ist', async () => {
    const router = renderShell(true);
    await screen.findByText('Test-Dialog');
    const ev = pressCtrl('2');
    expect(router.state.location.pathname).toBe('/');
    expect(ev.defaultPrevented).toBe(true);
  });

  it('(b) Ctrl+S loest bei offenem Dialog keinen Sync aus', async () => {
    renderShell(true);
    await screen.findByText('Test-Dialog');
    const ev = pressCtrl('s');
    expect(mockTriggerFullSync).not.toHaveBeenCalled();
    expect(ev.defaultPrevented).toBe(true);
  });

  it('(c) Ctrl+2 navigiert, Ctrl+N und Ctrl+S wirken ohne offenen Dialog wie zuvor', async () => {
    const router = renderShell(false);
    await screen.findByTestId('loc');
    pressCtrl('2');
    expect(router.state.location.pathname).toBe('/members');
    pressCtrl('n');
    expect(router.state.location.pathname + router.state.location.search).toBe('/events?new=true');
    pressCtrl('s');
    expect(mockTriggerFullSync).toHaveBeenCalledWith(false);
  });

  it('(d) Ctrl+C im offenen Dialog wird nicht verhindert', async () => {
    renderShell(true);
    await screen.findByText('Test-Dialog');
    const ev = pressCtrl('c');
    expect(ev.defaultPrevented).toBe(false);
  });

  it('(e) Ctrl+N bei offenem Dialog navigiert nicht', async () => {
    const router = renderShell(true);
    await screen.findByText('Test-Dialog');
    pressCtrl('n');
    expect(router.state.location.pathname).toBe('/');
  });
});

// D-11: Alt+Links, Alt+Rechts und die Seitentasten der Maus sind in WebView2 "Zurück"
// und "Vorwärts". Sie dürfen keinen offenen Dialog samt Eingaben abbauen. jsdom
// navigiert nicht, geprüft wird deshalb `defaultPrevented`.
describe('AppShell: kein Seitenwechsel aus einem Dialog', () => {
  beforeEach(() => {
    mockGetSettings.mockRejectedValue('nicht verfügbar');
  });

  function dispatch<E extends Event>(target: EventTarget, ev: E): E {
    act(() => {
      target.dispatchEvent(ev);
    });
    return ev;
  }
  const key = (target: EventTarget, init: KeyboardEventInit) =>
    dispatch(target, new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init }));
  const mouseUp = (target: EventTarget, button: number) =>
    dispatch(target, new MouseEvent('mouseup', { bubbles: true, cancelable: true, button }));

  async function openDialog() {
    renderShell(true);
    return screen.findByRole('textbox', { name: 'Testfeld' });
  }
  async function noDialog() {
    renderShell(false);
    await screen.findByTestId('loc');
    return document.body;
  }

  const historyInputs: [string, (target: EventTarget) => Event][] = [
    ['Alt+Links', (t) => key(t, { key: 'ArrowLeft', altKey: true })],
    ['Alt+Rechts', (t) => key(t, { key: 'ArrowRight', altKey: true })],
    ['Maustaste 3 (zurück)', (t) => mouseUp(t, 3)],
    ['Maustaste 4 (vorwärts)', (t) => mouseUp(t, 4)],
  ];

  it.each(historyInputs)('%s wird bei offenem Dialog verhindert', async (_name, send) => {
    const input = await openDialog();
    expect(send(input).defaultPrevented).toBe(true);
  });

  it.each(historyInputs)('%s bleibt ohne Dialog unberührt', async (_name, send) => {
    const body = await noDialog();
    expect(send(body).defaultPrevented).toBe(false);
  });

  it.each(historyInputs)(
    '%s wird auch verhindert, wenn das Feld die Weitergabe stoppt',
    async (_name, send) => {
      const input = await openDialog();
      for (const type of ['keydown', 'mouseup']) {
        input.addEventListener(type, (e) => e.stopPropagation());
      }
      expect(send(input).defaultPrevented).toBe(true);
    },
  );

  // „Zurück“ und „Aktualisieren“ im Menü von WebView2 bauten den Dialog samt Eingaben ab.
  const rightClick = (target: EventTarget) =>
    dispatch(target, new MouseEvent('contextmenu', { bubbles: true, cancelable: true, button: 2 }));

  it('sperrt das Kontextmenü auf und neben einem offenen Dialog', async () => {
    await openDialog();
    expect(rightClick(screen.getByText('Test-Dialog')).defaultPrevented).toBe(true);
    expect(rightClick(screen.getByTestId('overlay')).defaultPrevented).toBe(true);
  });

  it('lässt das Kontextmenü in Textfeldern stehen, nicht in gesperrten oder Uhrzeitfeldern', async () => {
    const input = (await openDialog()) as HTMLInputElement;
    expect(rightClick(input).defaultPrevented).toBe(false);
    input.disabled = true;
    expect(rightClick(input).defaultPrevented).toBe(true);
    input.disabled = false;
    input.type = 'time';
    expect(rightClick(input).defaultPrevented).toBe(true);
  });

  it('lässt das Kontextmenü auf markiertem Text stehen, daneben nicht', async () => {
    await openDialog();
    const title = screen.getByText('Test-Dialog');
    const rect = { left: 0, right: 50, top: 0, bottom: 20 };
    // jsdom kennt keine Maße.
    Object.assign(Range.prototype, { getClientRects: () => [rect] });
    window.getSelection()!.selectAllChildren(title);
    const at = (clientX: number) =>
      dispatch(
        title,
        new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX, clientY: 10 }),
      );
    expect(at(10).defaultPrevented).toBe(false);
    expect(at(200).defaultPrevented).toBe(true);
    window.getSelection()!.removeAllRanges();
  });

  it('lässt das Kontextmenü ohne Dialog stehen', async () => {
    expect(rightClick(await noDialog()).defaultPrevented).toBe(false);
  });

  // Radix schließt schon beim `pointerdown` neben dem Dialog. Danach wäre beim `mouseup`
  // kein Dialog mehr offen, und die Seite würde wechseln.
  async function pressOnOverlay(button: number) {
    await openDialog();
    // Radix meldet seinen Beobachter erst einen Takt nach dem Öffnen an.
    await act(() => new Promise((resolve) => setTimeout(resolve, 0)));
    const overlay = screen.getByTestId('overlay');
    const down = dispatch(
      overlay,
      new MouseEvent('pointerdown', { bubbles: true, cancelable: true, button }),
    );
    const up = mouseUp(overlay.isConnected ? overlay : document.body, button);
    return { down, up };
  }

  it.each([3, 4])('Maustaste %i neben dem Dialog lässt ihn offen', async (button) => {
    const { down, up } = await pressOnOverlay(button);
    expect(screen.queryByRole('dialog')).toBeInTheDocument();
    expect(up.defaultPrevented).toBe(true);
    // `preventDefault` hier würde in WebView2 `mousedown` und `mouseup` unterdrücken.
    expect(down.defaultPrevented).toBe(false);
  });

  it('die linke Taste neben dem Dialog schließt ihn weiter', async () => {
    await pressOnOverlay(0);
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it.each([3, 4])('ohne Dialog kommt `pointerdown` der Taste %i an', async (button) => {
    const body = await noDialog();
    const seen = vi.fn();
    document.addEventListener('pointerdown', seen);
    dispatch(body, new MouseEvent('pointerdown', { bubbles: true, cancelable: true, button }));
    document.removeEventListener('pointerdown', seen);
    expect(seen).toHaveBeenCalledTimes(1);
  });

  it.each([
    ['Linksklick', 0],
    ['Mittelklick', 1],
    ['Rechtsklick', 2],
  ])('%s bleibt bei offenem Dialog unberührt', async (_name, button) => {
    const input = await openDialog();
    expect(mouseUp(input, button).defaultPrevented).toBe(false);
  });

  it.each([
    ['Alt+Hoch', { key: 'ArrowUp', altKey: true }],
    ['Alt+T', { key: 't', altKey: true }],
    ['Alt+F4', { key: 'F4', altKey: true }],
    ['Pfeil links', { key: 'ArrowLeft' }],
    ['Pfeil rechts', { key: 'ArrowRight' }],
  ])('%s bleibt bei offenem Dialog unberührt', async (_name, init) => {
    const input = await openDialog();
    expect(key(input, init).defaultPrevented).toBe(false);
  });
});

// D-25 (Plan 11-17): dauerhafter Hinweis, solange ein gespeichertes Passwort an einen
// nicht bestätigten Server ginge.
describe('AppShell: Hinweis zum unbestätigten Server', () => {
  const calendar: Settings = {
    ...mockSettings,
    caldav_connected: 1,
    caldav_url: 'https://dav.fremd.example/geheim',
    caldav_password_state: 'set',
    caldav_server: {
      state: 'unconfirmed',
      entered: 'https://dav.fremd.example',
      home: 'https://p7.dav.fremd.example',
      entered_confirmed: false,
      session_only: false,
    },
  };
  const both: Settings = {
    ...calendar,
    smtp_server: {
      state: 'unconfirmed',
      host: 'mail.fremd.example',
      port: 25,
      encryption: 'NONE',
      host_valid: true,
      session_only: false,
    },
  };
  let db: Settings;
  const hints = () => screen.queryByRole('status', { name: 'Server noch nicht bestätigt' });

  beforeEach(() => {
    vi.clearAllMocks();
    sync.running = false;
    db = mockSettings;
    mockGetSettings.mockImplementation(() => Promise.resolve({ ...db }));
    mockConfirmCaldavServer.mockImplementation(() => {
      db = { ...db, caldav_server: { ...db.caldav_server, state: 'confirmed' } };
      return Promise.resolve();
    });
  });

  async function mount() {
    const router = renderShell(false);
    await waitFor(() => expect(mockGetSettings).toHaveBeenCalled());
    await act(() => Promise.resolve());
    return router;
  }

  it('nennt beide Server und dass nichts gesendet wurde', async () => {
    db = both;
    await mount();
    expect(hints()).toHaveTextContent('https://dav.fremd.example');
    expect(hints()).toHaveTextContent('https://p7.dav.fremd.example');
    expect(hints()).toHaveTextContent('mail.fremd.example · Port 25');
    expect(hints()).toHaveTextContent('nichts gesendet');
    expect(hints()?.textContent).not.toContain('geheim');
    expect(within(hints()!).getAllByRole('button', { name: 'Server prüfen' })).toHaveLength(2);
  });

  it.each(['unset', 'unreadable'] as const)('kein Hinweis bei Passwort „%s“', async (state) => {
    db = { ...both, caldav_password_state: state, smtp_password_state: state };
    await mount();
    expect(hints()).not.toBeInTheDocument();
  });

  it('erscheint nach einem Sync ohne Neustart', async () => {
    await mount();
    expect(hints()).not.toBeInTheDocument();
    db = calendar;
    setSyncing(true);
    setSyncing(false);
    await waitFor(() => expect(hints()).toBeInTheDocument());
  });

  it('„Server prüfen“ lädt auch den Hinweis neu', async () => {
    db = calendar;
    await mount();
    db = {
      ...calendar,
      caldav_server: { ...calendar.caldav_server, entered: 'https://neu.example' },
    };
    fireEvent.click(within(hints()!).getByRole('button', { name: 'Server prüfen' }));
    await waitFor(() => expect(hints()).toHaveTextContent('https://neu.example'));
  });

  it('„Server prüfen“ öffnet den Reiter, auch wenn die Einstellungen offen sind; Bestätigen räumt ab', async () => {
    db = both;
    const router = await mount();
    const check = (index: number) =>
      fireEvent.click(within(hints()!).getAllByRole('button', { name: 'Server prüfen' })[index]);

    check(0);
    const tab = (name: string) => screen.getByRole('tab', { name });
    await waitFor(() => expect(tab('iCloud')).toHaveAttribute('aria-selected', 'true'));
    expect(router.state.location.pathname).toBe('/settings');

    check(1);
    await waitFor(() => expect(tab('E-Mail')).toHaveAttribute('aria-selected', 'true'));
    expect(
      await screen.findByRole('group', { name: 'Server noch nicht bestätigt' }),
    ).toHaveTextContent('mail.fremd.example · Port 25');

    check(0);
    await waitFor(() => expect(tab('iCloud')).toHaveAttribute('aria-selected', 'true'));
    fireEvent.click(await screen.findByRole('button', { name: 'Server bestätigen' }));
    await waitFor(() => expect(hints()).not.toHaveTextContent('dav.fremd.example'));
    expect(hints()).toHaveTextContent('mail.fremd.example');
  });
});

describe('AppShell Meldung „Zugangsdaten nicht lesbar“', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockGetSettings.mockRejectedValue('nicht verfügbar');
    mockGetStartupStatus.mockResolvedValueOnce({
      fallbackActive: false,
      requestedPath: null,
      credentialsUnreadable: true,
      fallbackReason: null,
    });
  });

  /** Drückt „Einstellungen öffnen“ so, wie sonner es tut. */
  async function pressToastAction(): Promise<MouseEvent> {
    await waitFor(() => expect(toast.warning).toHaveBeenCalled());
    const options = vi.mocked(toast.warning).mock.calls[0][1] as unknown as {
      action: { onClick: (e: MouseEvent) => void };
    };
    const ev = new MouseEvent('click', { bubbles: true, cancelable: true });
    await act(async () => {
      options.action.onClick(ev);
      await Promise.resolve();
    });
    return ev;
  }

  it('navigiert bei offenem Dialog nicht und lässt die Meldung stehen', async () => {
    const router = renderShell(true);
    await screen.findByText('Test-Dialog');
    const ev = await pressToastAction();
    expect(router.state.location.pathname).toBe('/');
    expect(screen.getByLabelText('Testfeld')).toBeInTheDocument();
    // sonner schließt die Meldung dann nicht.
    expect(ev.defaultPrevented).toBe(true);
  });

  it('öffnet die Einstellungen auch neben dem Mitglied-Detailpanel', async () => {
    mockGetSettings.mockResolvedValue(mockSettings);
    const router = renderShell(false);
    // Das Panel ist nicht modal und enthält keine Eingaben.
    const panel = document.createElement('aside');
    panel.setAttribute('role', 'complementary');
    panel.setAttribute('aria-label', 'Mitglied-Details');
    document.body.append(panel);
    try {
      await pressToastAction();
      await waitFor(() => expect(router.state.location.pathname).toBe('/settings'));
    } finally {
      panel.remove();
    }
  });

  it('öffnet ohne Dialog die Einstellungen', async () => {
    mockGetSettings.mockResolvedValue(mockSettings);
    const router = renderShell(false);
    const ev = await pressToastAction();
    await waitFor(() => expect(router.state.location.pathname).toBe('/settings'));
    expect(ev.defaultPrevented).toBe(false);
  });
});
