import { useSyncExternalStore } from 'react';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor, act, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { createMemoryRouter, RouterProvider } from 'react-router';
import SettingsPage from '@/routes/Settings';
import { SettingsProvider } from '@/hooks/useSettings';
import { mockSettings } from '@/__tests__/fixtures/fixtures';
import type { Settings } from '@/lib/api';

// D-25 (Plan 11-17): Die offene Einstellungsseite lädt nach Sync und Navigation neu,
// ohne Eingaben oder Reiter zu verlieren.

const sync = vi.hoisted(() => ({ running: false, listeners: new Set<() => void>() }));
vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({
    isSyncing: useSyncExternalStore(
      (listener) => {
        sync.listeners.add(listener);
        return () => sync.listeners.delete(listener);
      },
      () => sync.running,
    ),
  }),
}));

const mockGetSettings = vi.fn();
const mockSaveSmtpServer = vi.fn();
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getSettings: () => mockGetSettings() as Promise<unknown>,
      saveSmtpServer: (...args: unknown[]) => mockSaveSmtpServer(...args) as Promise<unknown>,
    },
  };
});
vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn() },
}));

let db: Settings;

function finishSync() {
  for (const running of [true, false]) {
    act(() => {
      sync.running = running;
      sync.listeners.forEach((listener) => listener());
    });
  }
}

function renderPage(tab?: string) {
  const router = createMemoryRouter([{ path: '/settings', element: <SettingsPage /> }], {
    initialEntries: [{ pathname: '/settings', state: tab ? { tab } : null }],
  });
  render(
    <SettingsProvider>
      <RouterProvider router={router} />
    </SettingsProvider>,
  );
  return router;
}

async function mount(tab?: string) {
  const router = renderPage(tab);
  await screen.findByRole('tab', { name: 'E-Mail' });
  await waitFor(() => expect(screen.queryByText('Lade Einstellungen...')).not.toBeInTheDocument());
  return router;
}

const selected = (name: string) =>
  screen.getByRole('tab', { name }).getAttribute('aria-selected') === 'true';

describe('Einstellungen: Nachladen', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    sync.running = false;
    db = mockSettings;
    mockGetSettings.mockImplementation(() => Promise.resolve({ ...db }));
    mockSaveSmtpServer.mockRejectedValue('Datenbank gesperrt');
  });

  it('übernimmt den Reiter aus der Navigation, auch bei erneuter Navigation', async () => {
    const router = await mount('email');
    expect(selected('E-Mail')).toBe(true);

    await act(() => router.navigate('/settings', { state: { tab: 'icloud' } }));
    expect(selected('iCloud')).toBe(true);
  });

  it('lädt nach einem Sync neu und zeigt den Hinweis ohne Verlassen der Seite', async () => {
    await mount('email');
    const box = () => screen.queryByRole('group', { name: 'Server noch nicht bestätigt' });
    expect(box()).not.toBeInTheDocument();

    db = { ...db, smtp_server: { ...db.smtp_server, state: 'unconfirmed' } };
    finishSync();
    await waitFor(() => expect(box()).toBeInTheDocument());
  });

  it('gescheitertes Nachladen lässt Reiter, Eingabe und Stand stehen', async () => {
    await mount('email');
    const host = screen.getByLabelText('SMTP-Host');
    act(() => host.focus());
    fireEvent.change(host, { target: { value: 'getippt.example' } });
    act(() => host.blur());
    await screen.findByText('Datenbank gesperrt');

    mockGetSettings.mockRejectedValue('Datei nicht erreichbar');
    finishSync();
    await screen.findByText('Datei nicht erreichbar');
    expect(screen.getByLabelText('SMTP-Host')).toHaveValue('getippt.example');
    expect(screen.getByLabelText('Port')).toHaveValue(587);
  });

  it('gelungenes Nachladen ersetzt die ungespeicherte Eingabe nicht', async () => {
    await mount('email');
    const host = screen.getByLabelText('SMTP-Host');
    act(() => host.focus());
    fireEvent.change(host, { target: { value: 'getippt.example' } });
    act(() => host.blur());
    await screen.findByText('Datenbank gesperrt');

    db = { ...db, smtp_host: 'fremd.example', smtp_port: 2525 };
    finishSync();
    await waitFor(() => expect(screen.getByLabelText('Port')).toHaveValue(2525));
    expect(screen.getByLabelText('SMTP-Host')).toHaveValue('getippt.example');
  });

  it('die ältere Antwort, die zuletzt kommt, zählt nicht', async () => {
    await mount('email');
    const answers: ((s: Settings) => void)[] = [];
    mockGetSettings.mockImplementation(
      () => new Promise<Settings>((resolve) => answers.push(resolve)),
    );
    finishSync();
    finishSync();
    // Je Sync eine Anfrage der Seite; der Context wird hier nicht beobachtet.
    expect(answers).toHaveLength(2);

    await act(() => Promise.resolve(answers[1]({ ...db, smtp_port: 2525 })));
    await act(() => Promise.resolve(answers[0]({ ...db, smtp_port: 1111 })));
    expect(screen.getByLabelText('Port')).toHaveValue(2525);
  });
});

