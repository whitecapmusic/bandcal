import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import { toast } from 'sonner';
import { FactoryResetSection } from '@/components/settings/FactoryResetSection';
import type { ResetCounts, DbPathInfo } from '@/lib/api';

// PERS-11/D-15/D-16/D-17: localStorage darf erst nach einem erfolgreichen
// Backend-Call geleert werden, der Custom-DB-Checkbox-Wert muss korrekt an
// factoryReset weitergereicht werden, und die Checkbox darf ohne bekannten
// Custom-Pfad gar nicht erst erscheinen.

const mockGetResetCounts = vi.fn();
const mockGetDbPath = vi.fn();
const mockFactoryReset = vi.fn();
const mockRestartApp = vi.fn();

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getResetCounts: (...args: unknown[]) => mockGetResetCounts(...args) as Promise<unknown>,
      getDbPath: (...args: unknown[]) => mockGetDbPath(...args) as Promise<unknown>,
      factoryReset: (...args: unknown[]) => mockFactoryReset(...args) as Promise<unknown>,
      restartApp: (...args: unknown[]) => mockRestartApp(...args) as Promise<unknown>,
    },
  };
});

vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn() },
}));

const mockCounts: ResetCounts = {
  members: 3,
  events: 10,
  blockers: 5,
  feeds: 2,
  icloudEvents: 4,
  icloudEventForwards: 1,
  eventSendLog: 8,
};

const dbPathCustom: DbPathInfo = {
  path: 'Z:\\band\\bandcal.sqlite',
  isNetwork: true,
  isCustom: true,
};

const dbPathDefault: DbPathInfo = {
  path: 'C:\\Users\\test\\AppData\\Roaming\\app.bandcal\\bandcal.sqlite',
  isNetwork: false,
  isCustom: false,
};

async function openDialogAndConfirm() {
  fireEvent.click(screen.getByRole('button', { name: 'Zurücksetzen' }));
  await waitFor(() => {
    expect(screen.getByLabelText(/RESET.*eintippen/i)).toBeInTheDocument();
  });
  fireEvent.change(screen.getByLabelText(/RESET.*eintippen/i), {
    target: { value: 'RESET' },
  });
}

