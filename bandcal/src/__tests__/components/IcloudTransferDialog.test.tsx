import { StrictMode, useCallback, useEffect, useState } from 'react';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor, act } from '@testing-library/react';
import { createMemoryRouter, RouterProvider } from 'react-router';
import { toast } from 'sonner';
import { IcloudTransferDialog } from '@/components/icloud/IcloudTransferDialog';
import AppShell from '@/components/layout/AppShell';
import { CalDavSection } from '@/components/settings/CalDavSection';
import { SettingsProvider, useSettings } from '@/hooks/useSettings';
import { mockSettings } from '@/__tests__/fixtures/fixtures';
import { api, type Settings } from '@/lib/api';

// D-32 / INT-11: Rückfrage nach einem Kontowechsel. Nur `api` ist gemockt,
// SettingsProvider und Dialog sind echt.

const mockGetSettings = vi.fn();
const mockRevealPassword = vi.fn();
const mockTestConnection = vi.fn();
const mockSelectCalendar = vi.fn();
const mockGetQuestion = vi.fn();
const mockAnswer = vi.fn();

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getSettings: () => mockGetSettings() as Promise<unknown>,
      revealPassword: () => mockRevealPassword() as Promise<unknown>,
      testCaldavConnection: () => mockTestConnection() as Promise<unknown>,
      selectCaldavCalendar: () => mockSelectCalendar() as Promise<unknown>,
      getIcloudTransferQuestion: () => mockGetQuestion() as Promise<unknown>,
      answerIcloudTransfer: (...args: unknown[]) => mockAnswer(...args) as Promise<unknown>,
    },
  };
});

vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), custom: vi.fn() },
}));
// Für die Naht mit dem echten AppShell, wie in AppShell.test.tsx.
vi.mock('@/components/layout/Sidebar', () => ({ default: () => null }));
vi.mock('@/components/layout/Header', () => ({ default: () => null }));
vi.mock('@/components/ui/sonner', () => ({ Toaster: () => null }));
vi.mock('@/hooks/useSyncState', () => ({
  SyncProvider: ({ children }: { children: React.ReactNode }) => <>{children}</>,
  useSyncState: () => ({ triggerFullSync: vi.fn() }),
}));

const ACCOUNT = '/123456/principal/';
const TITLE = 'Termine in den neuen Kalender übertragen?';

const connected: Settings = {
  ...mockSettings,
  caldav_connected: 1,
  caldav_calendar_name: 'Bandkalender',
};
const disconnected: Settings = { ...connected, caldav_connected: 0 };

let patchSettings: (patch: Partial<Settings>) => void = () => {};

/** Ändert den Kontext so, wie es Verbinden und Trennen in den Einstellungen tun. */
function SettingsControl() {
  const { settings, applyLocalSettingsPatch } = useSettings();
  useEffect(() => {
    patchSettings = applyLocalSettingsPatch;
  }, [applyLocalSettingsPatch]);
  return <div data-testid="settings-state">{settings ? 'geladen' : 'leer'}</div>;
}

function renderDialog() {
  return render(
    <SettingsProvider>
      <SettingsControl />
      <IcloudTransferDialog />
    </SettingsProvider>,
  );
}

async function settingsLoaded() {
  await waitFor(() => {
    expect(screen.getByTestId('settings-state')).toHaveTextContent('geladen');
  });
}

/** Lässt alle offenen Promise-Ketten durchlaufen. */
async function flush() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