// D-01 (Plan 14-02): Die Reiter sind ohne Maus bedienbar.
describe('Einstellungen: Tastatur', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    sync.running = false;
    db = mockSettings;
    mockGetSettings.mockImplementation(() => Promise.resolve({ ...db }));
  });

  const tab = (name: string) => screen.getByRole('tab', { name });
  /** getAllByRole übergeht ausgeblendete Panels. */
  const panel = () => {
    const panels = screen.getAllByRole('tabpanel');
    expect(panels).toHaveLength(1);
    return panels[0];
  };
  const expectActive = async (name: string) => {
    await waitFor(() => expect(tab(name)).toHaveFocus());
    expect(selected(name)).toBe(true);
    expect(panel()).toHaveAccessibleName(name);
  };

  it('Tab führt auf den aktiven Reiter und von dort in das Panel', async () => {
    const user = userEvent.setup();
    await mount('email');
    expect(screen.getByRole('tablist')).toHaveAccessibleName('Einstellungsbereiche');

    await user.tab();
    await expectActive('E-Mail');
    await user.tab();
    expect(panel()).toHaveFocus();
  });

  it('Pfeil runter wählt E-Mail und zeigt sofort dessen Inhalt', async () => {
    const user = userEvent.setup();
    await mount();
    await user.tab();
    await expectActive('Allgemein');

    await user.keyboard('{ArrowDown}');
    await expectActive('E-Mail');
    expect(within(panel()).getByLabelText('SMTP-Host')).toBeInTheDocument();
  });

  it('Ende, Pos1 und Pfeil hoch mit Umlauf wechseln den Reiter', async () => {
    const user = userEvent.setup();
    await mount();
    await user.tab();

    await user.keyboard('{End}');
    await expectActive('iCloud');
    await user.keyboard('{Home}');
    await expectActive('Allgemein');
    await user.keyboard('{ArrowUp}');
    await expectActive('iCloud');
  });

  it('der verlassene Reiter wird ausgehängt', async () => {
    const user = userEvent.setup();
    await mount('email');
    expect(screen.getByLabelText('SMTP-Host')).toBeInTheDocument();
    await user.tab();

    await user.keyboard('{ArrowDown}');
    await expectActive('iCloud');
    expect(screen.queryByLabelText('SMTP-Host')).not.toBeInTheDocument();
  });

  it('Shift+Tab nach einem Sprung landet auf dem gewählten Reiter', async () => {
    const user = userEvent.setup();
    const router = await mount();
    await user.click(tab('E-Mail'));
    await act(() => router.navigate('/settings', { state: { tab: 'icloud' } }));
    act(() => panel().focus());

    await user.tab({ shift: true });
    await expectActive('iCloud');
  });

  it('ein Klick auf einen anderen Reiter speichert die getippte Eingabe', async () => {
    const user = userEvent.setup();
    mockSaveSmtpServer.mockResolvedValue(undefined);
    await mount('email');
    await user.clear(screen.getByLabelText('SMTP-Host'));
    await user.type(screen.getByLabelText('SMTP-Host'), 'getippt.example');

    await user.click(tab('iCloud'));
    expect(selected('iCloud')).toBe(true);
    await waitFor(() => expect(mockSaveSmtpServer).toHaveBeenCalledTimes(1));
    expect(mockSaveSmtpServer.mock.calls[0][0]).toBe('getippt.example');
  });

  it('während des Ladens stehen Hinweis im Panel und Reiter bereit', async () => {
    const user = userEvent.setup();
    mockGetSettings.mockImplementation(() => new Promise(() => {}));
    renderPage();
    expect(within(panel()).getByText('Lade Einstellungen...')).toBeInTheDocument();
    await user.tab();

    await user.keyboard('{ArrowDown}');
    await expectActive('E-Mail');
    expect(within(panel()).getByText('Lade Einstellungen...')).toBeInTheDocument();
  });

  it('nach einem Ladefehler steht die Meldung in jedem aktiven Panel', async () => {
    const user = userEvent.setup();
    mockGetSettings.mockRejectedValue('Datei nicht erreichbar');
    renderPage();
    await screen.findByText('Datei nicht erreichbar');
    expect(within(panel()).getByText('Datei nicht erreichbar')).toBeInTheDocument();
    await user.tab();

    await user.keyboard('{ArrowDown}');
    await expectActive('E-Mail');
    expect(within(panel()).getByText('Datei nicht erreichbar')).toBeInTheDocument();
  });

  it('bringt kein eigenes main mit, das hat schon AppShell', async () => {
    await mount();
    expect(document.querySelector('main')).not.toBeInTheDocument();
  });
});
