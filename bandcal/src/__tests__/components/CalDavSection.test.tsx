import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor, within, act } from '@testing-library/react';
import { toast } from 'sonner';
import { CalDavSection } from '@/components/settings/CalDavSection';
import { resetUntrustedHosts } from '@/lib/untrustedHosts';
import { mockSettings } from '@/__tests__/fixtures/fixtures';
import type { CalendarInfo, ConnectionTestResult, Settings } from '@/lib/api';

// AUD-017: CalDavSection must patch the global SettingsContext directly after
// a successful connect/disconnect so Header.tsx's autoSendEnabled-Memo does
// not stay stale on caldav_connected until the app is restarted.

const mockSelectCaldavCalendar = vi.fn();
const mockDisconnectCaldav = vi.fn();
const mockSelectCaldavBlockerCalendar = vi.fn();
const mockTestCaldavConnection = vi.fn();
const mockRevealPassword = vi.fn();
const mockApplyLocalSettingsPatch = vi.fn();
const mockRefreshSettings = vi.fn();
const mockConfirmCaldavServer = vi.fn();
const mockUpdateSetting = vi.fn();

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      selectCaldavCalendar: (...args: unknown[]) =>
        mockSelectCaldavCalendar(...args) as Promise<unknown>,
      disconnectCaldav: (...args: unknown[]) => mockDisconnectCaldav(...args) as Promise<unknown>,
      selectCaldavBlockerCalendar: (...args: unknown[]) =>
        mockSelectCaldavBlockerCalendar(...args) as Promise<unknown>,
      testCaldavConnection: (...args: unknown[]) =>
        mockTestCaldavConnection(...args) as Promise<unknown>,
      revealPassword: (...args: unknown[]) => mockRevealPassword(...args) as Promise<unknown>,
      confirmCaldavServer: (...args: unknown[]) =>
        mockConfirmCaldavServer(...args) as Promise<unknown>,
      updateSetting: (...args: unknown[]) => mockUpdateSetting(...args) as Promise<unknown>,
    },
  };
});

vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({
    applyLocalSettingsPatch: mockApplyLocalSettingsPatch,
    refreshSettings: mockRefreshSettings,
  }),
}));

vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn() },
}));

const testCalendar: CalendarInfo = {
  href: '/cal/band/',
  displayName: 'Bandkalender',
  color: '#336699',
  supportsVevent: true,
  ctag: null,
};