function button(name: string): HTMLButtonElement {
  return screen.getByRole<HTMLButtonElement>('button', { name });
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe('IcloudTransferDialog (D-32)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockGetSettings.mockReset().mockResolvedValue(connected);
    mockGetQuestion.mockReset().mockResolvedValue({ account: ACCOUNT, count: 3 });
    mockAnswer.mockReset().mockResolvedValue(3);
  });

  it('nennt die Zahl und bietet drei Antworten, Fokus auf „Später entscheiden“', async () => {
    renderDialog();

    const dialog = await screen.findByRole('alertdialog');
    expect(screen.getByText(TITLE)).toBeInTheDocument();
    expect(dialog).toHaveTextContent('Du bist jetzt mit einem anderen iCloud-Konto verbunden.');
    expect(dialog).toHaveTextContent(
      '3 früher weitergeleitete Termine stammen aus dem Kalender des alten Kontos und fehlen im neuen. Sollen sie übertragen werden?',
    );
    expect(dialog).toHaveTextContent('In BandCal bleiben sie in jedem Fall erhalten.');
    expect(button('Nicht übertragen')).toBeEnabled();
    expect(button('Übertragen')).toBeEnabled();
    expect(button('Später entscheiden')).toHaveFocus();
    // T-10-62: der Principal erscheint nirgends.
    expect(document.body.innerHTML).not.toContain('123456');
  });

  it('spricht bei genau einem Termin in der Einzahl', async () => {
    mockGetQuestion.mockResolvedValue({ account: ACCOUNT, count: 1 });
    renderDialog();

    const dialog = await screen.findByRole('alertdialog');
    expect(dialog).toHaveTextContent(
      '1 früher weitergeleiteter Termin stammt aus dem Kalender des alten Kontos und fehlt im neuen. Soll er übertragen werden?',
    );
    expect(dialog).toHaveTextContent('In BandCal bleibt er in jedem Fall erhalten.');
  });

  it('zeigt ohne offene Frage nichts', async () => {
    mockGetQuestion.mockResolvedValue(null);
    renderDialog();

    await waitFor(() => expect(mockGetQuestion).toHaveBeenCalledTimes(1));
    await flush();
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });

  it('fragt ohne Verbindung gar nicht erst', async () => {
    mockGetSettings.mockResolvedValue(disconnected);
    renderDialog();
    await settingsLoaded();
    await flush();

    expect(mockGetQuestion).not.toHaveBeenCalled();
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });

  it('bleibt bei gescheiterter Abfrage still und fragt beim nächsten Start wieder', async () => {
    mockGetQuestion.mockRejectedValueOnce('Database error: database is locked');
    const first = renderDialog();

    await waitFor(() => expect(mockGetQuestion).toHaveBeenCalledTimes(1));
    await flush();
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(toast.error).not.toHaveBeenCalled();
    expect(toast.custom).not.toHaveBeenCalled();

    first.unmount();
    renderDialog();
    expect(await screen.findByRole('alertdialog')).toBeInTheDocument();
  });

  it('„Übertragen“ speichert das Ja, schließt und kündigt den nächsten Sync an', async () => {
    renderDialog();
    await screen.findByRole('alertdialog');

    fireEvent.click(button('Übertragen'));

    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
    expect(mockAnswer).toHaveBeenCalledTimes(1);
    expect(mockAnswer).toHaveBeenCalledWith(ACCOUNT, true);
    expect(toast.success).toHaveBeenCalledWith(
      'Die Termine werden beim nächsten Sync übertragen',
      expect.anything(),
    );
    expect(JSON.stringify(vi.mocked(toast.success).mock.calls)).not.toContain('123456');
  });

  it('„Nicht übertragen“ speichert das Nein und schließt ohne Hinweis', async () => {
    renderDialog();
    await screen.findByRole('alertdialog');

    fireEvent.click(button('Nicht übertragen'));

    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
    expect(mockAnswer).toHaveBeenCalledTimes(1);
    expect(mockAnswer).toHaveBeenCalledWith(ACCOUNT, false);
    expect(toast.success).not.toHaveBeenCalled();
  });

  it.each([
    ['ESC', () => fireEvent.keyDown(document.activeElement ?? document.body, { key: 'Escape' })],
    ['„Später entscheiden“', () => fireEvent.click(button('Später entscheiden'))],
    ['X', () => fireEvent.click(button('Schließen'))],
  ])(
    'Schließen ohne Antwort über %s speichert nichts; der nächste Start fragt wieder',
    async (_name, close) => {
      const first = renderDialog();
      await screen.findByRole('alertdialog');

      close();

      await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
      await flush();
      expect(mockAnswer).not.toHaveBeenCalled();

      first.unmount();
      renderDialog();
      expect(await screen.findByRole('alertdialog')).toBeInTheDocument();
    },
  );

  it('bleibt bei gescheiterter Antwort offen und zeigt den Fehler aus dem Backend', async () => {
    mockAnswer.mockRejectedValue('Database error: database is locked');
    renderDialog();
    await screen.findByRole('alertdialog');

    fireEvent.click(button('Übertragen'));

    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Database error: database is locked',
    );
    await flush();
    expect(screen.getByRole('alertdialog')).toBeInTheDocument();
    expect(button('Übertragen')).toBeEnabled();
    expect(button('Nicht übertragen')).toBeEnabled();
    expect(button('Später entscheiden')).toBeEnabled();
    expect(toast.success).not.toHaveBeenCalled();
  });

  it('antwortet nach einer Ablehnung mit dem Konto aus der neu geladenen Frage', async () => {
    mockGetQuestion
      .mockResolvedValueOnce({ account: ACCOUNT, count: 3 })
      .mockResolvedValue({ account: '/999999/principal/', count: 2 });
    mockAnswer.mockRejectedValueOnce(
      'Die iCloud-Verbindung hat sich geändert — bitte erneut entscheiden',
    );
    renderDialog();
    await screen.findByRole('alertdialog');

    fireEvent.click(button('Übertragen'));

    await waitFor(() => {
      expect(screen.getByRole('alertdialog')).toHaveTextContent('2 früher weitergeleitete');
    });
    expect(screen.getByRole('alert')).toHaveTextContent('bitte erneut entscheiden');

    fireEvent.click(button('Übertragen'));

    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
    expect(mockAnswer).toHaveBeenLastCalledWith('/999999/principal/', true);
  });

  it.each([
    ['ohne Frage', () => mockGetQuestion.mockResolvedValue(null)],
    ['mit Fehler', () => mockGetQuestion.mockRejectedValue('Database error')],
  ])(
    'behält Frage und Fehler, wenn das Neuladen nach dem Fehlschlag %s endet',
    async (_name, arrange) => {
      mockAnswer.mockRejectedValue('Speichern fehlgeschlagen');
      renderDialog();
      await screen.findByRole('alertdialog');
      arrange();

      fireEvent.click(button('Übertragen'));

      await waitFor(() => expect(mockGetQuestion).toHaveBeenCalledTimes(2));
      await flush();
      expect(screen.getByRole('alertdialog')).toHaveTextContent('3 früher weitergeleitete');
      expect(screen.getByRole('alert')).toHaveTextContent('Speichern fehlgeschlagen');
    },
  );

  it('sperrt während des Speicherns alles und sendet nur eine Antwort', async () => {
    const pending = deferred<number>();
    mockAnswer.mockReturnValue(pending.promise);
    renderDialog();
    await screen.findByRole('alertdialog');
    const transfer = button('Übertragen');

    // Zwei Klicks vor dem nächsten Rendern: `disabled` allein griffe hier nicht.
    act(() => {
      transfer.click();
      transfer.click();
    });

    expect(mockAnswer).toHaveBeenCalledTimes(1);
    for (const name of ['Übertragen', 'Nicht übertragen', 'Später entscheiden', 'Schließen']) {
      expect(button(name)).toBeDisabled();
    }
    fireEvent.keyDown(document.activeElement ?? document.body, { key: 'Escape' });
    expect(screen.getByRole('alertdialog')).toBeInTheDocument();

    await act(async () => {
      pending.resolve(3);
      await pending.promise;
    });
    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
  });

  it('fragt beim Wechsel von 0 auf 1 neu und schließt beim Trennen', async () => {
    mockGetSettings.mockResolvedValue(disconnected);
    renderDialog();
    await settingsLoaded();
    await flush();
    expect(mockGetQuestion).not.toHaveBeenCalled();

    // Der Kalendername bleibt gleich: nur die Verbindung löst die Abfrage aus.
    act(() => patchSettings({ caldav_connected: 1 }));

    expect(await screen.findByRole('alertdialog')).toBeInTheDocument();
    expect(mockGetQuestion).toHaveBeenCalledTimes(1);

    act(() => patchSettings({ caldav_connected: 0 }));

    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
    expect(mockAnswer).not.toHaveBeenCalled();
  });

  it('verwirft eine überholte Antwort der Abfrage', async () => {
    const stale = deferred<{ account: string; count: number }>();
    mockGetQuestion
      .mockReturnValueOnce(stale.promise)
      .mockResolvedValue({ account: ACCOUNT, count: 2 });
    renderDialog();
    await waitFor(() => expect(mockGetQuestion).toHaveBeenCalledTimes(1));

    act(() => patchSettings({ caldav_calendar_name: 'Anderer Kalender' }));
    await waitFor(() => {
      expect(screen.getByRole('alertdialog')).toHaveTextContent('2 früher weitergeleitete');
    });

    await act(async () => {
      stale.resolve({ account: ACCOUNT, count: 9 });
      await stale.promise;
    });

    expect(screen.getByRole('alertdialog')).toHaveTextContent('2 früher weitergeleitete');
  });

  it('fragt auch im StrictMode genau einmal sichtbar', async () => {
    render(
      <StrictMode>
        <SettingsProvider>
          <IcloudTransferDialog />
        </SettingsProvider>
      </StrictMode>,
    );

    expect(await screen.findByRole('alertdialog')).toBeInTheDocument();
    expect(screen.getAllByRole('alertdialog')).toHaveLength(1);
  });
});

