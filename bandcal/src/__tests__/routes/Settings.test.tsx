import { useSyncExternalStore } from 'react';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor, act, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { createMemoryRouter, RouterProvider } from 'react-router';
import SettingsPage from '@/routes/Settings';
import { showApiError } from '@/lib/errors';
import { toast } from 'sonner';
import { SettingsProvider } from '@/hooks/useSettings';
import AppShell from '@/components/layout/AppShell';
import { mockSettings } from '@/__tests__/fixtures/fixtures';
import type { SettingKey, Settings } from '@/lib/api';
import { settingsPatchFor } from '@/lib/settingsPatch';

// D-25 (Plan 11-17): Die offene Einstellungsseite lädt nach Sync und Navigation neu,
// ohne Eingaben oder Reiter zu verlieren.

const sync = vi.hoisted(() => ({ running: false, listeners: new Set<() => void>() }));
vi.mock('@/hooks/useSyncState', () => ({
  SyncProvider: ({ children }: { children: React.ReactNode }) => <>{children}</>,
  useSyncState: () => ({
    triggerFullSync: vi.fn(),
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
const mockUpdateSetting = vi.fn();
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getSettings: () => mockGetSettings() as Promise<unknown>,
      saveSmtpServer: (...args: unknown[]) => mockSaveSmtpServer(...args) as Promise<unknown>,
      updateSetting: (...args: unknown[]) => mockUpdateSetting(...args) as Promise<unknown>,
      getBandLogo: () => Promise.resolve(null),
      getStartupStatus: () => Promise.reject(new Error('nicht verfügbar')),
    },
  };
});
// Für die Läufe mit AppShell: nur, was mit dem Nachladen nichts zu tun hat.
vi.mock('@/components/layout/Sidebar', () => ({ default: () => null }));
vi.mock('@/components/layout/Header', () => ({ default: () => null }));
vi.mock('@/components/ui/sonner', () => ({ Toaster: () => null }));
vi.mock('@/components/icloud/IcloudTransferDialog', () => ({ IcloudTransferDialog: () => null }));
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

/** `shell`: unter dem echten AppShell, der nach einem Sync nachlädt und den Provider mitbringt. */
function renderPage(tab?: string, shell = false) {
  const page = { path: '/settings', element: <SettingsPage /> };
  const router = createMemoryRouter(
    shell ? [{ path: '/', element: <AppShell />, children: [page] }] : [page],
    { initialEntries: [{ pathname: '/settings', state: tab ? { tab } : null }] },
  );
  const app = <RouterProvider router={router} />;
  render(shell ? app : <SettingsProvider>{app}</SettingsProvider>);
  return router;
}

async function mount(tab?: string, shell = false) {
  const router = renderPage(tab, shell);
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

  it('ein Sync-Ende holt die Einstellungen genau einmal', async () => {
    await mount('email', true);
    mockGetSettings.mockClear();

    finishSync();
    await act(() => Promise.resolve());

    expect(mockGetSettings).toHaveBeenCalledTimes(1);
  });

  it('nach einem Sync zählt die eine Anfrage, keine zweite macht daraus einen Ladefehler', async () => {
    await mount('email', true);
    mockGetSettings
      .mockImplementationOnce(() => Promise.resolve({ ...db, smtp_port: 2525 }))
      .mockRejectedValue('Datei nicht erreichbar');

    finishSync();

    await waitFor(() => expect(screen.getByLabelText('Port')).toHaveValue(2525));
    expect(screen.queryByText('Datei nicht erreichbar')).not.toBeInTheDocument();
    expect(showApiError).not.toHaveBeenCalled();
  });

  it('lädt nach einem Sync neu und zeigt den Hinweis ohne Verlassen der Seite', async () => {
    await mount('email', true);
    const box = () => screen.queryByRole('group', { name: 'Server noch nicht bestätigt' });
    expect(box()).not.toBeInTheDocument();

    db = { ...db, smtp_server: { ...db.smtp_server, state: 'unconfirmed' } };
    finishSync();
    await waitFor(() => expect(box()).toBeInTheDocument());
  });

  it('gescheitertes Nachladen lässt Reiter, Eingabe und Stand stehen', async () => {
    await mount('email', true);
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
    await mount('email', true);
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
    await mount('email', true);
    const answers: ((s: Settings) => void)[] = [];
    mockGetSettings.mockImplementation(
      () => new Promise<Settings>((resolve) => answers.push(resolve)),
    );
    finishSync();
    finishSync();
    // Je Sync eine Anfrage, sie kommt von AppShell.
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

  // `fireEvent` verschiebt den Fokus nicht: Gespeichert würde hier nur, wenn die Seite
  // selbst das Feld verlässt (`leaveFocusedField`).
  async function typeHost() {
    const user = userEvent.setup();
    mockSaveSmtpServer.mockResolvedValue(undefined);
    await mount('email');
    const host = screen.getByLabelText('SMTP-Host');
    await user.clear(host);
    await user.type(host, 'getippt.example');
    return host;
  }

  it.each([
    ['Rechtsklick', { button: 2 }],
    ['Strg+Klick', { button: 0, ctrlKey: true }],
  ])('%s auf einen Reiter lässt Feld und Reiter, ohne zu speichern', async (_, init) => {
    const host = await typeHost();

    fireEvent.mouseDown(tab('iCloud'), init);
    await act(() => Promise.resolve());

    expect(host).toHaveFocus();
    expect(selected('E-Mail')).toBe(true);
    expect(mockSaveSmtpServer).not.toHaveBeenCalled();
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
    expect(showApiError).toHaveBeenCalledWith(
      'Datei nicht erreichbar',
      'Einstellungen konnten nicht geladen werden',
    );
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

// A1: Gespeicherte Werte stehen nach einem Reiterwechsel da, auch wenn das Speichern
// erst nach dem Wechsel fertig wird.
describe('Einstellungen: Speichern und Reiterwechsel', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    sync.running = false;
    db = mockSettings;
    mockGetSettings.mockImplementation(() => Promise.resolve({ ...db }));
    mockUpdateSetting.mockImplementation((key: SettingKey, value: string) => {
      write(key, value);
      return Promise.resolve();
    });
  });

  function write(key: SettingKey, value: string) {
    db = { ...db, ...settingsPatchFor(key, value) };
  }

  /** Das nächste updateSetting hängt, bis der Test es abschließt. */
  function holdSave() {
    let finish = () => {};
    mockUpdateSetting.mockImplementationOnce(
      (key: SettingKey, value: string) =>
        new Promise<void>((resolve) => {
          finish = () => {
            write(key, value);
            resolve();
          };
        }),
    );
    return () =>
      act(() => {
        finish();
        return Promise.resolve();
      });
  }

  const field = (label: string) => screen.getByLabelText(label);
  const goTo = (user: ReturnType<typeof userEvent.setup>, name: string) =>
    user.click(screen.getByRole('tab', { name }));
  async function enter(user: ReturnType<typeof userEvent.setup>, label: string, value: string) {
    await user.clear(field(label));
    await user.type(field(label), value);
  }

  it('der sofort gespeicherte Bandname steht nach der Rückkehr da', async () => {
    const user = userEvent.setup();
    await mount();
    await enter(user, 'Bandname', 'Neue Band');
    await goTo(user, 'E-Mail');
    await goTo(user, 'Allgemein');
    expect(field('Bandname')).toHaveValue('Neue Band');
  });

  it('der erst nach der Rückkehr gespeicherte Bandname erscheint dann', async () => {
    const user = userEvent.setup();
    await mount();
    const finish = holdSave();
    await enter(user, 'Bandname', 'Neue Band');
    await goTo(user, 'E-Mail');
    await goTo(user, 'Allgemein');
    await finish();
    expect(field('Bandname')).toHaveValue('Neue Band');
  });

  it('der spät gespeicherte SMTP-Benutzername erscheint', async () => {
    const user = userEvent.setup();
    await mount('email');
    const finish = holdSave();
    await enter(user, 'Benutzername', 'neu@band.example');
    await goTo(user, 'Allgemein');
    await goTo(user, 'E-Mail');
    await finish();
    expect(field('Benutzername')).toHaveValue('neu@band.example');
  });

  it('der Test-Empfänger folgt der spät gespeicherten Absender-E-Mail', async () => {
    const user = userEvent.setup();
    await mount();
    const finish = holdSave();
    await enter(user, 'Absender-E-Mail', 'neu@band.example');
    await goTo(user, 'E-Mail');
    await finish();
    expect(field('Empfänger')).toHaveValue('neu@band.example');
  });

  it('ein selbst getippter Empfänger bleibt beim späten Speichern stehen', async () => {
    const user = userEvent.setup();
    await mount();
    const finish = holdSave();
    await enter(user, 'Absender-E-Mail', 'neu@band.example');
    await goTo(user, 'E-Mail');
    fireEvent.change(field('Empfänger'), { target: { value: 'test@band.example' } });
    await finish();
    expect(field('Empfänger')).toHaveValue('test@band.example');
  });

  it('nach neu gesetztem SMTP-Passwort ist die Test-E-Mail möglich, ohne Klartext', async () => {
    const user = userEvent.setup();
    db = { ...db, smtp_password_state: 'unset' };
    await mount('email');
    await user.type(field('Passwort'), 'streng-geheim');
    await goTo(user, 'Allgemein');
    await goTo(user, 'E-Mail');
    expect(field('Passwort')).toHaveValue('');
    expect(field('Passwort')).toHaveAttribute('placeholder', '••••••••');
    expect(screen.getByRole('button', { name: 'Test-E-Mail senden' })).toBeEnabled();
  });

  it('das Speichern eines Feldes überschreibt die Eingabe im nächsten nicht', async () => {
    const user = userEvent.setup();
    await mount();
    const finish = holdSave();
    await enter(user, 'Bandname', 'Neue Band');
    await enter(user, 'Absendername', 'Wird gerade getippt');
    await finish();
    expect(field('Absendername')).toHaveValue('Wird gerade getippt');
    expect(field('Bandname')).toHaveValue('Neue Band');
  });

  // Ein fremder Wert ist der neue gespeicherte Stand, ersetzt die Eingabe aber nicht.
  it('ein spät gelungenes Speichern überschreibt die gescheiterte Eingabe nicht', async () => {
    const user = userEvent.setup();
    const before = db.smtp_user;
    await mount('email');
    const finish = holdSave();
    mockUpdateSetting.mockRejectedValueOnce('Datenbank gesperrt');
    await enter(user, 'Benutzername', 'aaa@band.example');
    await user.tab();
    await enter(user, 'Benutzername', 'bbb@band.example');
    await user.tab();
    await finish();
    expect(field('Benutzername')).toHaveValue('bbb@band.example');
    expect(screen.getByText('Datenbank gesperrt')).toBeInTheDocument();

    // Gespeichert ist jetzt AAA: Zurück auf den alten Namen ist eine Änderung.
    await enter(user, 'Benutzername', before);
    await user.tab();
    expect(mockUpdateSetting).toHaveBeenLastCalledWith('smtp_user', before);
  });

  it('ein Nachladen überschreibt die gescheiterte Eingabe im Benutzernamen nicht', async () => {
    const user = userEvent.setup();
    await mount('email', true);
    mockUpdateSetting.mockRejectedValueOnce('Datenbank gesperrt');
    await enter(user, 'Benutzername', 'bbb@band.example');
    await user.tab();
    await screen.findByText('Datenbank gesperrt');

    db = { ...db, smtp_user: 'fremd@band.example', smtp_port: 2525 };
    finishSync();
    await waitFor(() => expect(field('Port')).toHaveValue(2525));
    expect(field('Benutzername')).toHaveValue('bbb@band.example');
  });

  // Der Kontext kennt den Server erst nach dem Nachladen.
  it('ein anderes Speichern holt den alten SMTP-Host nicht zurück', async () => {
    const user = userEvent.setup();
    mockSaveSmtpServer.mockResolvedValue(undefined);
    await mount('email');
    mockGetSettings.mockImplementation(() => new Promise(() => {}));
    await enter(user, 'SMTP-Host', 'neu.example');
    await enter(user, 'Benutzername', 'neu@band.example');
    await user.tab();
    await waitFor(() => expect(mockUpdateSetting).toHaveBeenCalled());
    expect(field('SMTP-Host')).toHaveValue('neu.example');
  });

  // Die Bestätigung gilt der alten Adresse, nicht der gerade gespeicherten.
  it('eine gespeicherte neue CalDAV-Adresse gilt vor dem Nachladen nicht als bestätigt', async () => {
    const user = userEvent.setup();
    db = { ...db, caldav_url: 'https://alt.example/' };
    await mount('icloud');
    mockGetSettings.mockImplementation(() => new Promise(() => {}));
    await enter(user, 'CalDAV-URL', 'https://neu.example/');
    await goTo(user, 'Allgemein');
    await goTo(user, 'iCloud');
    expect(field('CalDAV-URL')).toHaveValue('https://neu.example/');
    expect(
      screen.getByRole('button', { name: 'Server bestätigen und Verbindung testen' }),
    ).toBeInTheDocument();
  });
});

// A2: Scheitert das Speichern erst, nachdem das Feld ausgehängt ist, sagt es ein Toast.
describe('Einstellungen: Speicherfehler nach dem Reiterwechsel', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    sync.running = false;
    db = mockSettings;
    mockGetSettings.mockImplementation(() => Promise.resolve({ ...db }));
  });

  /** Der nächste Aufruf hängt, bis der Test ihn scheitern lässt. */
  function holdFailure(mock: typeof mockUpdateSetting, reason: string) {
    let fail = () => {};
    mock.mockImplementationOnce(
      () =>
        new Promise<void>((_, reject) => {
          // Tauri lehnt mit Text ab, nicht mit Error.
          // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors
          fail = () => reject(reason);
        }),
    );
    return () =>
      act(() => {
        fail();
        return Promise.resolve();
      });
  }

  const field = (label: string) => screen.getByLabelText(label);
  const tab = (name: string) => screen.getByRole('tab', { name });
  async function enter(user: ReturnType<typeof userEvent.setup>, label: string, value: string) {
    await user.clear(field(label));
    await user.type(field(label), value);
  }
  const PORT_REASON = "Ungültiger SMTP-Port: '99999' muss zwischen 1 und 65535 liegen";

  it('ungültiger Port und sofortiger Wechsel: ein Toast mit Feldname und Grund', async () => {
    const user = userEvent.setup();
    await mount('email');
    const fail = holdFailure(mockSaveSmtpServer, PORT_REASON);
    await enter(user, 'Port', '99999');
    await user.click(tab('iCloud'));
    await fail();
    expect(toast.error).toHaveBeenCalledTimes(1);
    expect(toast.error).toHaveBeenCalledWith(
      `Port konnte nicht gespeichert werden: ${PORT_REASON}`,
      {
        duration: 10000,
      },
    );
  });

  it('solange das Feld da ist, steht der Fehler nur am Feld', async () => {
    const user = userEvent.setup();
    await mount('email');
    const fail = holdFailure(mockSaveSmtpServer, PORT_REASON);
    await enter(user, 'Port', '99999');
    await user.tab();
    await fail();
    expect(screen.getByText(PORT_REASON)).toBeInTheDocument();
    expect(toast.error).not.toHaveBeenCalled();
  });

  it('auch ein Feld ohne save-Funktion meldet den Fehler nach dem Wechsel', async () => {
    const user = userEvent.setup();
    await mount();
    const fail = holdFailure(mockUpdateSetting, 'Datenbank gesperrt');
    await enter(user, 'Bandname', 'Neue Band');
    await user.click(tab('E-Mail'));
    await fail();
    expect(toast.error).toHaveBeenCalledWith(
      'Bandname konnte nicht gespeichert werden: Datenbank gesperrt',
      { duration: 10000 },
    );
  });

  it.each([
    ['email', 'Passwort', 'streng-geheim', 'Verschlüsseln von streng-geheim gescheitert'],
    [
      'icloud',
      'CalDAV-URL',
      'http://ich:streng-geheim@dav.example/',
      'Unsichere CalDAV-URL (nur HTTPS erlaubt): http://ich:streng-geheim@dav.example/',
    ],
  ])('der Toast (%s, %s) enthält kein Passwort', async (tabId, label, value, reason) => {
    const user = userEvent.setup();
    await mount(tabId);
    const fail = holdFailure(mockUpdateSetting, reason);
    await enter(user, label, value);
    await user.click(tab('Allgemein'));
    await fail();
    expect(toast.error).toHaveBeenCalledTimes(1);
    expect(vi.mocked(toast.error).mock.calls[0][0]).toContain(`${label} konnte nicht`);
    expect(vi.mocked(toast.error).mock.calls[0][0]).not.toContain('streng-geheim');
  });
});

describe('Einstellungen: kurze Geheimnisse im Toast', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    sync.running = false;
    db = mockSettings;
    mockGetSettings.mockImplementation(() => Promise.resolve({ ...db }));
  });

  // Unter vier Zeichen träfe das Ersetzen zufällige Stellen und verriete so den Wert.
  it('bei weniger als vier Zeichen fehlt der Grund ganz', async () => {
    const user = userEvent.setup();
    await mount('email');
    let fail = () => {};
    mockUpdateSetting.mockImplementationOnce(
      () =>
        new Promise<void>((_, reject) => {
          // Tauri lehnt mit Text ab, nicht mit Error.
          // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors
          fail = () => reject('Schlüssel ab1 abgelehnt');
        }),
    );
    await user.type(screen.getByLabelText('Passwort'), 'ab1');
    await user.click(screen.getByRole('tab', { name: 'Allgemein' }));
    await act(() => {
      fail();
      return Promise.resolve();
    });
    expect(toast.error).toHaveBeenCalledWith('Passwort konnte nicht gespeichert werden', {
      duration: 10000,
    });
  });
});
