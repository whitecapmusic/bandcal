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
    mockDisconnectCaldav.mockResolvedValue(undefined);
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

    fireEvent.click(screen.getByRole('button', { name: /Kalender auswaehlen/i }));

    expect(mockRevealPassword).not.toHaveBeenCalled();
    expect(
      screen.queryByRole('button', { name: /Sperrtermin-Kalender verbinden/i }),
    ).not.toBeInTheDocument();
    expect(toast.error).toHaveBeenCalledWith(
      expect.stringContaining('nicht lesbar'),
      expect.objectContaining({ duration: Infinity }),
    );
  });
});
