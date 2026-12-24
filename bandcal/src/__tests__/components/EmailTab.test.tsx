import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor, within, act } from '@testing-library/react';
import { EmailTab } from '@/components/settings/EmailTab';
import { resetUntrustedHosts } from '@/lib/untrustedHosts';
import { mockSettings } from '@/__tests__/fixtures/fixtures';
import type { Settings } from '@/lib/api';

// AUD-017: EmailTab must patch the global SettingsContext directly after a
// successful api.updateSetting call so Header.tsx's autoSendEnabled-Memo does
// not stay stale until the app is restarted.

const mockUpdateSetting = vi.fn();
const mockSendTestEmail = vi.fn();
const mockApplyLocalSettingsPatch = vi.fn();
const mockRefreshSettings = vi.fn();
const mockSaveSmtpServer = vi.fn();
const mockConfirmSmtpServer = vi.fn();

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      updateSetting: (...args: unknown[]) => mockUpdateSetting(...args) as Promise<unknown>,
      sendTestEmail: (...args: unknown[]) => mockSendTestEmail(...args) as Promise<unknown>,
      saveSmtpServer: (...args: unknown[]) => mockSaveSmtpServer(...args) as Promise<unknown>,
      confirmSmtpServer: (...args: unknown[]) => mockConfirmSmtpServer(...args) as Promise<unknown>,
    },
  };
});

vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({
    applyLocalSettingsPatch: mockApplyLocalSettingsPatch,
    refreshSettings: mockRefreshSettings,
  }),
}));

// Radix-Select ist in jsdom nicht stabil bedienbar: native Elemente stattdessen.
// Reihenfolge im DOM: [0] Anbieter-Preset, [1] Verschlüsselung.
vi.mock('@/components/ui/select', async () => {
  const React = await import('react');
  return {
    Select: ({
      value,
      onValueChange,
      children,
    }: {
      value: string;
      onValueChange: (v: string) => void;
      children: React.ReactNode;
    }) =>
      React.createElement(
        'select',
        {
          value,
          onChange: (e: React.ChangeEvent<HTMLSelectElement>) => onValueChange(e.target.value),
        },
        children,
      ),
    SelectContent: ({ children }: { children: React.ReactNode }) =>
      React.createElement(React.Fragment, null, children),
    SelectItem: ({ value, children }: { value: string; children: React.ReactNode }) =>
      React.createElement('option', { value }, children),
    SelectTrigger: () => null,
    SelectValue: () => null,
  };
});

vi.mock('@/lib/errors', () => ({
  showApiError: vi.fn(),
}));

