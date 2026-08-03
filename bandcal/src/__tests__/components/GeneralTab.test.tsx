import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, fireEvent } from '@testing-library/react';
import { toast } from 'sonner';
import { GeneralTab } from '@/components/settings/GeneralTab';
import { mockSettings } from '@/__tests__/fixtures/fixtures';

// CRED-02: GeneralTab.handleLogoUpload must reject files over 5 MB client-side,
// before the FileReader/base64 round-trip -- see 04-06-PLAN.md Task 3.

const mockUploadBandLogo = vi.fn();
const mockGetBandLogo = vi.fn();

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      uploadBandLogo: (...args: unknown[]) => mockUploadBandLogo(...args) as Promise<unknown>,
      getBandLogo: (...args: unknown[]) => mockGetBandLogo(...args) as Promise<unknown>,
    },
  };
});

vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn() },
}));

vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({ applyLocalSettingsPatch: vi.fn() }),
}));

vi.mock('@/lib/errors', () => ({
  showApiError: vi.fn(),
}));

// GeneralTab also renders these three settings sections; they are unrelated
// to CRED-02 and each fetch their own backend state on mount (DB path, reset
// counts, ...) -- stub them out so this file stays focused on the logo
// upload behaviour and doesn't depend on their unrelated IPC surface.
vi.mock('@/components/settings/BackupSection', () => ({
  BackupSection: () => null,
}));
vi.mock('@/components/settings/DatabasePathSection', () => ({
  DatabasePathSection: () => null,
}));
vi.mock('@/components/settings/FactoryResetSection', () => ({
  FactoryResetSection: () => null,
}));

function uploadFile(bytes: number) {
  const input = document.querySelector('input[type="file"]') as HTMLInputElement;
  const file = new File([new Uint8Array(bytes)], 'logo.png', { type: 'image/png' });
  fireEvent.change(input, { target: { files: [file] } });
}

describe('GeneralTab', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockGetBandLogo.mockResolvedValue(null);
    mockUploadBandLogo.mockResolvedValue(undefined);
  });

  it('lehnt Dateien über 5 MB ab', () => {
    const refresh = vi.fn();
    render(<GeneralTab settings={mockSettings} refresh={refresh} />);

    uploadFile(5 * 1024 * 1024 + 1);

    expect(toast.error).toHaveBeenCalledWith(expect.stringContaining('max. 5 MB'));
    expect(mockUploadBandLogo).not.toHaveBeenCalled();
  });

  it('akzeptiert Dateien unter dem Limit', () => {
    const refresh = vi.fn();
    render(<GeneralTab settings={mockSettings} refresh={refresh} />);

    uploadFile(1024);

    expect(toast.error).not.toHaveBeenCalled();
  });
});
