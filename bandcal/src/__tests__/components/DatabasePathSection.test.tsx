import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import { toast } from 'sonner';
import { DatabasePathSection } from '@/components/settings/DatabasePathSection';

// IN-06: the seam under test is "does the bandcal:dbPathChanged marker
// survive a non-restarting exit path" -- self-copy no-op and conflict-dialog
// abort must both clear it; an open-but-undecided conflict dialog must not.

const DB_PATH_CHANGED_KEY = 'bandcal:dbPathChanged';

const mockGetDbPath = vi.fn();
const mockChangeDbPath = vi.fn();
const mockApplyDbPathChange = vi.fn();
const mockGetStartupStatus = vi.fn();

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getDbPath: (...args: unknown[]) => mockGetDbPath(...args) as Promise<unknown>,
      changeDbPath: (...args: unknown[]) => mockChangeDbPath(...args) as Promise<unknown>,
      applyDbPathChange: (...args: unknown[]) => mockApplyDbPathChange(...args) as Promise<unknown>,
      getStartupStatus: (...args: unknown[]) => mockGetStartupStatus(...args) as Promise<unknown>,
    },
  };
});

vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), custom: vi.fn() },
}));

describe('DatabasePathSection', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    mockGetDbPath.mockResolvedValue({
      path: 'C:\\Users\\Test\\AppData\\Roaming\\BandCal\\bandcal.sqlite',
      isNetwork: false,
      isCustom: false,
    });
    mockGetStartupStatus.mockResolvedValue({
      fallbackActive: false,
      requestedPath: null,
      credentialsUnreadable: false,
      fallbackReason: null,
    });
  });

  it('IN-06: Selbstkopie (changeDbPath resolved mit null) hinterlaesst keinen Marker', async () => {
    mockChangeDbPath.mockResolvedValue(null);

    render(<DatabasePathSection />);

    // Wait for the initial mount effect (marker-eval effect) to settle first
    // -- the marker is not set yet at this point, so nothing to read here.
    await screen.findByText('C:\\Users\\Test\\AppData\\Roaming\\BandCal\\bandcal.sqlite');

    fireEvent.click(screen.getByRole('button', { name: 'Speicherort ändern' }));

    await waitFor(() => expect(mockChangeDbPath).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(localStorage.getItem(DB_PATH_CHANGED_KEY)).toBeNull());
  });

  it('IN-06: Konflikt + Abbrechen hinterlaesst keinen Marker', async () => {
    mockChangeDbPath.mockResolvedValue({ folder: 'D:\\Geteilt\\Band' });

    render(<DatabasePathSection />);

    await screen.findByText('C:\\Users\\Test\\AppData\\Roaming\\BandCal\\bandcal.sqlite');

    fireEvent.click(screen.getByRole('button', { name: 'Speicherort ändern' }));

    await screen.findByText('Datenbank bereits vorhanden');
    // Marker was set right before the conflict dialog opened.
    expect(localStorage.getItem(DB_PATH_CHANGED_KEY)).toBe('1');

    fireEvent.click(screen.getByRole('button', { name: 'Abbrechen' }));

    await waitFor(() => expect(localStorage.getItem(DB_PATH_CHANGED_KEY)).toBeNull());
    expect(mockApplyDbPathChange).not.toHaveBeenCalled();
  });

  it('IN-06 Negativkontrolle: offener Konfliktdialog ohne Entscheidung behaelt den Marker', async () => {
    mockChangeDbPath.mockResolvedValue({ folder: 'D:\\Geteilt\\Band' });

    render(<DatabasePathSection />);

    await screen.findByText('C:\\Users\\Test\\AppData\\Roaming\\BandCal\\bandcal.sqlite');

    fireEvent.click(screen.getByRole('button', { name: 'Speicherort ändern' }));

    await screen.findByText('Datenbank bereits vorhanden');

    expect(localStorage.getItem(DB_PATH_CHANGED_KEY)).toBe('1');
    // No further interaction — dialog stays open, undecided.
    expect(localStorage.getItem(DB_PATH_CHANGED_KEY)).toBe('1');
  });

  // ----- SEC-10 / D-13: der Ordner kommt nie aus der Oberfläche -----

  const RECHOOSE = 'Bitte wähle den Speicherort erneut aus.';

  async function openConflictDialog() {
    mockChangeDbPath.mockResolvedValue({ folder: 'D:\\Geteilt\\Band' });
    render(<DatabasePathSection />);
    await screen.findByText('C:\\Users\\Test\\AppData\\Roaming\\BandCal\\bandcal.sqlite');
    fireEvent.click(screen.getByRole('button', { name: 'Speicherort ändern' }));
    await screen.findByText('Datenbank bereits vorhanden');
  }

  it.each([
    ['Vorhandene Datenbank übernehmen', 'adopt'],
    ['Überschreiben', 'overwrite'],
  ])('SEC-10: "%s" sendet nur die Aktion', async (button, action) => {
    mockApplyDbPathChange.mockReturnValue(new Promise(() => {}));
    await openConflictDialog();

    fireEvent.click(screen.getByRole('button', { name: button }));

    await waitFor(() => expect(mockApplyDbPathChange).toHaveBeenCalledTimes(1));
    expect(mockApplyDbPathChange.mock.calls[0]).toEqual([action]);
  });

  it.each([
    [
      'Vorhandene Datenbank übernehmen',
      'Ziel-Datenbank nicht gefunden',
      `Übernehmen fehlgeschlagen: Ziel-Datenbank nicht gefunden. ${RECHOOSE}`,
    ],
    [
      'Überschreiben',
      'Die Synchronisation läuft noch.',
      `Überschreiben fehlgeschlagen: Die Synchronisation läuft noch. ${RECHOOSE}`,
    ],
    ['Überschreiben', RECHOOSE, `Überschreiben fehlgeschlagen: ${RECHOOSE}`],
  ])(
    'SEC-10: Ablehnung bei "%s" (%s) schließt den Dialog und verlangt eine neue Wahl',
    async (button, reason, message) => {
      mockApplyDbPathChange.mockRejectedValue(reason);
      await openConflictDialog();

      fireEvent.click(screen.getByRole('button', { name: button }));

      await waitFor(() => expect(toast.error).toHaveBeenCalledWith(message));
      await waitFor(() =>
        expect(screen.queryByText('Datenbank bereits vorhanden')).not.toBeInTheDocument(),
      );
      expect(localStorage.getItem(DB_PATH_CHANGED_KEY)).toBeNull();
      expect(localStorage.getItem('bandcal:dbPathAdoptedFrom')).toBeNull();
    },
  );

  // ----- WR-03: Reset-Link im Fallback-Zustand -----

  it('WR-03: isCustom=false UND fallbackActive=true zeigt "Auf Standard zurücksetzen" (RED-Fall)', async () => {
    mockGetStartupStatus.mockResolvedValue({
      fallbackActive: true,
      requestedPath: 'Z:\\band\\bandcal.sqlite',
      credentialsUnreadable: false,
      fallbackReason: 'unreachable',
    });

    render(<DatabasePathSection />);

    await screen.findByText('C:\\Users\\Test\\AppData\\Roaming\\BandCal\\bandcal.sqlite');

    expect(
      await screen.findByRole('button', { name: /Auf Standard zurücksetzen/ }),
    ).toBeInTheDocument();
  });

  it('WR-03 Negativkontrolle: isCustom=false UND fallbackActive=false zeigt den Link NICHT', async () => {
    render(<DatabasePathSection />);

    await screen.findByText('C:\\Users\\Test\\AppData\\Roaming\\BandCal\\bandcal.sqlite');
    // Give the getStartupStatus mount effect a tick to resolve as well.
    await waitFor(() => expect(mockGetStartupStatus).toHaveBeenCalledTimes(1));

    expect(
      screen.queryByRole('button', { name: /Auf Standard zurücksetzen/ }),
    ).not.toBeInTheDocument();
  });
});
