import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor, within } from '@testing-library/react';
import { toast } from 'sonner';
import { FactoryResetSection } from '@/components/settings/FactoryResetSection';
import type { ResetCounts, DbPathInfo, ResetFiles, FactoryResetReport } from '@/lib/api';

// PERS-11/D-15/D-16/D-17: localStorage darf erst nach einem erfolgreichen
// Backend-Call geleert werden, der Custom-DB-Checkbox-Wert muss korrekt an
// factoryReset weitergereicht werden, und die Checkbox darf ohne bekannten
// Custom-Pfad gar nicht erst erscheinen.

const mockGetResetCounts = vi.fn();
const mockGetDbPath = vi.fn();
const mockGetResetFiles = vi.fn();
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
      getResetFiles: (...args: unknown[]) => mockGetResetFiles(...args) as Promise<unknown>,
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

const noResetFiles: ResetFiles = {
  customDbPath: null,
  files: [],
  customDbInDataDir: false,
  fallbackDbPath: null,
  previousDbPath: null,
  dataDirBackups: [],
};

const previousDbPath = dbPathDefault.path;
const dataDirBackups = ['bandcal.sqlite.bak-20260101-120000'];
const dataDirListName = 'Dateien im App-Datenordner';
const dataDirHeading = 'Im App-Datenordner werden in jedem Fall gelöscht:';
const dataDirNotice =
  'Der App-Datenordner wird beim Zurücksetzen immer gelöscht, samt automatischen Sicherungen, einer dort liegenden früheren Datenbank und allem, was du selbst dort abgelegt hast.';
const otherFilesNotice =
  'Andere Datenbanken und exportierte Sicherungen außerhalb des App-Datenordners bleiben erhalten. BandCal kennt ihre Speicherorte nicht.';
const previousDbWarning = `Die frühere Datenbank unter „${previousDbPath}“ ist gerade nicht in Benutzung, kann aber eigene Daten enthalten. Wenn du sie behalten willst, kopiere sie vorher in einen anderen Ordner, zusammen mit allen Dateien daneben, die mit „bandcal.sqlite-“ beginnen. Darin können die letzten Änderungen stehen.`;
const neutralHeading = 'Inhalt der aktuellen Datenbank:';

function listedItems(name: string) {
  return within(screen.getByRole('list', { name }))
    .getAllByRole('listitem')
    .map((li) => li.textContent);
}

function resetFilesCustom(files: string[] = []): ResetFiles {
  return { ...noResetFiles, customDbPath: dbPathCustom.path, files };
}

function useCustomDb(files: string[] = []) {
  mockGetDbPath.mockResolvedValue(dbPathCustom);
  mockGetResetFiles.mockResolvedValue(resetFilesCustom(files));
}