describe('CalDavSection', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockRevealPassword.mockResolvedValue('app-specific-password');
    mockTestCaldavConnection.mockResolvedValue({
      calendars: [testCalendar],
      remainingEventCopies: 0,
    });
  });

  it('patches the global SettingsContext with caldav_connected: 1 after connecting', async () => {
    mockSelectCaldavCalendar.mockResolvedValue({ syncWarning: null });
    const onRefresh = vi.fn();
    render(
      <CalDavSection
        settings={{
          ...mockSettings,
          caldav_connected: 0,
          caldav_username: 'test@icloud.com',
          caldav_password_state: 'set',
        }}
        onRefresh={onRefresh}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: /Verbindung testen/i }));

    await waitFor(() => {
      expect(screen.getByRole('button', { name: /Bandkalender verbinden/i })).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('button', { name: /Bandkalender verbinden/i }));

    await waitFor(() => {
      expect(mockSelectCaldavCalendar).toHaveBeenCalledWith(
        testCalendar.href,
        testCalendar.displayName,
      );
    });
    expect(mockApplyLocalSettingsPatch).toHaveBeenCalledWith({
      caldav_connected: 1,
      caldav_calendar_name: testCalendar.displayName,
    });
  });

  it('patches the global SettingsContext with caldav_connected: 1 even when connect returns a syncWarning', async () => {
    mockSelectCaldavCalendar.mockResolvedValue({ syncWarning: 'Initialer Sync fehlgeschlagen' });
    const onRefresh = vi.fn();
    render(
      <CalDavSection
        settings={{
          ...mockSettings,
          caldav_connected: 0,
          caldav_username: 'test@icloud.com',
          caldav_password_state: 'set',
        }}
        onRefresh={onRefresh}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: /Verbindung testen/i }));

    await waitFor(() => {
      expect(screen.getByRole('button', { name: /Bandkalender verbinden/i })).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('button', { name: /Bandkalender verbinden/i }));

    await waitFor(() => {
      expect(mockSelectCaldavCalendar).toHaveBeenCalled();
    });
    expect(mockApplyLocalSettingsPatch).toHaveBeenCalledWith({
      caldav_connected: 1,
      caldav_calendar_name: testCalendar.displayName,
    });
  });

  it('patches the global SettingsContext with caldav_connected: 0 after disconnecting', async () => {
    mockDisconnectCaldav.mockResolvedValue({ removed: 0, remaining: 0 });
    const onRefresh = vi.fn();
    render(
      <CalDavSection
        settings={{
          ...mockSettings,
          caldav_connected: 1,
          caldav_calendar_name: 'Bandkalender',
          caldav_blocker_calendar_name: 'Sperrtermine',
        }}
        onRefresh={onRefresh}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: /Verbindung trennen/i }));
    fireEvent.click(screen.getByRole('button', { name: /^Trennen$/i }));

    await waitFor(() => {
      expect(mockDisconnectCaldav).toHaveBeenCalled();
    });
    expect(mockApplyLocalSettingsPatch).toHaveBeenCalledWith({
      caldav_connected: 0,
      caldav_calendar_name: '',
      caldav_blocker_calendar_name: '',
    });
  });

  // D-10: the third password state ('unreadable') must gate the two
  // previously-ungated revealPassword call sites in the connected view.
  it('does not call revealPassword and shows a specific toast when caldav_password_state is unreadable (Kalender wechseln)', () => {
    render(
      <CalDavSection
        settings={{
          ...mockSettings,
          caldav_connected: 1,
          caldav_calendar_name: 'Bandkalender',
          caldav_password_state: 'unreadable',
        }}
        onRefresh={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: /^Kalender wechseln$/i }));

    expect(mockRevealPassword).not.toHaveBeenCalled();
    expect(toast.error).toHaveBeenCalledWith(
      expect.stringContaining('nicht lesbar'),
      expect.objectContaining({ duration: Infinity }),
    );
  });

  it('does not open the blocker calendar picker when caldav_password_state is unreadable', () => {
    render(
      <CalDavSection
        settings={{
          ...mockSettings,
          caldav_connected: 1,
          caldav_calendar_name: 'Bandkalender',
          caldav_password_state: 'unreadable',
        }}
        onRefresh={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: /Kalender auswählen/i }));

    expect(mockRevealPassword).not.toHaveBeenCalled();
    expect(
      screen.queryByRole('button', { name: /Sperrtermin-Kalender verbinden/i }),
    ).not.toBeInTheDocument();
    expect(toast.error).toHaveBeenCalledWith(
      expect.stringContaining('nicht lesbar'),
      expect.objectContaining({ duration: Infinity }),
    );
  });

  // INT-10/INT-11 (SC3): verbliebene Sperrtermine im alten Kalender melden.
  function disconnect() {
    render(
      <CalDavSection
        settings={{ ...mockSettings, caldav_connected: 1, caldav_calendar_name: 'Bandkalender' }}
        onRefresh={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: /Verbindung trennen/i }));
    fireEvent.click(screen.getByRole('button', { name: /^Trennen$/i }));
  }

  function openBlockerPicker() {
    render(
      <CalDavSection
        settings={{
          ...mockSettings,
          caldav_connected: 1,
          caldav_calendar_name: 'Bandkalender',
          caldav_blocker_calendar_name: '',
          caldav_password_state: 'set',
        }}
        onRefresh={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: /Kalender auswählen/i }));
  }

  it('warns with the number of remaining blocker entries after disconnecting', async () => {
    mockDisconnectCaldav.mockResolvedValue({ removed: 2, remaining: 3 });
    disconnect();

    await waitFor(() => {
      expect(toast.warning).toHaveBeenCalledWith(
        'iCloud-Kalender getrennt',
        expect.objectContaining({
          description: expect.stringMatching(
            /^3 Einträge konnten .*von Hand entfernen\.$/,
          ) as string,
          duration: Infinity,
        }),
      );
    });
    expect(toast.success).not.toHaveBeenCalled();
  });

  it('shows the plain success toast when nothing remained after disconnecting', async () => {
    mockDisconnectCaldav.mockResolvedValue({ removed: 2, remaining: 0 });
    disconnect();

    await waitFor(() => {
      expect(toast.success).toHaveBeenCalledWith('iCloud-Kalender getrennt', { duration: 5000 });
    });
    expect(toast.warning).not.toHaveBeenCalled();
  });

  // D-33/D-34: Kopien gelöschter Termine, die in iCloud stehen bleiben.
  const ONE_COPY =
    '1 Eintrag eines gelöschten oder abgesagten Termins steht noch im bisherigen iCloud-Kalender. Bitte dort bei Bedarf von Hand entfernen.';
  const twoCopies =
    '2 Einträge gelöschter oder abgesagter Termine stehen noch im bisherigen iCloud-Kalender. Bitte dort bei Bedarf von Hand entfernen.';

  function expectWarning(title: string, description: string) {
    return waitFor(() => {
      expect(toast.warning).toHaveBeenCalledWith(title, { description, duration: Infinity });
    });
  }

  it('names the remaining event copies after disconnecting', async () => {
    mockDisconnectCaldav.mockResolvedValue({ removed: 0, remaining: 0, remainingEventCopies: 2 });
    disconnect();

    await expectWarning('iCloud-Kalender getrennt', twoCopies);
    expect(toast.success).not.toHaveBeenCalled();
  });

  it('names blocker entries and event copies in one message after disconnecting', async () => {
    mockDisconnectCaldav.mockResolvedValue({ removed: 0, remaining: 1, remainingEventCopies: 1 });
    disconnect();

    await expectWarning(
      'iCloud-Kalender getrennt',
      `1 Eintrag konnte im alten Sperrtermin-Kalender nicht gelöscht werden. Bitte dort bei Bedarf von Hand entfernen. ${ONE_COPY}`,
    );
    expect(toast.warning).toHaveBeenCalledTimes(1);
  });

  async function connectCalendar() {
    render(
      <CalDavSection
        settings={{
          ...mockSettings,
          caldav_connected: 0,
          caldav_username: 'test@icloud.com',
          caldav_password_state: 'set',
        }}
        onRefresh={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: /Verbindung testen/i }));
    fireEvent.click(await screen.findByRole('button', { name: /Bandkalender verbinden/i }));
  }

  it.each([
    [null, ONE_COPY],
    ['Initialer Sync fehlgeschlagen', `${ONE_COPY} Initialer Sync fehlgeschlagen`],
  ])(
    'names the remaining event copies after switching the event calendar (syncWarning %s)',
    async (syncWarning, description) => {
      mockSelectCaldavCalendar.mockResolvedValue({ syncWarning, remainingEventCopies: 1 });
      await connectCalendar();

      await expectWarning('Bandkalender "Bandkalender" ausgewählt', description);
      expect(toast.success).not.toHaveBeenCalled();
    },
  );

  async function saveUsername() {
    render(
      <CalDavSection
        settings={{ ...mockSettings, caldav_connected: 0, caldav_username: 'alt@icloud.com' }}
        onRefresh={vi.fn()}
      />,
    );
    const input = screen.getByLabelText('Benutzername (Apple-ID E-Mail)');
    fireEvent.change(input, { target: { value: 'neu@icloud.com' } });
    fireEvent.blur(input);
    // Gespeichert ist, wenn der Context den neuen Wert bekommen hat.
    await waitFor(() => {
      expect(mockApplyLocalSettingsPatch).toHaveBeenCalled();
    });
  }

  it('warns about the account change when saving the username leaves copies behind', async () => {
    mockUpdateSetting.mockResolvedValue(2);
    await saveUsername();

    expect(toast.warning).toHaveBeenCalledWith('iCloud-Konto gewechselt', {
      description: twoCopies,
      duration: Infinity,
    });
  });

  it.each([null, 0])('stays quiet when saving answers %s', async (answer) => {
    mockUpdateSetting.mockResolvedValue(answer);
    await saveUsername();

    expect(toast.warning).not.toHaveBeenCalled();
  });

  it('warns about the account change after the connection test and still lists calendars', async () => {
    mockTestCaldavConnection.mockResolvedValue({
      calendars: [testCalendar],
      remainingEventCopies: 2,
    });
    render(
      <CalDavSection
        settings={{
          ...mockSettings,
          caldav_connected: 0,
          caldav_username: 'test@icloud.com',
          caldav_password_state: 'set',
        }}
        onRefresh={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: /Verbindung testen/i }));

    await expectWarning('iCloud-Konto gewechselt', twoCopies);
    expect(
      await screen.findByRole('button', { name: /Bandkalender verbinden/i }),
    ).toBeInTheDocument();
  });

  it.each(['Kalender wechseln', 'Kalender auswählen'])(
    'warns about the account change when "%s" loads the calendars',
    async (button) => {
      mockTestCaldavConnection.mockResolvedValue({
        calendars: [testCalendar],
        remainingEventCopies: 2,
      });
      render(
        <CalDavSection
          settings={{
            ...mockSettings,
            caldav_connected: 1,
            caldav_calendar_name: 'Bandkalender',
            caldav_blocker_calendar_name: '',
            caldav_password_state: 'set',
          }}
          onRefresh={vi.fn()}
        />,
      );
      fireEvent.click(screen.getByRole('button', { name: button }));

      await expectWarning('iCloud-Konto gewechselt', twoCopies);
      expect(await screen.findByRole('radio', { name: /Bandkalender/i })).toBeInTheDocument();
    },
  );

  it('warns in the singular when one entry remains after switching the blocker calendar', async () => {
    mockSelectCaldavBlockerCalendar.mockResolvedValue({ removed: 0, remaining: 1 });
    openBlockerPicker();

    fireEvent.click(await screen.findByRole('radio', { name: /Bandkalender/i }));
    fireEvent.click(screen.getByRole('button', { name: /Sperrtermin-Kalender verbinden/i }));

    await waitFor(() => {
      expect(toast.warning).toHaveBeenCalledWith(
        expect.stringContaining('verbunden'),
        expect.objectContaining({
          description: expect.stringMatching(/^1 Eintrag konnte .*von Hand entfernen\.$/) as string,
          duration: Infinity,
        }),
      );
    });
    expect(toast.success).not.toHaveBeenCalled();
  });

  it('shows the success toast when nothing remained after switching the blocker calendar', async () => {
    mockSelectCaldavBlockerCalendar.mockResolvedValue({ removed: 4, remaining: 0 });
    openBlockerPicker();

    fireEvent.click(await screen.findByRole('radio', { name: /Bandkalender/i }));
    fireEvent.click(screen.getByRole('button', { name: /Sperrtermin-Kalender verbinden/i }));

    await waitFor(() => {
      expect(toast.success).toHaveBeenCalledWith('Sperrtermin-Kalender "Bandkalender" verbunden', {
        duration: 5000,
      });
    });
    expect(toast.warning).not.toHaveBeenCalled();
  });

  // D-02: die Ablehnung waehrend eines Syncs erreicht den Nutzer im Wortlaut.
  it('passes the backend sync-running message through when loading the calendar list', async () => {
    const message =
      'Es läuft gerade ein Sync — bitte warten oder abbrechen und dann erneut versuchen';
    mockTestCaldavConnection.mockRejectedValue(message);
    openBlockerPicker();

    await waitFor(() => {
      expect(toast.error).toHaveBeenCalledWith(message, { duration: Infinity });
    });
  });

  // Eine Liste des alten Kontos darf sich nicht mit neuen Zugangsdaten verbinden lassen.
  it.each([
    ['https://caldav.icloud.com', 'https://caldav.example.com'],
    ['name@icloud.com', 'anderes-konto@example.com'],
  ])(
    'drops the loaded calendar list when a login field changes (%s)',
    async (placeholder, value) => {
      render(
        <CalDavSection
          settings={{
            ...mockSettings,
            caldav_connected: 0,
            caldav_username: 'test@icloud.com',
            caldav_password_state: 'set',
          }}
          onRefresh={vi.fn()}
        />,
      );
      fireEvent.click(screen.getByRole('button', { name: /Verbindung testen/i }));
      await screen.findByRole('button', { name: /Bandkalender verbinden/i });

      fireEvent.change(screen.getByPlaceholderText(placeholder), { target: { value } });

      expect(screen.queryByRole('button', { name: /Bandkalender verbinden/i })).toBeNull();
    },
  );

  // Der Test speichert die Zugangsdaten, mit denen er gestartet wurde: bis er fertig
  // ist, darf niemand sie ändern (auch nicht, während das Passwort geholt wird).
  it('locks the login fields from the click until the connection test has finished', async () => {
    let finishReveal!: (secret: string) => void;
    let finishTest!: (result: ConnectionTestResult) => void;
    mockRevealPassword.mockReturnValue(new Promise((resolve) => (finishReveal = resolve)));
    mockTestCaldavConnection.mockReturnValue(new Promise((resolve) => (finishTest = resolve)));
    render(
      <CalDavSection
        settings={{
          ...mockSettings,
          caldav_connected: 0,
          caldav_username: 'test@icloud.com',
          caldav_password_state: 'set',
        }}
        onRefresh={vi.fn()}
      />,
    );
    const fields = () => [
      screen.getByLabelText('CalDAV-URL'),
      screen.getByLabelText('Benutzername (Apple-ID E-Mail)'),
      screen.getByLabelText('App-Passwort'),
    ];
    fields().forEach((field) => expect(field).not.toHaveAttribute('readonly'));

    fireEvent.click(screen.getByRole('button', { name: /Verbindung testen/i }));
    fields().forEach((field) => expect(field).toHaveAttribute('readonly'));

    finishReveal('app-specific-password');
    await waitFor(() => expect(mockTestCaldavConnection).toHaveBeenCalled());
    fields().forEach((field) => expect(field).toHaveAttribute('readonly'));

    finishTest({ calendars: [testCalendar], remainingEventCopies: 0 });
    await screen.findByRole('button', { name: /Bandkalender verbinden/i });
    fields().forEach((field) => expect(field).not.toHaveAttribute('readonly'));
  });

  it('unlocks the login fields when the stored password cannot be fetched', async () => {
    mockRevealPassword.mockRejectedValue('kaputt');
    render(
      <CalDavSection
        settings={{
          ...mockSettings,
          caldav_connected: 0,
          caldav_username: 'test@icloud.com',
          caldav_password_state: 'set',
        }}
        onRefresh={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: /Verbindung testen/i }));

    await waitFor(() =>
      expect(screen.getByRole('button', { name: /Verbindung testen/i })).toBeEnabled(),
    );
    expect(screen.getByLabelText('CalDAV-URL')).not.toHaveAttribute('readonly');
    expect(mockTestCaldavConnection).not.toHaveBeenCalled();
  });

  describe('while connected', () => {
    function renderConnected() {
      render(
        <CalDavSection
          settings={{
            ...mockSettings,
            caldav_connected: 1,
            caldav_calendar_name: 'Bandkalender',
            caldav_username: 'test@icloud.com',
            caldav_password_state: 'set',
          }}
          onRefresh={vi.fn()}
        />,
      );
    }
    const disconnectButton = () => screen.getByRole('button', { name: 'Verbindung trennen' });

    it.each([/Kalender wechseln/i, /Kalender auswählen/i])(
      'does not allow disconnecting while calendars are loading (%s)',
      async (name) => {
        let finishTest!: (result: ConnectionTestResult) => void;
        mockTestCaldavConnection.mockReturnValue(new Promise((resolve) => (finishTest = resolve)));
        renderConnected();
        expect(disconnectButton()).toBeEnabled();

        fireEvent.click(screen.getAllByRole('button', { name })[0]);
        expect(disconnectButton()).toBeDisabled();

        await waitFor(() => expect(mockTestCaldavConnection).toHaveBeenCalled());
        finishTest({ calendars: [testCalendar], remainingEventCopies: 0 });
        await waitFor(() => expect(disconnectButton()).toBeEnabled());
      },
    );

    // Das Trennen löscht die Sperrtermine einzeln in iCloud und kann dauern.
    it('keeps the dialog open while disconnecting and closes it on success', async () => {
      let finish!: (result: { remaining: number }) => void;
      mockDisconnectCaldav.mockReturnValue(new Promise((resolve) => (finish = resolve)));
      renderConnected();
      fireEvent.click(disconnectButton());
      fireEvent.click(screen.getByRole('button', { name: 'Trennen' }));

      expect(await screen.findByRole('button', { name: 'Wird getrennt...' })).toBeDisabled();
      fireEvent.keyDown(screen.getByRole('alertdialog'), { key: 'Escape' });
      expect(screen.getByRole('alertdialog')).toBeInTheDocument();

      finish({ remaining: 0 });
      await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull());
    });

    it('keeps the dialog open for another try when disconnecting fails', async () => {
      mockDisconnectCaldav.mockRejectedValue('Datenbank gesperrt');
      renderConnected();
      fireEvent.click(disconnectButton());
      fireEvent.click(screen.getByRole('button', { name: 'Trennen' }));

      await waitFor(() =>
        expect(toast.error).toHaveBeenCalledWith('Datenbank gesperrt', { duration: Infinity }),
      );
      expect(screen.getByRole('button', { name: 'Trennen' })).toBeEnabled();
    });
  });
});

