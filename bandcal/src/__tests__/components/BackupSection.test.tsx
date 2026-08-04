import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor, within } from '@testing-library/react';
import { BackupSection } from '@/components/settings/BackupSection';
import type { BackupEntry, BackupList } from '@/lib/api';

// PERS-10/D-23/D-25: the seam under test is "which row's path reaches
// restoreBackup", not merely "restore was triggered" -- see test 5.

const mockListBackups = vi.fn();
const mockRestoreBackup = vi.fn();
const mockExportDatabase = vi.fn();
const mockImportDatabase = vi.fn();

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      listBackups: (...args: unknown[]) => mockListBackups(...args) as Promise<unknown>,
      restoreBackup: (...args: unknown[]) => mockRestoreBackup(...args) as Promise<unknown>,
      exportDatabase: (...args: unknown[]) => mockExportDatabase(...args) as Promise<unknown>,
      importDatabase: (...args: unknown[]) => mockImportDatabase(...args) as Promise<unknown>,
    },
  };
});

vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), custom: vi.fn() },
}));

function makeEntry(overrides: Partial<BackupEntry> = {}): BackupEntry {
  return {
    path: 'C:\\Users\\Test\\AppData\\Roaming\\BandCal\\backup.sqlite',
    createdAt: '2026-08-02T12:37:00.000Z',
    sizeBytes: 4_400_000,
    ...overrides,
  };
}

function makeList(entries: BackupEntry[], overrides: Partial<BackupList> = {}): BackupList {
  return {
    directory: 'C:\\Users\\Test\\AppData\\Roaming\\BandCal',
    dbIsCustom: false,
    entries,
    ...overrides,
  };
}

describe('BackupSection', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('zeigt bis zu drei Sicherungen mit Datum, Groesse und eindeutigem aria-label', async () => {
    const entries = [
      makeEntry({ path: 'a', createdAt: '2026-08-02T12:37:00.000Z', sizeBytes: 4_400_000 }),
      makeEntry({ path: 'b', createdAt: '2026-08-01T09:15:00.000Z', sizeBytes: 2_100_000 }),
      makeEntry({ path: 'c', createdAt: '2026-07-31T22:05:00.000Z', sizeBytes: 6_800_000 }),
    ];
    mockListBackups.mockResolvedValue(makeList(entries));

    render(<BackupSection />);

    const buttons = await screen.findAllByRole('button', {
      name: /^Sicherung vom .+ wiederherstellen$/,
    });
    expect(buttons).toHaveLength(3);

    const labels = buttons.map((b) => b.getAttribute('aria-label'));
    expect(new Set(labels).size).toBe(3);

    const expectedSize = (4_400_000 / (1024 * 1024)).toFixed(1).replace('.', ',');
    expect(screen.getByText(`${expectedSize} MB`)).toBeInTheDocument();
  });

  it('zeigt den Leerzustand ohne Sicherungen', async () => {
    mockListBackups.mockResolvedValue(makeList([]));

    render(<BackupSection />);

    expect(
      await screen.findByText('Noch keine automatischen Sicherungen vorhanden.'),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole('button', { name: /^Sicherung vom .+ wiederherstellen$/ }),
    ).not.toBeInTheDocument();
  });

  it('zeigt den Ablageort-Hinweis nur bei Custom-Pfad', async () => {
    mockListBackups.mockResolvedValueOnce(
      makeList([], { dbIsCustom: true, directory: 'D:\\CustomBackups' }),
    );
    const { unmount } = render(<BackupSection />);

    await screen.findByText('Noch keine automatischen Sicherungen vorhanden.');
    expect(screen.getByText('Ablageort: D:\\CustomBackups')).toBeInTheDocument();
    expect(
      screen.getByText(/Die Sicherungen liegen bewusst lokal auf diesem Rechner/),
    ).toBeInTheDocument();
    unmount();

    mockListBackups.mockResolvedValueOnce(makeList([], { dbIsCustom: false }));
    render(<BackupSection />);

    await screen.findByText('Noch keine automatischen Sicherungen vorhanden.');
    expect(screen.queryByText(/^Ablageort:/)).not.toBeInTheDocument();
    expect(
      screen.queryByText(/Die Sicherungen liegen bewusst lokal auf diesem Rechner/),
    ).not.toBeInTheDocument();
  });

  it('bietet nach einem Ladefehler Erneut laden an und laedt neu', async () => {
    const entries = [makeEntry({ path: 'a' }), makeEntry({ path: 'b' }), makeEntry({ path: 'c' })];
    mockListBackups.mockRejectedValueOnce('Zugriff verweigert');
    mockListBackups.mockResolvedValueOnce(makeList(entries));

    render(<BackupSection />);

    expect(
      await screen.findByText('Sicherungen konnten nicht gelesen werden.'),
    ).toBeInTheDocument();
    expect(mockListBackups).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole('button', { name: 'Erneut laden' }));

    await waitFor(() => expect(mockListBackups).toHaveBeenCalledTimes(2));
    expect(
      await screen.findAllByRole('button', { name: /^Sicherung vom .+ wiederherstellen$/ }),
    ).toHaveLength(3);
  });

  it('stellt genau die geklickte Sicherung wieder her', async () => {
    const entries = [
      makeEntry({ path: 'a', createdAt: '2026-08-02T12:37:00.000Z' }),
      makeEntry({ path: 'b', createdAt: '2026-08-01T09:15:00.000Z' }),
      makeEntry({ path: 'c', createdAt: '2026-07-31T22:05:00.000Z' }),
    ];
    mockListBackups.mockResolvedValue(makeList(entries));
    // Mirrors production: a successful restore never resolves -- the app restarts.
    mockRestoreBackup.mockReturnValue(new Promise<void>(() => {}));

    render(<BackupSection />);

    const rowButtons = await screen.findAllByRole('button', {
      name: /^Sicherung vom .+ wiederherstellen$/,
    });
    expect(rowButtons).toHaveLength(3);

    // Click the SECOND row's restore button -- the seam this test guards.
    fireEvent.click(rowButtons[1]);

    const dialog = await screen.findByRole('alertdialog');
    fireEvent.click(within(dialog).getByRole('button', { name: 'Wiederherstellen' }));

    await waitFor(() => expect(mockRestoreBackup).toHaveBeenCalledTimes(1));
    expect(mockRestoreBackup).toHaveBeenCalledWith(entries[1].path);
  });

  it('bleibt bei unparsebarem Zeitstempel sichtbar und wiederherstellbar (IN-04)', async () => {
    const entries = [makeEntry({ path: 'broken', createdAt: '' })];
    mockListBackups.mockResolvedValue(makeList(entries));
    mockRestoreBackup.mockReturnValue(new Promise<void>(() => {}));

    render(<BackupSection />);

    expect(await screen.findByText('Unbekanntes Datum')).toBeInTheDocument();
    expect(screen.queryByText(/Invalid Date/)).not.toBeInTheDocument();

    const button = screen.getByRole('button', {
      name: 'Sicherung mit unbekanntem Datum wiederherstellen',
    });

    fireEvent.click(button);

    const dialog = await screen.findByRole('alertdialog');
    expect(within(dialog).queryByText(/Invalid Date/)).not.toBeInTheDocument();

    fireEvent.click(within(dialog).getByRole('button', { name: 'Wiederherstellen' }));

    await waitFor(() => expect(mockRestoreBackup).toHaveBeenCalledTimes(1));
    expect(mockRestoreBackup).toHaveBeenCalledWith('broken');
  });
});