describe('FactoryResetSection', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    mockGetResetCounts.mockResolvedValue(mockCounts);
    mockGetDbPath.mockResolvedValue(dbPathDefault);
    mockRestartApp.mockResolvedValue(undefined);
  });

  it('leert localStorage erst nach erfolgreichem Backend-Call', async () => {
    localStorage.setItem('bandcal:probe', 'x');

    let resolveFactoryReset: (() => void) | undefined;
    mockFactoryReset.mockReturnValue(
      new Promise<void>((resolve) => {
        resolveFactoryReset = resolve;
      }),
    );

    render(<FactoryResetSection />);
    await openDialogAndConfirm();

    fireEvent.click(screen.getByRole('button', { name: 'App zurücksetzen' }));

    await waitFor(() => {
      expect(mockFactoryReset).toHaveBeenCalled();
    });

    // Waehrend der Call laeuft, ist localStorage noch gefuellt -- das ist
    // die PERS-11-Kernassertion.
    expect(localStorage.getItem('bandcal:probe')).toBe('x');
    expect(localStorage.length).toBeGreaterThan(0);

    resolveFactoryReset?.();

    await waitFor(() => {
      expect(mockRestartApp).toHaveBeenCalled();
    });
    expect(localStorage.length).toBe(0);
  });

  it('leert localStorage nicht, wenn der Reset fehlschlaegt', async () => {
    localStorage.setItem('bandcal:probe', 'x');
    mockFactoryReset.mockRejectedValue({
      message:
        'Zurücksetzen abgebrochen: Die Datenbank unter „Z:\\band\\bandcal.sqlite" konnte nicht gelöscht werden. Es wurden keine Daten gelöscht.',
      poolClosed: true,
    });

    render(<FactoryResetSection />);
    await openDialogAndConfirm();

    fireEvent.click(screen.getByRole('button', { name: 'App zurücksetzen' }));

    await waitFor(() => {
      expect(toast.error).toHaveBeenCalledWith(
        expect.stringContaining('Es wurden keine Daten gelöscht'),
        expect.objectContaining({ duration: Infinity }),
      );
    });

    expect(localStorage.getItem('bandcal:probe')).toBe('x');
    expect(screen.getByRole('alert')).toHaveTextContent('Es wurden keine Daten gelöscht');
    expect(screen.queryByRole('button', { name: 'Abbrechen' })).not.toBeInTheDocument();
    expect(mockRestartApp).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole('button', { name: 'Neu starten' }));
    await waitFor(() => {
      expect(mockRestartApp).toHaveBeenCalled();
    });
  });

  it('haelt den Dialog offen und gesperrt, solange der Pool tot ist', async () => {
    mockFactoryReset.mockRejectedValue({
      message: 'Zurücksetzen abgebrochen: Es wurden keine Daten gelöscht.',
      poolClosed: true,
    });

    render(<FactoryResetSection />);
    await openDialogAndConfirm();
    fireEvent.click(screen.getByRole('button', { name: 'App zurücksetzen' }));

    await waitFor(() => {
      expect(screen.getByRole('alert')).toBeInTheDocument();
    });

    fireEvent.keyDown(screen.getByRole('alertdialog'), { key: 'Escape' });

    expect(screen.getByRole('alert')).toBeInTheDocument();
  });

  it('zeigt bei lebendem Pool nur einen Toast', async () => {
    mockFactoryReset.mockRejectedValue({
      message: 'Pfad konnte nicht aufgelöst werden: kein Zugriff',
      poolClosed: false,
    });

    render(<FactoryResetSection />);
    await openDialogAndConfirm();
    fireEvent.click(screen.getByRole('button', { name: 'App zurücksetzen' }));

    await waitFor(() => {
      expect(toast.error).toHaveBeenCalled();
    });

    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Neu starten' })).not.toBeInTheDocument();
    expect(mockRestartApp).not.toHaveBeenCalled();
    expect(screen.getByRole('button', { name: 'Abbrechen' })).toBeInTheDocument();
  });

  it('reicht die Checkbox an das Backend weiter', async () => {
    mockGetDbPath.mockResolvedValue(dbPathCustom);
    mockFactoryReset.mockResolvedValue(undefined);

    render(<FactoryResetSection />);
    await openDialogAndConfirm();

    const checkbox = await screen.findByRole('checkbox');
    fireEvent.click(checkbox);

    fireEvent.click(screen.getByRole('button', { name: 'App zurücksetzen' }));

    await waitFor(() => {
      expect(mockFactoryReset).toHaveBeenCalledWith(true);
    });
  });

  it('reicht false weiter, wenn die Checkbox nicht angeklickt wird', async () => {
    mockGetDbPath.mockResolvedValue(dbPathCustom);
    mockFactoryReset.mockResolvedValue(undefined);

    render(<FactoryResetSection />);
    await openDialogAndConfirm();

    await screen.findByRole('checkbox');
    fireEvent.click(screen.getByRole('button', { name: 'App zurücksetzen' }));

    await waitFor(() => {
      expect(mockFactoryReset).toHaveBeenCalledWith(false);
    });
  });

  it('zeigt die Checkbox nicht ohne Custom-Pfad', async () => {
    mockGetDbPath.mockResolvedValue(dbPathDefault);

    render(<FactoryResetSection />);
    await openDialogAndConfirm();

    await waitFor(() => {
      expect(mockGetDbPath).toHaveBeenCalled();
    });

    expect(screen.queryByText(/ebenfalls löschen/i)).not.toBeInTheDocument();
    expect(screen.queryByRole('checkbox')).not.toBeInTheDocument();
  });
});