// D-25 (Plan 11-17): Der Nutzer sieht den Server, bevor BandCal Passwörter sendet.
describe('CalDavSection: Server bestätigen', () => {
  const ENTERED = 'https://dav.fremd.example';
  const HOME = 'https://p7.dav.fremd.example';
  const FULL_URL = 'https://user:geheim@dav.fremd.example/tok123/';

  const connected: Settings = {
    ...mockSettings,
    caldav_connected: 1,
    caldav_url: FULL_URL,
    caldav_username: 'test@fremd.example',
    caldav_password_state: 'set',
    caldav_calendar_name: 'Band',
    caldav_server: {
      state: 'unconfirmed',
      entered: ENTERED,
      home: HOME,
      entered_confirmed: false,
      session_only: false,
    },
  };

  const form: Settings = {
    ...connected,
    caldav_connected: 0,
    caldav_calendar_name: '',
    caldav_server: { ...connected.caldav_server, state: 'unset' },
  };

  const box = () => screen.queryByRole('group', { name: 'Server noch nicht bestätigt' });
  const confirmButton = () => screen.queryByRole('button', { name: 'Server bestätigen' });
  const urlField = () => screen.getByLabelText('CalDAV-URL');
  const testButton = () => screen.getByRole('button', { name: /Verbindung testen/ });

  function typeUrl(value: string) {
    act(() => urlField().focus());
    fireEvent.change(urlField(), { target: { value } });
  }

  async function clickTest() {
    fireEvent.click(testButton());
    await waitFor(() => expect(mockTestCaldavConnection).toHaveBeenCalled());
    await screen.findByRole('button', { name: /Bandkalender verbinden/ });
  }

  beforeEach(() => {
    vi.clearAllMocks();
    resetUntrustedHosts();
    mockRevealPassword.mockResolvedValue('app-specific-password');
    mockTestCaldavConnection.mockResolvedValue({
      calendars: [testCalendar],
      remainingEventCopies: 0,
    });
    mockConfirmCaldavServer.mockResolvedValue(undefined);
    mockUpdateSetting.mockResolvedValue(undefined);
  });

  it('nennt beide Origins und bestätigt genau die angezeigten Werte', async () => {
    const onRefresh = vi.fn();
    render(<CalDavSection settings={connected} onRefresh={onRefresh} />);

    expect(box()).toHaveTextContent(ENTERED);
    expect(box()).toHaveTextContent(HOME);
    expect(box()?.textContent).not.toMatch(/geheim|tok123/);

    fireEvent.click(confirmButton()!);
    await waitFor(() => expect(mockConfirmCaldavServer).toHaveBeenCalledWith(ENTERED, HOME));
    await waitFor(() => expect(onRefresh).toHaveBeenCalled());
    expect(mockRefreshSettings).toHaveBeenCalled();
  });

  it('nennt gleiche Origins nur einmal und bietet Trennen als Ausweg', () => {
    render(
      <CalDavSection
        settings={{ ...connected, caldav_server: { ...connected.caldav_server, home: ENTERED } }}
        onRefresh={vi.fn()}
      />,
    );

    expect(within(box()!).getAllByText(ENTERED)).toHaveLength(1);
    fireEvent.click(within(box()!).getByRole('button', { name: 'Verbindung trennen' }));
    expect(screen.getByRole('alertdialog')).toBeInTheDocument();
  });

  it('zeigt nach gescheitertem Bestätigen die Meldung, lädt neu und behält den Hinweis', async () => {
    mockConfirmCaldavServer.mockRejectedValue('Die Server-Einstellungen haben sich geändert.');
    const onRefresh = vi.fn();
    render(<CalDavSection settings={connected} onRefresh={onRefresh} />);

    fireEvent.click(confirmButton()!);
    await waitFor(() =>
      expect(toast.error).toHaveBeenCalledWith('Die Server-Einstellungen haben sich geändert.', {
        duration: Infinity,
      }),
    );
    expect(onRefresh).toHaveBeenCalled();
    expect(mockRefreshSettings).toHaveBeenCalled();
    expect(box()).toBeInTheDocument();
  });

  it.each(['home', 'entered'] as const)('ohne %s gibt es nur Trennen', (missing) => {
    render(
      <CalDavSection
        settings={{
          ...connected,
          caldav_server: { ...connected.caldav_server, [missing]: null },
        }}
        onRefresh={vi.fn()}
      />,
    );

    expect(box()).toBeInTheDocument();
    expect(confirmButton()).not.toBeInTheDocument();
    expect(within(box()!).getByRole('button', { name: 'Verbindung trennen' })).toBeInTheDocument();
  });

  it('weist darauf hin, wenn die Bestätigung nur bis zum Beenden gilt', () => {
    render(
      <CalDavSection
        settings={{
          ...connected,
          caldav_server: { ...connected.caldav_server, state: 'confirmed', session_only: true },
        }}
        onRefresh={vi.fn()}
      />,
    );

    expect(box()).not.toBeInTheDocument();
    expect(screen.getByText(/nur bis zum Beenden von BandCal/)).toBeInTheDocument();
  });

  it.each(['confirmed', 'unconfirmed'] as const)(
    'nennt den Server direkt über dem Passwortfeld (%s), Passwort bestätigt nichts',
    async (state) => {
      render(
        <CalDavSection
          settings={{
            ...connected,
            caldav_password_state: 'unreadable',
            caldav_server: { ...connected.caldav_server, state },
          }}
          onRefresh={vi.fn()}
        />,
      );

      const target = screen.getByTestId('caldav-password-target');
      expect(target).toHaveTextContent(ENTERED);
      expect(target).toHaveTextContent(HOME);
      const password = screen.getByLabelText('App-Passwort');
      expect(target.compareDocumentPosition(password)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);

      act(() => password.focus());
      fireEvent.change(password, { target: { value: 'neu' } });
      fireEvent.blur(password);
      await waitFor(() => expect(mockUpdateSetting).toHaveBeenCalledWith('caldav_password', 'neu'));
      expect(mockConfirmCaldavServer).not.toHaveBeenCalled();
    },
  );

  it.each(['Kalender wechseln', 'Kalender auswählen'])(
    '„%s“ sendet nie ein Bestätigungs-Kennzeichen',
    async (name) => {
      render(<CalDavSection settings={connected} onRefresh={vi.fn()} />);

      fireEvent.click(screen.getByRole('button', { name }));
      await waitFor(() => expect(mockTestCaldavConnection).toHaveBeenCalled());
      expect(mockTestCaldavConnection.mock.calls[0]).toEqual([
        FULL_URL,
        'test@fremd.example',
        'app-specific-password',
      ]);
    },
  );

  // Beide Ladewege bestätigen im Backend auch einen neu gefundenen Home-Host.
  it.each(['Kalender wechseln', 'Kalender auswählen'])(
    '„%s“ frischt danach beide Stände auf',
    async (name) => {
      const onRefresh = vi.fn();
      render(<CalDavSection settings={connected} onRefresh={onRefresh} />);

      fireEvent.click(screen.getByRole('button', { name }));
      await waitFor(() => expect(onRefresh).toHaveBeenCalled());
      expect(mockRefreshSettings).toHaveBeenCalled();
    },
  );

  it('gespeicherte Adresse frischt beide Stände auf, bloßes Verlassen speichert nicht', async () => {
    const onRefresh = vi.fn();
    render(<CalDavSection settings={form} onRefresh={onRefresh} />);

    act(() => urlField().focus());
    act(() => urlField().blur());
    await act(() => Promise.resolve());
    expect(mockUpdateSetting).not.toHaveBeenCalled();

    typeUrl('https://eigen.example/');
    act(() => urlField().blur());
    await waitFor(() => expect(onRefresh).toHaveBeenCalled());
    expect(mockRefreshSettings).toHaveBeenCalled();
  });

  const labelled = () =>
    screen.queryByRole('button', { name: 'Server bestätigen und Verbindung testen' });
  const withUrl = (caldav_url: string): Settings => ({ ...form, caldav_url });

  function save() {
    act(() => urlField().blur());
  }

  function expectUnseenBlocked(origin = ENTERED) {
    expect(box()).toHaveTextContent(origin);
    expect(labelled()).toBeInTheDocument();
  }

  it.each([
    ['Zeichen tippen und löschen', FULL_URL, [`${FULL_URL}x`, FULL_URL]],
    ['nur „/“ anhängen', ENTERED, [`${ENTERED}/`]],
    ['Pfad anhängen', FULL_URL, [`${FULL_URL}mehr/`]],
    [
      'iCloud als Benutzerangabe',
      'https://caldav.icloud.com@dav.fremd.example/',
      ['https://caldav.icloud.com@dav.fremd.example/pfad'],
    ],
    ['anderer Port', FULL_URL, ['https://dav.fremd.example:8443/']],
    ['Punkt und Großschreibung', FULL_URL, ['https://DAV.Fremd.example./']],
  ])('die geladene Adresse wird durch %s nicht zur eigenen', (_name, loaded, typed) => {
    render(<CalDavSection settings={withUrl(loaded)} onRefresh={vi.fn()} />);
    for (const value of typed) typeUrl(value);
    expect(box()).toHaveTextContent(/dav\.fremd\.example/i);
    expect(labelled()).toBeInTheDocument();
  });

  it('andere Adresse tippen ist frei, zurück zur geladenen bringt den Kasten wieder', () => {
    render(<CalDavSection settings={form} onRefresh={vi.fn()} />);
    typeUrl('https://eigen.example/');
    expect(box()).not.toBeInTheDocument();
    expect(labelled()).not.toBeInTheDocument();
    typeUrl(`${ENTERED}/`);
    expectUnseenBlocked();
  });

  it('Speichern dazwischen wäscht die geladene Adresse nicht', async () => {
    const view = render(<CalDavSection settings={form} onRefresh={vi.fn()} />);
    typeUrl('https://dav.fremd.exampl/');
    save();
    await waitFor(() => expect(mockUpdateSetting).toHaveBeenCalled());
    view.rerender(
      <CalDavSection settings={withUrl('https://dav.fremd.exampl/')} onRefresh={vi.fn()} />,
    );
    typeUrl(`${ENTERED}/`);
    expectUnseenBlocked();
  });

  it('ein Reiterwechsel dazwischen wäscht die geladene Adresse nicht', () => {
    const first = render(<CalDavSection settings={form} onRefresh={vi.fn()} />);
    first.unmount();
    render(<CalDavSection settings={withUrl('https://dav.fremd.exampl/')} onRefresh={vi.fn()} />);
    typeUrl(`${ENTERED}/`);
    expectUnseenBlocked();
  });

  it('bringt ein Nachladen eine andere Adresse, bleibt die Eingabe und die alte gesperrt', () => {
    const view = render(<CalDavSection settings={form} onRefresh={vi.fn()} />);
    typeUrl(`${ENTERED}/pfad`);
    view.rerender(
      <CalDavSection settings={withUrl('https://anders.example/')} onRefresh={vi.fn()} />,
    );
    expect(urlField()).toHaveValue(`${ENTERED}/pfad`);
    expectUnseenBlocked();

    typeUrl('https://anders.example/x');
    expectUnseenBlocked('https://anders.example');
  });

  // „Verbindung testen“ speichert die Adresse, der Kontext kennt sie erst nach dem Nachladen.
  it('ein Patch eines anderen Feldes holt die alte Adresse nicht zurück', async () => {
    const view = render(<CalDavSection settings={form} onRefresh={vi.fn()} />);
    typeUrl('https://neu.example/');
    await clickTest();

    view.rerender(
      <CalDavSection settings={{ ...form, band_name: 'Andere' }} onRefresh={vi.fn()} />,
    );
    expect(urlField()).toHaveValue('https://neu.example/');
  });

  it.each(['dav.eigen.example', 'http://eigen.example/', 'kein server'])(
    'nicht lesbare oder unverschlüsselte Eingabe „%s“ übergibt nie true',
    async (value) => {
      render(<CalDavSection settings={form} onRefresh={vi.fn()} />);
      typeUrl(value);
      await clickTest();
      expect(mockTestCaldavConnection.mock.calls[0][3]).toBe(false);
    },
  );

  it.each([
    ['Verbindung testen', { ...form, caldav_url: '' }],
    ['Kalender wechseln', connected],
    ['Kalender auswählen', connected],
  ])('gescheitertes „%s“ lädt die Einstellungen neu', async (name, settings) => {
    mockTestCaldavConnection.mockRejectedValue('nicht bestätigt');
    const onRefresh = vi.fn();
    render(<CalDavSection settings={settings} onRefresh={onRefresh} />);
    fireEvent.click(screen.getByRole('button', { name }));
    await waitFor(() => expect(onRefresh).toHaveBeenCalled());
    expect(mockRefreshSettings).toHaveBeenCalled();
  });

  // Aus einer nicht lesbaren Adresse lässt sich kein Host merken: Dann braucht jede
  // Adresse außer der von Apple die sichtbare Bestätigung.
  describe('nach einer nicht lesbar geladenen Adresse', () => {
    const broken = (caldav_url: string): Settings => ({
      ...withUrl(caldav_url),
      caldav_server: { ...form.caldav_server, entered: null, home: null },
    });
    const mount = (settings: Settings) =>
      render(<CalDavSection settings={settings} onRefresh={vi.fn()} />);

    it.each([
      ['fremd.example/dav', 'https://fremd.example/dav', 'https://fremd.example'],
      ['htps://FREMD.example/dav', 'https://fremd.example/dav', 'https://fremd.example'],
      ['https://fremd.example:99999/', 'https://fremd.example:9999/', 'https://fremd.example:9999'],
    ])('„%s“ zu reparieren braucht die Bestätigung', (loaded, repaired, origin) => {
      mount(broken(loaded));
      typeUrl(repaired);
      expectUnseenBlocked(origin);
    });

    it.each(['', 'https://anders.example/'])(
      'das gilt auch nach einem Reiterwechsel (danach geladen: „%s“)',
      (later) => {
        mount(broken('fremd.example/dav')).unmount();
        mount(withUrl(later));
        typeUrl('https://fremd.example/dav');
        expectUnseenBlocked('https://fremd.example');
      },
    );

    it('die Apple-Adresse braucht keinen Zusatzklick', async () => {
      mount(broken('fremd.example/dav'));
      typeUrl('https://caldav.icloud.com');
      expect(box()).not.toBeInTheDocument();
      await clickTest();
      expect(mockTestCaldavConnection.mock.calls[0][3]).toBe(true);
    });

    it('eine leere Adresse sperrt nichts', async () => {
      mount(broken(''));
      typeUrl('https://eigen.example/');
      expect(box()).not.toBeInTheDocument();
      await clickTest();
      expect(mockTestCaldavConnection.mock.calls[0][3]).toBe(true);
    });

    it('eine selbst getippte, gespeicherte kaputte Adresse sperrt nichts', async () => {
      const first = mount(broken(''));
      typeUrl('https://eigen .example');
      save();
      await waitFor(() => expect(mockUpdateSetting).toHaveBeenCalled());
      first.rerender(
        <CalDavSection settings={broken('https://eigen .example')} onRefresh={vi.fn()} />,
      );
      first.unmount();
      mount(broken('https://eigen .example'));
      typeUrl('https://eigen.example/');
      expect(box()).not.toBeInTheDocument();
      expect(labelled()).not.toBeInTheDocument();
    });

    it('die sichtbare Bestätigung macht den Host frei, andere nicht', async () => {
      const view = mount(broken('fremd.example/dav'));
      typeUrl('https://fremd.example/dav');
      fireEvent.click(labelled()!);
      await screen.findByRole('button', { name: /Bandkalender verbinden/ });
      expect(mockTestCaldavConnection.mock.calls[0][3]).toBe(true);

      view.unmount();
      mount(withUrl(''));
      typeUrl('https://fremd.example/anderer/pfad');
      expect(box()).not.toBeInTheDocument();
      expect(labelled()).not.toBeInTheDocument();
      typeUrl('https://dritter.example/');
      expectUnseenBlocked('https://dritter.example');
    });
  });

  it('Standardadresse: Test übergibt true, ohne Hinweis', async () => {
    render(<CalDavSection settings={{ ...form, caldav_url: '' }} onRefresh={vi.fn()} />);

    expect(box()).not.toBeInTheDocument();
    await clickTest();
    expect(mockTestCaldavConnection.mock.calls[0][3]).toBe(true);
    expect(mockRefreshSettings).toHaveBeenCalled();
  });

  it('selbst getippte Adresse: Test übergibt true, ohne Hinweis', async () => {
    render(<CalDavSection settings={form} onRefresh={vi.fn()} />);

    typeUrl('https://eigen.example/dav/');
    expect(box()).not.toBeInTheDocument();
    await clickTest();
    expect(mockTestCaldavConnection.mock.calls[0]).toEqual([
      'https://eigen.example/dav/',
      'test@fremd.example',
      'app-specific-password',
      true,
    ]);
  });

  it('vorausgefüllte fremde Adresse: erst der sichtbar beschriftete Knopf bestätigt', async () => {
    render(<CalDavSection settings={form} onRefresh={vi.fn()} />);

    expect(box()).toHaveTextContent(ENTERED);
    expect(box()?.textContent).not.toMatch(/geheim|tok123/);
    expect(mockRevealPassword).not.toHaveBeenCalled();
    fireEvent.click(
      screen.getByRole('button', { name: 'Server bestätigen und Verbindung testen' }),
    );
    await waitFor(() => expect(mockTestCaldavConnection).toHaveBeenCalled());
    expect(mockTestCaldavConnection.mock.calls[0][3]).toBe(true);
  });

  it('bestätigte vorausgefüllte Adresse: kein Hinweis, kein Kennzeichen true', async () => {
    render(
      <CalDavSection
        settings={{
          ...form,
          caldav_server: { ...form.caldav_server, entered_confirmed: true },
        }}
        onRefresh={vi.fn()}
      />,
    );

    expect(box()).not.toBeInTheDocument();
    await clickTest();
    expect(mockTestCaldavConnection.mock.calls[0][3]).toBe(false);
  });

  it('nicht lesbare Adresse aus der Datenbank wird nie bestätigt', async () => {
    render(
      <CalDavSection
        settings={{
          ...form,
          caldav_url: 'kein server',
          caldav_server: { ...form.caldav_server, entered: null, home: null },
        }}
        onRefresh={vi.fn()}
      />,
    );

    expect(screen.getByText(/Bitte trage die Adresse neu ein/)).toBeInTheDocument();
    await clickTest();
    expect(mockTestCaldavConnection.mock.calls[0][3]).toBe(false);
  });

  it('getippte Adresse bleibt nach Speichern und Nachladen ohne Rückfrage, eine ersetzte nicht', async () => {
    const view = render(<CalDavSection settings={{ ...form }} onRefresh={vi.fn()} />);

    typeUrl('https://eigen.example/');
    fireEvent.blur(urlField());
    act(() => urlField().blur());
    await waitFor(() =>
      expect(mockUpdateSetting).toHaveBeenCalledWith('caldav_url', 'https://eigen.example/'),
    );

    view.rerender(
      <CalDavSection
        settings={{ ...form, caldav_url: 'https://eigen.example/' }}
        onRefresh={vi.fn()}
      />,
    );
    expect(urlField()).toHaveValue('https://eigen.example/');
    expect(box()).not.toBeInTheDocument();

    // Wieder die Werte von vorher: die Einzelwerte sind alt, der Stand ist neu.
    view.rerender(<CalDavSection settings={{ ...form }} onRefresh={vi.fn()} />);
    expect(urlField()).toHaveValue(FULL_URL);
    expect(box()).toHaveTextContent(ENTERED);
  });

  it('ein Nachladen ersetzt eine ungespeicherte Eingabe nicht', async () => {
    mockUpdateSetting.mockRejectedValue('Speichern abgelehnt');
    const view = render(<CalDavSection settings={{ ...form }} onRefresh={vi.fn()} />);

    typeUrl('https://eigen.example/');
    act(() => urlField().blur());
    await screen.findByText('Speichern abgelehnt');

    view.rerender(
      <CalDavSection
        settings={{ ...form, caldav_url: 'https://anders.example/' }}
        onRefresh={vi.fn()}
      />,
    );
    expect(urlField()).toHaveValue('https://eigen.example/');
    await clickTest();
    expect(mockTestCaldavConnection.mock.calls[0][0]).toBe('https://eigen.example/');
    expect(mockTestCaldavConnection.mock.calls[0][3]).toBe(true);
  });
});