describe('EmailTab', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockUpdateSetting.mockResolvedValue(undefined);
  });

  it('patches the global SettingsContext with auto_send_mail_on_sync: 1 after enabling auto-send', async () => {
    const refresh = vi.fn();
    render(
      <EmailTab settings={{ ...mockSettings, auto_send_mail_on_sync: 0 }} refresh={refresh} />,
    );

    const checkbox = screen.getByRole('checkbox', {
      name: /E-Mails bei Synchronisierung automatisch versenden/i,
    });
    fireEvent.click(checkbox);

    await waitFor(() => {
      expect(mockUpdateSetting).toHaveBeenCalledWith('auto_send_mail_on_sync', '1');
    });
    expect(mockApplyLocalSettingsPatch).toHaveBeenCalledWith({ auto_send_mail_on_sync: 1 });
  });

  it('patches the global SettingsContext with auto_send_mail_on_sync: 0 after disabling auto-send', async () => {
    const refresh = vi.fn();
    render(
      <EmailTab settings={{ ...mockSettings, auto_send_mail_on_sync: 1 }} refresh={refresh} />,
    );

    const checkbox = screen.getByRole('checkbox', {
      name: /E-Mails bei Synchronisierung automatisch versenden/i,
    });
    fireEvent.click(checkbox);

    await waitFor(() => {
      expect(mockUpdateSetting).toHaveBeenCalledWith('auto_send_mail_on_sync', '0');
    });
    expect(mockApplyLocalSettingsPatch).toHaveBeenCalledWith({ auto_send_mail_on_sync: 0 });
  });

  it('does not patch the global SettingsContext when the save fails', async () => {
    mockUpdateSetting.mockRejectedValue('Netzwerkfehler');
    const refresh = vi.fn();
    render(
      <EmailTab settings={{ ...mockSettings, auto_send_mail_on_sync: 0 }} refresh={refresh} />,
    );

    const checkbox = screen.getByRole('checkbox', {
      name: /E-Mails bei Synchronisierung automatisch versenden/i,
    });
    fireEvent.click(checkbox);

    await waitFor(() => {
      expect(mockUpdateSetting).toHaveBeenCalledWith('auto_send_mail_on_sync', '1');
    });
    expect(mockApplyLocalSettingsPatch).not.toHaveBeenCalled();
  });

  // UAT G-05-2: jeder erfolgreiche Save in EmailTab spiegelt sich im Context;
  // ein fehlgeschlagener Save patcht seinen Key nicht.
  describe('Context-Patch nach Save (G-05-2)', () => {
    const patchedKeys = () =>
      mockApplyLocalSettingsPatch.mock.calls.flatMap((c) =>
        Object.keys(c[0] as Record<string, unknown>),
      );
    const failOnly = (failingKey: string) =>
      mockUpdateSetting.mockImplementation((key: string) =>
        key === failingKey ? Promise.reject(new Error('Fehler')) : Promise.resolve(undefined),
      );
    it('Testmail patcht smtp_last_test_at (String) und smtp_last_test_ok: 1', async () => {
      mockSendTestEmail.mockResolvedValue('Gesendet');
      render(<EmailTab settings={mockSettings} refresh={vi.fn()} />);
      fireEvent.click(screen.getByRole('button', { name: /Test-E-Mail senden/ }));

      await waitFor(() => expect(mockApplyLocalSettingsPatch).toHaveBeenCalledTimes(2));
      expect(mockApplyLocalSettingsPatch).toHaveBeenCalledWith({
        smtp_last_test_at: expect.any(String) as string,
      });
      expect(mockApplyLocalSettingsPatch).toHaveBeenCalledWith({ smtp_last_test_ok: 1 });
    });

    it('Testmail: abgelehnter smtp_last_test_ok-Save wird nicht gepatcht', async () => {
      mockSendTestEmail.mockResolvedValue('Gesendet');
      failOnly('smtp_last_test_ok');
      render(<EmailTab settings={mockSettings} refresh={vi.fn()} />);
      fireEvent.click(screen.getByRole('button', { name: /Test-E-Mail senden/ }));

      await waitFor(() => expect(mockUpdateSetting).toHaveBeenCalledTimes(2));
      await waitFor(() => expect(mockApplyLocalSettingsPatch).toHaveBeenCalledTimes(1));
      expect(patchedKeys()).toEqual(['smtp_last_test_at']);
    });
  });
});