const fileListName = 'Dateien, die mitgelöscht werden';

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
    mockGetResetFiles.mockResolvedValue(noResetFiles);
    mockRestartApp.mockResolvedValue(undefined);
  });

  it('leert localStorage erst nach erfolgreichem Backend-Call', async () => {
    localStorage.setItem('bandcal:probe', 'x');

    let resolveFactoryReset: ((report: FactoryResetReport) => void) | undefined;
    mockFactoryReset.mockReturnValue(
      new Promise<FactoryResetReport>((resolve) => {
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

    resolveFactoryReset?.({ notDeleted: [] });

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
    useCustomDb();
    mockFactoryReset.mockResolvedValue({ notDeleted: [] });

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
    useCustomDb();
    mockFactoryReset.mockResolvedValue({ notDeleted: [] });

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

    expect(await screen.findByText('Es werden gelöscht:')).toBeInTheDocument();

    expect(screen.queryByText(/ebenfalls löschen/i)).not.toBeInTheDocument();
    expect(screen.queryByRole('checkbox')).not.toBeInTheDocument();
  });

  // D-25: eine behaltene Datenbank wird später nur nach neuer Bestätigung bedient.
  it('nennt beim Häkchen die erneute Bestätigung der Server', async () => {
    useCustomDb();

    render(<FactoryResetSection />);
    await openDialogAndConfirm();

    expect(await screen.findByRole('checkbox')).toHaveAccessibleDescription(
      /fragt BandCal einmal nach, ob es den eingetragenen Servern deine Passwörter senden darf\./,
    );
  });

  // Bei 600 px Fensterhöhe (minHeight) müssen Eingabe und Knöpfe erreichbar sein.
  it('begrenzt die Höhe des Dialogs und lässt ihn scrollen', async () => {
    render(<FactoryResetSection />);
    await openDialogAndConfirm();

    expect(screen.getByRole('alertdialog')).toHaveClass('max-h-[90vh]', 'overflow-y-auto');
  });

  // SEC-09/D-20: was der Reset nicht erreicht, steht immer da.
  // CR-B1: dass der App-Datenordner verschwindet, ebenso.
  it.each([
    ['ohne eigene Datenbank', false],
    ['mit eigener Datenbank', true],
  ])('grenzt ein, was erhalten bleibt, %s', async (_name, custom) => {
    if (custom) useCustomDb();

    render(<FactoryResetSection />);
    await openDialogAndConfirm();

    expect(screen.getByText(otherFilesNotice)).toBeVisible();
    expect(screen.getByText(dataDirNotice)).toBeVisible();
    expect(screen.queryByText(dataDirHeading)).not.toBeInTheDocument();
    expect(screen.queryByText(/früheren Ordnern/)).not.toBeInTheDocument();
    expect(screen.queryByText(/unwiederbringlich/)).not.toBeInTheDocument();
    expect(screen.queryByText(/gerade nicht in Benutzung/)).not.toBeInTheDocument();
  });

  // SEC-09/D-21
  it('nennt im Ausweichmodus die eigene Datenbank ohne Häkchen', async () => {
    mockGetResetFiles.mockResolvedValue({ ...noResetFiles, fallbackDbPath: dbPathCustom.path });
    mockFactoryReset.mockReturnValue(new Promise(() => {}));

    render(<FactoryResetSection />);
    await openDialogAndConfirm();

    expect(
      await screen.findByText(
        `Deine eigene Datenbank unter „${dbPathCustom.path}“ ist gerade nicht in Benutzung und bleibt erhalten. Nach dem Zurücksetzen verwendet BandCal sie nicht mehr automatisch.`,
      ),
    ).toBeVisible();
    expect(screen.queryByRole('checkbox')).not.toBeInTheDocument();
    expect(screen.getByText('Es werden gelöscht:')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'App zurücksetzen' }));
    expect(screen.getByText(/Daten werden gelöscht/)).toHaveTextContent(
      `Die Datenbank unter „${dbPathCustom.path}“ bleibt erhalten.`,
    );
  });

  it('kündigt an, dass eine Datenbank im App-Datenordner in jedem Fall gelöscht wird', async () => {
    mockGetDbPath.mockResolvedValue(dbPathCustom);
    mockGetResetFiles.mockResolvedValue({ ...resetFilesCustom(), customDbInDataDir: true });
    mockFactoryReset.mockReturnValue(new Promise(() => {}));

    render(<FactoryResetSection />);
    await openDialogAndConfirm();

    expect(
      await screen.findByText(
        `Deine eigene Datenbank unter „${dbPathCustom.path}“ liegt im App-Datenordner und wird in jedem Fall gelöscht, die Sicherungen daneben ebenfalls.`,
      ),
    ).toBeVisible();
    expect(screen.queryByRole('checkbox')).not.toBeInTheDocument();
    expect(screen.getByText('Es werden gelöscht:')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'App zurücksetzen' }));
    expect(screen.getByText(/Daten werden gelöscht/)).not.toHaveTextContent('bleibt erhalten');
  });

  // Die Zähler stammen aus der eigenen Datenbank, die ohne Häkchen bleibt.
  it('sagt nur mit Häkchen, dass die gezählten Daten gelöscht werden', async () => {
    useCustomDb();

    render(<FactoryResetSection />);
    await openDialogAndConfirm();

    const checkbox = await screen.findByRole('checkbox');
    expect(screen.getByText('Nur mit dem Häkchen werden gelöscht:')).toBeInTheDocument();
    expect(screen.queryByText('Es werden gelöscht:')).not.toBeInTheDocument();

    fireEvent.click(checkbox);
    expect(screen.getByText('Es werden gelöscht:')).toBeInTheDocument();
  });

  // SEC-09/D-18: was liegen blieb, steht vor dem Neustart im Dialog.
  it('nennt nicht gelöschte Dateien und startet erst auf Klick neu', async () => {
    localStorage.setItem('bandcal:probe', 'x');
    const left = 'Z:\\band\\bandcal.sqlite.bak-20260101-120000';
    mockFactoryReset.mockResolvedValue({ notDeleted: [left] });

    render(<FactoryResetSection />);
    await openDialogAndConfirm();
    fireEvent.click(screen.getByRole('button', { name: 'App zurücksetzen' }));

    const message =
      'BandCal wurde zurückgesetzt. Diese Dateien ließen sich nicht löschen, bitte entferne sie selbst:';
    await screen.findByText(message);
    fireEvent.keyDown(screen.getByRole('alertdialog'), { key: 'Escape' });

    const dialog = screen.getByRole('alertdialog');
    expect(within(dialog).getByText(message)).toBeVisible();
    expect(within(dialog).getByText(left)).toBeVisible();
    expect(within(dialog).queryByRole('button', { name: 'Abbrechen' })).not.toBeInTheDocument();
    expect(localStorage.length).toBe(0);
    expect(mockRestartApp).not.toHaveBeenCalled();

    fireEvent.click(within(dialog).getByRole('button', { name: 'Neu starten' }));
    expect(mockRestartApp).toHaveBeenCalledTimes(1);
  });

  it('startet ohne Reste sofort neu', async () => {
    mockFactoryReset.mockResolvedValue({ notDeleted: [] });

    render(<FactoryResetSection />);
    await openDialogAndConfirm();
    fireEvent.click(screen.getByRole('button', { name: 'App zurücksetzen' }));

    await waitFor(() => {
      expect(mockRestartApp).toHaveBeenCalledTimes(1);
    });
    expect(screen.queryByRole('button', { name: 'Neu starten' })).not.toBeInTheDocument();
  });

  // SEC-09/D-18: die Dateien stehen vor dem Zurücksetzen im Dialog.
  it('zeigt die Dateinamen unter dem Häkchen', async () => {
    const files = ['bandcal.pre-0.4.bak.sqlite', 'bandcal.sqlite.bak-20260101-120000'];
    useCustomDb(files);

    render(<FactoryResetSection />);
    await openDialogAndConfirm();

    const list = await screen.findByRole('list', { name: fileListName });
    expect(
      within(list)
        .getAllByRole('listitem')
        .map((li) => li.textContent),
    ).toEqual(files);
    expect(screen.getByRole('checkbox')).toHaveAccessibleName(
      /und die Sicherungen daneben ebenfalls löschen/,
    );
    expect(list).not.toHaveClass('overflow-y-auto');
  });

  it('macht die Dateiliste ab acht Einträgen scrollbar', async () => {
    useCustomDb(Array.from({ length: 8 }, (_, i) => `bandcal.sqlite.bak-2026010${i}-120000`));

    render(<FactoryResetSection />);
    await openDialogAndConfirm();

    const list = await screen.findByRole('list', { name: fileListName });
    expect(list).toHaveClass('overflow-y-auto');
  });

  it('zeigt ohne Dateien keine Liste', async () => {
    useCustomDb([]);

    render(<FactoryResetSection />);
    await openDialogAndConfirm();

    await screen.findByRole('checkbox');
    expect(screen.queryByRole('list', { name: fileListName })).not.toBeInTheDocument();
  });

  it('zeigt einen Hinweis statt des Häkchens, wenn die Liste nicht lädt', async () => {
    mockGetDbPath.mockResolvedValue(dbPathCustom);
    mockGetResetFiles.mockRejectedValue('Der Ordner der Datenbank konnte nicht gelesen werden');
    mockFactoryReset.mockResolvedValue({ notDeleted: [] });

    render(<FactoryResetSection />);
    await openDialogAndConfirm();

    expect(
      await screen.findByText('Der Ordner der Datenbank konnte nicht gelesen werden'),
    ).toBeInTheDocument();
    expect(screen.queryByRole('checkbox')).not.toBeInTheDocument();
    // CR-B1: ohne Liste keine Zusage für Sicherungen im App-Datenordner.
    expect(screen.getByText(neutralHeading)).toBeInTheDocument();
    expect(screen.getByText(dataDirNotice)).toBeVisible();
    expect(
      screen.getByText(
        'Eine eigene Datenbank außerhalb des App-Datenordners und die Sicherungen daneben werden deshalb nicht gelöscht.',
      ),
    ).toBeVisible();

    fireEvent.click(screen.getByRole('button', { name: 'App zurücksetzen' }));
    await waitFor(() => {
      expect(mockFactoryReset).toHaveBeenCalledWith(false);
    });
  });

  // CR-B1: nach einem Speicherortwechsel liegt die alte Datenbank im
  // App-Datenordner und kann die einzige Kopie der eigenen Daten sein.
  it('nennt alte Standard-Datenbank und Sicherungen neben der eigenen Datenbank', async () => {
    mockGetDbPath.mockResolvedValue(dbPathCustom);
    mockGetResetFiles.mockResolvedValue({
      ...resetFilesCustom(),
      previousDbPath,
      dataDirBackups,
    });

    render(<FactoryResetSection />);
    await openDialogAndConfirm();

    const checkbox = await screen.findByRole('checkbox');
    for (const checked of [false, true]) {
      if (checked) fireEvent.click(checkbox);
      expect(screen.getByText(dataDirHeading)).toBeVisible();
      expect(listedItems(dataDirListName)).toEqual([previousDbPath, ...dataDirBackups]);
      expect(screen.getByText(previousDbWarning)).toBeVisible();
      expect(screen.getByText(dataDirNotice)).toBeVisible();
      expect(screen.getByText(otherFilesNotice)).toBeVisible();
    }
    expect(
      screen.getByText(
        'Ohne Häkchen bleiben diese Datenbank und die Sicherungen daneben erhalten — sie können auch von einem anderen Bandmitglied genutzt werden.',
      ),
    ).toBeVisible();
  });

  it.each([
    ['im Standardfall', noResetFiles],
    ['im Ausweichmodus', { ...noResetFiles, fallbackDbPath: dbPathCustom.path }],
  ])('nennt die automatischen Sicherungen %s', async (_name, files) => {
    mockGetResetFiles.mockResolvedValue({ ...files, dataDirBackups });

    render(<FactoryResetSection />);
    await openDialogAndConfirm();

    expect(await screen.findByText(dataDirHeading)).toBeVisible();
    expect(listedItems(dataDirListName)).toEqual(dataDirBackups);
    expect(screen.queryByText(/frühere Datenbank/)).not.toBeInTheDocument();
    expect(screen.getByText('Es werden gelöscht:')).toBeInTheDocument();
    expect(screen.queryByRole('checkbox')).not.toBeInTheDocument();
  });

  // CR-B1: solange die Liste lädt, ist offen, wo die Datenbank liegt.
  it('sagt ohne geladene Liste nicht zu, dass die Datenbank erhalten bleibt', async () => {
    mockGetDbPath.mockResolvedValue(dbPathCustom);
    mockGetResetFiles.mockReturnValue(new Promise(() => {}));
    mockFactoryReset.mockReturnValue(new Promise(() => {}));

    render(<FactoryResetSection />);
    await openDialogAndConfirm();
    // Die übrigen Abfragen sind durch.
    expect(await screen.findByText(`${mockCounts.members} Mitglieder`)).toBeVisible();

    expect(screen.getByText(neutralHeading)).toBeVisible();
    expect(screen.getByText(dataDirNotice)).toBeVisible();
    expect(screen.queryByText(/eigenen Datenbank bleiben erhalten/)).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'App zurücksetzen' }));
    expect(screen.getByText(/Daten werden gelöscht/)).not.toHaveTextContent('erhalten');
  });

  // UX-09/D-29: Die Zeitzone ist aus der Oberfläche verschwunden.
  it('zählt die Einstellungen ohne Zeitzone auf', async () => {
    render(<FactoryResetSection />);
    await openDialogAndConfirm();
    expect(await screen.findByText(`${mockCounts.members} Mitglieder`)).toBeVisible();

    expect(screen.getByText('Alle Einstellungen (SMTP, Absender)')).toBeVisible();
    expect(screen.queryByText(/Zeitzone/)).not.toBeInTheDocument();
  });
});
