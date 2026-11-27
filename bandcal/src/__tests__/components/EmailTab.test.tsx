import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import { EmailTab } from '@/components/settings/EmailTab';
import { mockSettings } from '@/__tests__/fixtures/fixtures';

// AUD-017: EmailTab must patch the global SettingsContext directly after a
// successful api.updateSetting call so Header.tsx's autoSendEnabled-Memo does
// not stay stale until the app is restarted.

const mockUpdateSetting = vi.fn();
const mockSendTestEmail = vi.fn();
const mockApplyLocalSettingsPatch = vi.fn();

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      updateSetting: (...args: unknown[]) => mockUpdateSetting(...args) as Promise<unknown>,
      sendTestEmail: (...args: unknown[]) => mockSendTestEmail(...args) as Promise<unknown>,
    },
  };
});

vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({ applyLocalSettingsPatch: mockApplyLocalSettingsPatch }),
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
    const selects = () => screen.getAllByRole('combobox');

    it('Preset T-Online patcht smtp_host, smtp_port (Zahl) und smtp_encryption', async () => {
      render(<EmailTab settings={mockSettings} refresh={vi.fn()} />);
      fireEvent.change(selects()[0], { target: { value: 'T-Online' } });

      await waitFor(() => expect(mockApplyLocalSettingsPatch).toHaveBeenCalledTimes(3));
      expect(mockApplyLocalSettingsPatch).toHaveBeenCalledWith({
        smtp_host: 'securesmtp.t-online.de',
      });
      expect(mockApplyLocalSettingsPatch).toHaveBeenCalledWith({ smtp_port: 465 });
      expect(mockApplyLocalSettingsPatch).toHaveBeenCalledWith({ smtp_encryption: 'SSL' });
    });

    it('Preset: abgelehnter smtp_port-Save wird nicht gepatcht, Host und Verschlüsselung schon', async () => {
      failOnly('smtp_port');
      render(<EmailTab settings={mockSettings} refresh={vi.fn()} />);
      fireEvent.change(selects()[0], { target: { value: 'T-Online' } });

      await waitFor(() => expect(mockUpdateSetting).toHaveBeenCalledTimes(3));
      await waitFor(() => expect(mockApplyLocalSettingsPatch).toHaveBeenCalledTimes(2));
      expect(mockApplyLocalSettingsPatch).toHaveBeenCalledWith({
        smtp_host: 'securesmtp.t-online.de',
      });
      expect(mockApplyLocalSettingsPatch).toHaveBeenCalledWith({ smtp_encryption: 'SSL' });
      expect(patchedKeys()).not.toContain('smtp_port');
    });

    it('Verschlüsselung SSL patcht smtp_encryption und den vorgeschlagenen smtp_port', async () => {
      render(<EmailTab settings={mockSettings} refresh={vi.fn()} />);
      fireEvent.change(selects()[1], { target: { value: 'SSL' } });

      await waitFor(() => expect(mockApplyLocalSettingsPatch).toHaveBeenCalledTimes(2));
      expect(mockApplyLocalSettingsPatch).toHaveBeenCalledWith({ smtp_encryption: 'SSL' });
      expect(mockApplyLocalSettingsPatch).toHaveBeenCalledWith({ smtp_port: 465 });
    });

    it('Verschlüsselung: abgelehnter smtp_encryption-Save wird nicht gepatcht, nur der Port', async () => {
      failOnly('smtp_encryption');
      render(<EmailTab settings={mockSettings} refresh={vi.fn()} />);
      fireEvent.change(selects()[1], { target: { value: 'SSL' } });

      await waitFor(() => expect(mockUpdateSetting).toHaveBeenCalledTimes(2));
      await waitFor(() => expect(mockApplyLocalSettingsPatch).toHaveBeenCalledTimes(1));
      expect(mockApplyLocalSettingsPatch).toHaveBeenCalledWith({ smtp_port: 465 });
      expect(patchedKeys()).not.toContain('smtp_encryption');
    });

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
