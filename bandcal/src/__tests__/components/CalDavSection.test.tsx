import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import { toast } from 'sonner';
import { CalDavSection } from '@/components/settings/CalDavSection';
import { mockSettings } from '@/__tests__/fixtures/fixtures';
import type { CalendarInfo } from '@/lib/api';

// AUD-017: CalDavSection must patch the global SettingsContext directly after
// a successful connect/disconnect so Header.tsx's autoSendEnabled-Memo does
// not stay stale on caldav_connected until the app is restarted.

const mockSelectCaldavCalendar = vi.fn();
const mockDisconnectCaldav = vi.fn();
const mockSelectCaldavBlockerCalendar = vi.fn();
const mockTestCaldavConnection = vi.fn();
const mockRevealPassword = vi.fn();
const mockApplyLocalSettingsPatch = vi.fn();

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
    },
  };
});

vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({ applyLocalSettingsPatch: mockApplyLocalSettingsPatch }),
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
    mockTestCaldavConnection.mockResolvedValue([testCalendar]);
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
    let finishTest!: (calendars: CalendarInfo[]) => void;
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

    finishTest([testCalendar]);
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
        let finishTest!: (calendars: CalendarInfo[]) => void;
        mockTestCaldavConnection.mockReturnValue(new Promise((resolve) => (finishTest = resolve)));
        renderConnected();
        expect(disconnectButton()).toBeEnabled();

        fireEvent.click(screen.getAllByRole('button', { name })[0]);
        expect(disconnectButton()).toBeDisabled();

        await waitFor(() => expect(mockTestCaldavConnection).toHaveBeenCalled());
        finishTest([testCalendar]);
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
