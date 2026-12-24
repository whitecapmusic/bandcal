import { useSyncExternalStore } from 'react';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor, act } from '@testing-library/react';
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

async function mount(tab?: string) {
  const router = createMemoryRouter([{ path: '/settings', element: <SettingsPage /> }], {
    initialEntries: [{ pathname: '/settings', state: tab ? { tab } : null }],
  });
  render(
    <SettingsProvider>
      <RouterProvider router={router} />
    </SettingsProvider>,
  );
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