// D-25 (Plan 11-17): Host, Port und Verschlüsselung werden gemeinsam gespeichert.
describe('EmailTab: Mailserver speichern und bestätigen', () => {
  const HOST = 'smtp.testband.de';
  const selects = () => screen.getAllByRole('combobox');
  const host = () => screen.getByLabelText('SMTP-Host');
  const port = () => screen.getByLabelText('Port');
  const box = () => screen.queryByRole('group', { name: 'Server noch nicht bestätigt' });
  const confirmButton = () => screen.queryByRole('button', { name: 'Server bestätigen' });
  const testButton = () => screen.getByRole('button', { name: /Test-E-Mail senden/ });

  function type(el: HTMLElement, value: string) {
    act(() => el.focus());
    fireEvent.change(el, { target: { value } });
  }
  function leave(el: HTMLElement) {
    act(() => el.blur());
  }
  function edit(el: HTMLElement, value: string) {
    type(el, value);
    leave(el);
  }

  const foreign = (patch: Partial<Settings['smtp_server']> = {}): Settings => ({
    ...mockSettings,
    smtp_host: 'mail.fremd.example',
    smtp_server: {
      state: 'unconfirmed',
      host: 'mail.fremd.example',
      port: 587,
      encryption: 'STARTTLS',
      host_valid: true,
      session_only: false,
      ...patch,
    },
  });

  const tab = (settings: Settings = mockSettings, refresh = vi.fn()) => (
    <EmailTab settings={settings} refresh={refresh} />
  );

  beforeEach(() => {
    vi.clearAllMocks();
    resetUntrustedHosts();
    mockSaveSmtpServer.mockResolvedValue(undefined);
    mockConfirmSmtpServer.mockResolvedValue(undefined);
    mockUpdateSetting.mockResolvedValue(undefined);
  });

  async function calls(n: number) {
    await waitFor(() => expect(mockSaveSmtpServer).toHaveBeenCalledTimes(n));
    await act(() => Promise.resolve());
  }

  it('Host verlassen sendet alle drei Werte als „host“ und frischt beide Stände auf', async () => {
    const refresh = vi.fn();
    render(tab(mockSettings, refresh));
    edit(host(), 'smtp.neu.de');

    await calls(1);
    expect(mockSaveSmtpServer).toHaveBeenCalledWith('smtp.neu.de', '587', 'STARTTLS', 'host');
    expect(mockUpdateSetting).not.toHaveBeenCalled();
    expect(mockRefreshSettings).toHaveBeenCalled();
    expect(refresh).toHaveBeenCalled();
  });

  it('Port und Verschlüsselung senden das passende changed', async () => {
    render(tab());
    edit(port(), '2525');
    await calls(1);
    expect(mockSaveSmtpServer).toHaveBeenLastCalledWith(HOST, '2525', 'STARTTLS', 'port');

    fireEvent.change(selects()[1], { target: { value: 'SSL' } });
    await calls(2);
    expect(mockSaveSmtpServer).toHaveBeenLastCalledWith(HOST, '465', 'SSL', 'encryption');
    expect(mockUpdateSetting).not.toHaveBeenCalled();
  });

  it('Anbieterwahl sendet die Preset-Werte als „preset“, „Benutzerdefiniert“ nichts', async () => {
    render(tab());
    fireEvent.change(selects()[0], { target: { value: 'T-Online' } });
    await calls(1);
    expect(mockSaveSmtpServer).toHaveBeenCalledWith(
      'securesmtp.t-online.de',
      '465',
      'SSL',
      'preset',
    );

    fireEvent.change(selects()[0], { target: { value: 'Benutzerdefiniert' } });
    await act(() => Promise.resolve());
    expect(mockSaveSmtpServer).toHaveBeenCalledTimes(1);
    expect(mockUpdateSetting).not.toHaveBeenCalled();
  });

  it('bloßer Fokuswechsel speichert nichts', async () => {
    render(tab(foreign()));
    act(() => host().focus());
    leave(host());
    act(() => port().focus());
    leave(port());
    await act(() => Promise.resolve());
    expect(mockSaveSmtpServer).not.toHaveBeenCalled();
  });

  it('gescheitert: Text bleibt, nichts gilt als gespeichert, weiter „host“', async () => {
    mockSaveSmtpServer.mockRejectedValue(
      'Ungültiger SMTP-Port: 0 muss zwischen 1 und 65535 liegen',
    );
    render(tab());
    edit(host(), 'smtp.neu.de');

    expect(await screen.findByText(/Ungültiger SMTP-Port/)).toBeInTheDocument();
    expect(host()).toHaveValue('smtp.neu.de');
    expect(mockRefreshSettings).not.toHaveBeenCalled();
    expect(mockApplyLocalSettingsPatch).not.toHaveBeenCalled();

    mockSaveSmtpServer.mockResolvedValue(undefined);
    edit(port(), '2525');
    await calls(2);
    expect(mockSaveSmtpServer).toHaveBeenLastCalledWith('smtp.neu.de', '2525', 'STARTTLS', 'host');

    // Der Port-Save hat den Host mitgenommen: Verlassen des Host-Felds sendet nichts mehr.
    act(() => host().focus());
    leave(host());
    await act(() => Promise.resolve());
    expect(mockSaveSmtpServer).toHaveBeenCalledTimes(2);
  });

  it('zurück auf den alten Host nach mitgenommenem Save wird gesendet', async () => {
    mockSaveSmtpServer.mockRejectedValueOnce('Ungültiger SMTP-Port');
    render(tab());
    edit(host(), 'smtp.neu.de');
    await calls(1);
    edit(port(), '2525');
    await calls(2);

    // Gespeichert ist jetzt der neue Host; der alte muss wieder rausgehen.
    edit(host(), HOST);
    await calls(3);
    expect(mockSaveSmtpServer).toHaveBeenLastCalledWith(HOST, '2525', 'STARTTLS', 'host');
  });

  it('gescheiterte Anbieterwahl lässt sich wiederholen und bleibt „preset“', async () => {
    mockSaveSmtpServer.mockRejectedValueOnce('Datenbank gesperrt');
    render(tab());
    fireEvent.change(selects()[0], { target: { value: 'T-Online' } });
    await calls(1);
    expect(selects()[0]).toHaveValue('Benutzerdefiniert');
    expect(mockRefreshSettings).not.toHaveBeenCalled();

    fireEvent.change(selects()[0], { target: { value: 'T-Online' } });
    await calls(2);
    expect(mockSaveSmtpServer.mock.calls[1][3]).toBe('preset');
  });

  it('nach gescheiterter Anbieterwahl und geändertem Port gilt „host“', async () => {
    mockSaveSmtpServer.mockRejectedValueOnce('Datenbank gesperrt');
    render(tab());
    fireEvent.change(selects()[0], { target: { value: 'T-Online' } });
    await calls(1);

    edit(port(), '2525');
    await calls(2);
    expect(mockSaveSmtpServer).toHaveBeenLastCalledWith(
      'securesmtp.t-online.de',
      '2525',
      'SSL',
      'host',
    );
  });

  it('Host und gleich danach Port: zwei Aufrufe nacheinander', async () => {
    let finish: () => void = () => {};
    mockSaveSmtpServer.mockImplementationOnce(
      () => new Promise<void>((resolve) => (finish = resolve)),
    );
    render(tab());
    edit(host(), 'smtp.neu.de');
    edit(port(), '2525');
    await act(() => Promise.resolve());
    expect(mockSaveSmtpServer).toHaveBeenCalledTimes(1);

    await act(() => Promise.resolve(finish()));
    await calls(2);
    expect(mockSaveSmtpServer).toHaveBeenLastCalledWith('smtp.neu.de', '2525', 'STARTTLS', 'port');
  });

  it('zeigt den Server und bestätigt die Werte aus smtp_server, nicht die Felder', async () => {
    mockSaveSmtpServer.mockRejectedValue('nein');
    const refresh = vi.fn();
    render(tab(foreign(), refresh));
    edit(host(), 'anders.example');
    await calls(1);

    expect(box()).toHaveTextContent('mail.fremd.example');
    expect(box()).toHaveTextContent('Port 587');
    expect(box()).toHaveTextContent('STARTTLS');
    expect(box()).not.toHaveTextContent('lesbar durchs Netz');
    fireEvent.click(confirmButton()!);
    await waitFor(() =>
      expect(mockConfirmSmtpServer).toHaveBeenCalledWith('mail.fremd.example', 587, 'STARTTLS'),
    );
    await waitFor(() => expect(refresh).toHaveBeenCalled());
    expect(mockRefreshSettings).toHaveBeenCalled();
  });

  it('gescheitertes Bestätigen lädt neu und behält den Hinweis', async () => {
    mockConfirmSmtpServer.mockRejectedValue('geändert');
    const refresh = vi.fn();
    render(tab(foreign(), refresh));
    fireEvent.click(confirmButton()!);
    await waitFor(() => expect(refresh).toHaveBeenCalled());
    expect(box()).toBeInTheDocument();
  });

  it('ohne Verschlüsselung steht die Warnung dabei', () => {
    render(tab(foreign({ encryption: 'NONE' })));
    expect(box()).toHaveTextContent(
      'Ohne Verschlüsselung gehen Passwort und E-Mails lesbar durchs Netz.',
    );
    expect(confirmButton()).toBeInTheDocument();
  });

  it.each([
    [{ host_valid: false }, /Hostname ist ungültig/],
    [{ port: 0 }, /Port neu ein/],
    [{ encryption: 'TLS9' }, /Verschlüsselung unten neu/],
  ])('nicht bestätigbar (%o): kein Knopf, aber ein Ausweg', (patch, reason) => {
    render(tab(foreign(patch)));
    expect(box()).toHaveTextContent(reason);
    expect(confirmButton()).not.toBeInTheDocument();
    fireEvent.click(within(box()!).getByRole('button', { name: 'Einstellungen ändern' }));
    expect(host()).toHaveFocus();
  });

  it('sperrt die Test-E-Mail bei unbestätigtem Server und nennt den Grund', () => {
    render(tab(foreign()));
    expect(testButton()).toBeDisabled();
    expect(screen.getByText(/Mailserver ist noch nicht bestätigt/)).toBeInTheDocument();
  });

  it('zeigt neue Werte, außer bei ungespeicherter Eingabe; gesendet wird das Sichtbare', async () => {
    mockSaveSmtpServer.mockRejectedValueOnce('nein');
    const view = render(tab({ ...mockSettings }));
    edit(host(), 'getippt.example');
    await calls(1);

    view.rerender(tab({ ...mockSettings, smtp_host: 'neu.example', smtp_port: 2525 }));
    expect(host()).toHaveValue('getippt.example');
    expect(port()).toHaveValue(2525);

    edit(port(), '2526');
    await calls(2);
    expect(mockSaveSmtpServer).toHaveBeenLastCalledWith(
      'getippt.example',
      '2526',
      'STARTTLS',
      'host',
    );

    view.rerender(tab({ ...mockSettings, smtp_host: 'danach.example' }));
    expect(host()).toHaveValue('danach.example');
  });

  it('Nachladen während eines Saves: bloßes Verlassen sendet den neuen Host nicht', async () => {
    let finish: () => void = () => {};
    mockSaveSmtpServer.mockImplementationOnce(
      () => new Promise<void>((resolve) => (finish = resolve)),
    );
    const view = render(tab({ ...mockSettings }));
    edit(port(), '2525');
    await calls(1);
    view.rerender(tab(foreign()));
    await act(() => Promise.resolve(finish()));

    for (const field of [host(), port()]) {
      act(() => field.focus());
      leave(field);
    }
    await act(() => Promise.resolve());
    expect(mockSaveSmtpServer).toHaveBeenCalledTimes(1);
  });

  // Die Basis ist der zuletzt geladene Stand, nicht der gesendete: sonst bliebe die
  // Eingabe des gesendeten Werts ungespeichert, während die Datenbank anderes nennt.
  it('nach Nachladen während eines Saves wird der zuvor gesendete Host wieder gespeichert', async () => {
    let finish: () => void = () => {};
    mockSaveSmtpServer.mockImplementationOnce(
      () => new Promise<void>((resolve) => (finish = resolve)),
    );
    const view = render(tab({ ...mockSettings }));
    edit(port(), '2525');
    await calls(1);
    view.rerender(tab(foreign()));
    await act(() => Promise.resolve(finish()));

    edit(host(), HOST);
    await calls(2);
    expect(mockSaveSmtpServer).toHaveBeenLastCalledWith(HOST, '2525', 'STARTTLS', 'host');
  });

  it.each([
    ['direkt', false],
    ['nach einem Reiterwechsel', true],
  ])(
    'zurückgetippter unbestätigter Host wird nie als „host“ gesendet (%s)',
    async (_n, remount) => {
      let view = render(tab(foreign()));
      edit(host(), 'mail.fremd.exampl');
      await calls(1);
      if (remount) {
        view.unmount();
        view = render(tab({ ...mockSettings, smtp_host: 'mail.fremd.exampl' }));
      }
      edit(host(), 'MAIL.Fremd.example.');
      await calls(2);
      expect(mockSaveSmtpServer.mock.calls[1][3]).toBe('port');
    },
  );

  describe('nach einem nicht lesbar geladenen Host', () => {
    const broken = (value: string): Settings => ({
      ...foreign({ host_valid: false, host: 'fremd?example' }),
      smtp_host: value,
    });
    const changedAt = (index: number) => mockSaveSmtpServer.mock.calls[index]?.[3] as string;

    it.each(['fremd .example', 'smtp://fremd.example'])(
      '„%s“ zu reparieren sendet nie „host“',
      async (loaded) => {
        render(tab(broken(loaded)));
        edit(host(), 'fremd.example');
        await calls(1);
        expect(changedAt(0)).toBe('port');
      },
    );

    it('das gilt auch nach einem Reiterwechsel', async () => {
      render(tab(broken('fremd .example'))).unmount();
      render(tab({ ...mockSettings, smtp_host: '' }));
      edit(host(), 'fremd.example');
      await calls(1);
      expect(changedAt(0)).toBe('port');
    });

    it('die Anbieterwahl braucht keinen Zusatzklick', async () => {
      render(tab(broken('fremd .example')));
      fireEvent.change(selects()[0], { target: { value: 'T-Online' } });
      await calls(1);
      expect(changedAt(0)).toBe('preset');
    });

    it('ein leerer Host sperrt nichts', async () => {
      render(tab({ ...foreign({ state: 'unset', host: '', host_valid: false }), smtp_host: '' }));
      edit(host(), 'smtp.eigen.example');
      await calls(1);
      expect(changedAt(0)).toBe('host');
    });

    it('die sichtbare Bestätigung macht den Host frei, andere nicht', async () => {
      const view = render(tab(broken('fremd .example')));
      edit(host(), 'fremd.example');
      await calls(1);
      view.rerender(tab(foreign({ host: 'fremd.example' })));
      view.rerender(tab({ ...foreign({ host: 'fremd.example' }), smtp_host: 'fremd.example' }));
      fireEvent.click(confirmButton()!);
      await waitFor(() => expect(mockConfirmSmtpServer).toHaveBeenCalled());
      await act(() => Promise.resolve());

      view.unmount();
      render(tab({ ...mockSettings }));
      edit(host(), 'dritter.example');
      await calls(2);
      expect(changedAt(1)).toBe('port');
      edit(host(), 'fremd.example');
      await calls(3);
      expect(changedAt(2)).toBe('host');
    });
  });

  it('erkennt eine IPv6-Adresse auch in anderer Schreibweise wieder', async () => {
    const loaded = foreign({ host: '::1' });
    render(tab({ ...loaded, smtp_host: '::1' }));
    edit(host(), '::2');
    await calls(1);
    edit(host(), '[0:0:0:0:0:0:0:1]');
    await calls(2);
    expect(mockSaveSmtpServer.mock.calls[1][3]).toBe('port');
  });

  it('der Portfehler am Host-Feld verschwindet nach korrigiertem Port', async () => {
    mockSaveSmtpServer.mockRejectedValueOnce('Ungültiger SMTP-Port');
    render(tab());
    edit(host(), 'smtp.neu.de');
    expect(await screen.findByText('Ungültiger SMTP-Port')).toBeInTheDocument();

    edit(port(), '2525');
    await calls(2);
    await waitFor(() => expect(screen.queryByText('Ungültiger SMTP-Port')).not.toBeInTheDocument());
  });

  it('gescheiterte Test-E-Mail lädt die Einstellungen neu', async () => {
    mockSendTestEmail.mockRejectedValue('nicht bestätigt');
    const refresh = vi.fn();
    render(tab(mockSettings, refresh));
    fireEvent.click(testButton());
    await waitFor(() => expect(refresh).toHaveBeenCalled());
    expect(mockRefreshSettings).toHaveBeenCalled();
  });

  it('Passwort speichern ruft weder saveSmtpServer noch eine Bestätigung auf', async () => {
    render(tab(foreign()));
    edit(screen.getByLabelText('Passwort'), 'neu');
    await waitFor(() => expect(mockUpdateSetting).toHaveBeenCalledWith('smtp_password', 'neu'));
    expect(mockSaveSmtpServer).not.toHaveBeenCalled();
    expect(mockConfirmSmtpServer).not.toHaveBeenCalled();
  });
});
