import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import { EmailTab } from '@/components/settings/EmailTab';
import { mockSettings } from '@/__tests__/fixtures/fixtures';

// AUD-017: EmailTab must patch the global SettingsContext directly after a
// successful api.updateSetting call so Header.tsx's autoSendEnabled-Memo does
// not stay stale until the app is restarted.

const mockUpdateSetting = vi.fn();
const mockApplyLocalSettingsPatch = vi.fn();

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      updateSetting: (...args: unknown[]) => mockUpdateSetting(...args) as Promise<unknown>,
    },
  };
});

vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({ applyLocalSettingsPatch: mockApplyLocalSettingsPatch }),
}));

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
});
