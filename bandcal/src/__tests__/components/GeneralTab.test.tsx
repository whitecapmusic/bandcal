import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, fireEvent, within } from '@testing-library/react';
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

// GeneralTab also renders these three settings sections; they fetch their own
// backend state on mount (DB path, reset counts, ...) -- stub them out so this
// file doesn't depend on their unrelated IPC surface. The BackupSection stub
// renders a marker: the privacy section has to sit right before it (D-15).
vi.mock('@/components/settings/BackupSection', () => ({
  BackupSection: () => <div data-testid="backup-section" />,
}));
vi.mock('@/components/settings/DatabasePathSection', () => ({
  DatabasePathSection: () => null,
}));
vi.mock('@/components/settings/FactoryResetSection', () => ({
  FactoryResetSection: () => null,
}));

// REL-04: Wortlaut aus 13-UI-SPEC.md (S2), Änderungen nur nach Rückfrage.
// Ein Eintrag je Block; zwischen Blöcken liefert textContent kein Leerzeichen.
const DATENSCHUTZ_SOLL = [
  'Datenschutz',
  'Du verwaltest in BandCal Daten anderer Personen. Diese Dienste sind daran beteiligt:',
  'E-Mail: Einladungen und Absagen gehen über deinen Mailserver. Sie enthalten Titel, Ort, Beschreibung und Zeiten des Termins, bei Absagen auch den angegebenen Grund. Die Kalenderdatei darin enthält Namen und E-Mail-Adressen der eingeladenen Mitglieder außer Managern, bei Absagen auch früher eingeladener. Die Empfänger können sich also gegenseitig sehen. Der eingestellte Absender steht als Organisator darin, und der Mailserver sieht den Namen deines Rechners.',
  'iCloud-Kalender: Verbindest du iCloud (oder einen anderen CalDAV-Server), überträgt BandCal dorthin Titel, Typ, Status, Ort, Beschreibung, Zeiten und Teilnehmernamen deiner Termine, auch die Namen von Managern und inaktiven Mitgliedern. Sperrtermine erscheinen dort mit Initialen.',
  'Kalender-Feeds: Die Kalender deiner Mitglieder ruft BandCal direkt bei deren Anbietern ab.',
  'Fehlt auf dem Rechner die Komponente WebView2, lädt der Installer sie von Microsoft. BandCal selbst enthält keine Nutzungsanalyse und keinen automatischen Updater.',
].join('');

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

  // UX-09/D-29: Die Zeitzone wird nirgends ausgewertet und hat kein Feld mehr.
  it('zeigt keine Zeitzone, aber den Abschnitt Absender', () => {
    const { container } = render(<GeneralTab settings={mockSettings} refresh={vi.fn()} />);
    const view = within(container);

    expect(view.queryByRole('heading', { name: /Zeitzone/ })).not.toBeInTheDocument();
    expect(view.queryByText(/Zeitzone/)).not.toBeInTheDocument();
    expect(view.queryByDisplayValue(mockSettings.timezone)).not.toBeInTheDocument();
    expect(view.getByRole('heading', { name: 'Absender' })).toBeInTheDocument();
  });

  it('zeigt den Abschnitt Datenschutz wortgleich vor der Datenbank-Sicherung', () => {
    const { container } = render(<GeneralTab settings={mockSettings} refresh={vi.fn()} />);
    const view = within(container);

    const heading = view.queryByRole('heading', { name: 'Datenschutz' });
    expect(heading).not.toBeNull();
    const section = heading!.closest('section')!;
    expect(section.textContent!.replace(/\s+/g, ' ').trim()).toBe(DATENSCHUTZ_SOLL);

    const items = within(section).getAllByRole('listitem');
    expect(items.map((li) => li.querySelector('span')?.textContent)).toEqual([
      'E-Mail:',
      'iCloud-Kalender:',
      'Kalender-Feeds:',
    ]);
    expect(within(section).queryAllByRole('link')).toHaveLength(0);
    expect(within(section).queryAllByRole('button')).toHaveLength(0);

    const eventTypes = view.getByRole('heading', { name: 'Termin-Typen' });
    const backup = view.getByTestId('backup-section');
    expect(
      eventTypes.compareDocumentPosition(heading!) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(section.compareDocumentPosition(backup)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
  });
});