/**
 * Wie die Einstellungsseite: eigener Stand, den `onRefresh` neu lädt. Der
 * Kontext ändert sich nur durch das, was `CalDavSection` selbst meldet.
 */
function CalDavHarness() {
  const [settings, setSettings] = useState<Settings | null>(null);
  const load = useCallback(() => void api.getSettings().then(setSettings), []);
  useEffect(() => load(), [load]);
  return settings ? <CalDavSection settings={settings} onRefresh={load} /> : null;
}

describe('IcloudTransferDialog im Zusammenspiel (D-32)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockGetSettings.mockReset().mockResolvedValue(connected);
    mockGetQuestion.mockReset().mockResolvedValue({ account: ACCOUNT, count: 2 });
    mockAnswer.mockReset().mockResolvedValue(2);
  });

  it('erscheint im echten AppShell auf der Startseite und übersteht Routenwechsel', async () => {
    const router = createMemoryRouter(
      [
        {
          path: '/',
          element: <AppShell />,
          children: [
            { index: true, element: <div>Startseite</div> },
            { path: 'members', element: <div>Mitgliederseite</div> },
          ],
        },
      ],
      { initialEntries: ['/'] },
    );
    render(<RouterProvider router={router} />);

    const dialog = await screen.findByRole('alertdialog');
    expect(dialog).toHaveTextContent('2 früher weitergeleitete Termine');
    expect(screen.getByText('Startseite')).toBeInTheDocument();

    await act(() => router.navigate('/members'));
    await flush();

    expect(screen.getByText('Mitgliederseite')).toBeInTheDocument();
    expect(screen.getByRole('alertdialog')).toBe(dialog);
    expect(mockGetQuestion).toHaveBeenCalledTimes(1);
  });

  it('erscheint genau nach dem Verbinden in den Einstellungen', async () => {
    const before: Settings = {
      ...disconnected,
      caldav_calendar_name: '',
      caldav_username: 'test@icloud.com',
      caldav_password_state: 'set',
    };
    let stored = before;
    mockGetSettings.mockImplementation(() => Promise.resolve(stored));
    mockRevealPassword.mockResolvedValue('app-specific-password');
    mockTestConnection.mockResolvedValue({
      calendars: [
        {
          href: '/cal/band/',
          displayName: 'Bandkalender',
          color: null,
          supportsVevent: true,
          ctag: null,
        },
      ],
      remainingEventCopies: 0,
    });
    mockSelectCalendar.mockImplementation(() => {
      stored = { ...before, caldav_connected: 1, caldav_calendar_name: 'Bandkalender' };
      return Promise.resolve({ syncWarning: null });
    });

    render(
      <SettingsProvider>
        <SettingsControl />
        <CalDavHarness />
        <IcloudTransferDialog />
      </SettingsProvider>,
    );
    await settingsLoaded();

    fireEvent.click(await screen.findByRole('button', { name: /Verbindung testen/i }));
    const connect = await screen.findByRole('button', { name: /Bandkalender verbinden/i });
    await flush();
    expect(mockGetQuestion).not.toHaveBeenCalled();

    fireEvent.click(connect);

    expect(await screen.findByRole('alertdialog')).toHaveTextContent(
      '2 früher weitergeleitete Termine',
    );
    expect(mockSelectCalendar).toHaveBeenCalledTimes(1);
    expect(mockGetQuestion).toHaveBeenCalledTimes(1);
  });
});
