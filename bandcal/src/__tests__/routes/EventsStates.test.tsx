import { describe, it, expect, vi, beforeEach } from 'vitest';
import { act, render, renderHook, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { toast } from 'sonner';
import Events from '@/routes/Events';
import { useEventsPage } from '@/hooks/useEventsPage';
import { showApiError } from '@/lib/errors';
import { loadErrorId } from '@/lib/loadErrorId';
import {
  resetPendingDeletesForTests,
  scheduleEventDelete,
  undoEventDelete,
} from '@/lib/pendingDeletes';
import { resetSyncActivityForTests } from '@/lib/syncActivity';
import { mockEvent, mockSettings } from '@/__tests__/fixtures/fixtures';
import type { BandEvent } from '@/lib/api';

// UX-10, UX-11, UX-16: Die Terminseite unterscheidet laden, leer, gefiltert und Fehler.

const sync = vi.hoisted(() => ({ on: false }));
const mocks = vi.hoisted(() => ({
  listEvents: vi.fn(),
  listBlockers: vi.fn(),
  listMembers: vi.fn(),
  getEventMembersBatch: vi.fn(),
  getConflictsForEvents: vi.fn(),
  getSendStatusesBatch: vi.fn(),
  deleteEvent: vi.fn(),
  updateEventStatus: vi.fn(),
  sendEventCancel: vi.fn(),
}));

vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing: sync.on, caldavSyncError: null }),
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: () => Promise.resolve(() => undefined) }));
vi.mock('sonner', () => ({
  toast: Object.assign(vi.fn(), {
    dismiss: vi.fn(),
    success: vi.fn(),
    warning: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
  }),
}));
vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
vi.mock('@/hooks/useTheme', () => ({
  useTheme: () => ({ theme: 'light', toggle: vi.fn() }),
}));
vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({
    settings: mockSettings,
    loading: false,
    refreshSettings: vi.fn(),
    applyLocalSettingsPatch: vi.fn(),
  }),
}));
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      ...mocks,
      getDbPath: () =>
        Promise.resolve({ path: 'C:/test/bandcal.sqlite', isNetwork: false, isCustom: false }),
    },
  };
});

const FEST: BandEvent = {
  ...mockEvent,
  title: 'Sommerfest',
  start_at: '2099-06-01T18:00:00.000Z',
  end_at: '2099-06-01T22:00:00.000Z',
};

const button = (name: string) => screen.getByRole('button', { name });
const skeleton = () => screen.queryByRole('status', { name: 'Termine werden geladen' });

function mount(node: () => React.ReactElement = () => <Events />) {
  const user = userEvent.setup();
  const tree = () => <MemoryRouter>{node()}</MemoryRouter>;
  const { rerender } = render(tree());
  return {
    user,
    /** Ein Sync beginnt und endet, die Seite lädt neu. */
    async reload() {
      sync.on = true;
      rerender(tree());
      sync.on = false;
      rerender(tree());
      const since = Date.now();
      await waitFor(() => expect(Date.now() - since).toBeGreaterThan(150));
    },
  };
}

beforeEach(() => {
  // Radix positioniert Menü und Tooltip mit ResizeObserver, den jsdom nicht liefert.
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
  vi.clearAllMocks();
  sync.on = false;
  resetPendingDeletesForTests();
  resetSyncActivityForTests({ idle: true });
  mocks.listEvents.mockResolvedValue([FEST]);
  mocks.listBlockers.mockResolvedValue([]);
  mocks.listMembers.mockResolvedValue([]);
  mocks.getEventMembersBatch.mockResolvedValue({});
  mocks.getConflictsForEvents.mockResolvedValue([]);
  mocks.getSendStatusesBatch.mockResolvedValue({});
  mocks.deleteEvent.mockResolvedValue(undefined);
  mocks.updateEventStatus.mockResolvedValue(undefined);
});

describe('Zustände der Terminliste', () => {
  it.each(['list', 'calendar'] as const)(
    'erstes Laden offen (%s): Skelett, kein Leertext',
    async (view) => {
      let resolve!: (list: BandEvent[]) => void;
      mocks.listEvents.mockReturnValue(new Promise<BandEvent[]>((res) => (resolve = res)));
      mount(() => <Events defaultView={view} />);

      expect(skeleton()).toBeInTheDocument();
      expect(screen.queryByText('Noch keine Termine')).not.toBeInTheDocument();
      expect(screen.queryByText('Keine Termine gefunden')).not.toBeInTheDocument();
      // Das Kalenderraster erscheint erst mit den Daten.
      expect(screen.queryByRole('button', { name: 'Heute' })).not.toBeInTheDocument();

      await act(() => {
        resolve([]);
        return Promise.resolve();
      });
      expect(skeleton()).not.toBeInTheDocument();
      if (view === 'calendar') expect(button('Heute')).toBeInTheDocument();
    },
  );

  it('erstes Laden scheitert: Ladefehler statt Skelett und Leertext', async () => {
    mocks.listEvents.mockRejectedValue('kaputt');
    mount();
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Termine konnten nicht geladen werden.',
    );
    expect(skeleton()).not.toBeInTheDocument();
    expect(screen.queryByText('Noch keine Termine')).not.toBeInTheDocument();
  });

  it('keine Termine: „Ersten Termin anlegen“ öffnet den Dialog', async () => {
    mocks.listEvents.mockResolvedValue([]);
    const page = mount();
    expect(await screen.findByText('Noch keine Termine')).toBeInTheDocument();

    await page.user.click(button('Ersten Termin anlegen'));
    expect(await screen.findByRole('dialog')).toBeInTheDocument();
  });

  it('Filter ohne Treffer: „Filter zurücksetzen“ schaltet alles an, Fokus auf „Neuer Termin“', async () => {
    const statuses = ['TENTATIVE', 'NEGOTIATING', 'CONFIRMED', 'CANCELLED'] as const;
    const types = ['Gig', 'Probe', 'Meeting', 'Sonstiges'] as const;
    const titles = ['Eins', 'Zwei', 'Drei', 'Vier'];
    mocks.listEvents.mockResolvedValue([
      ...titles.map((title, i) => ({
        ...FEST,
        id: i + 1,
        title,
        status: statuses[i],
        event_type: types[i],
      })),
      { ...mockEvent, id: 5, title: 'Gestern' },
    ]);
    const page = mount();
    await screen.findByText('Eins');

    const typeGroup = screen.getByRole('group', { name: 'Typ-Filter' });
    for (const chip of typeGroup.querySelectorAll('button')) await page.user.click(chip);
    const statusGroup = screen.getByRole('group', { name: 'Status-Filter' });
    for (const chip of statusGroup.querySelectorAll('button')) await page.user.click(chip);
    expect(screen.getByText('Keine Termine für diese Filter')).toBeInTheDocument();
    expect(screen.queryByText('Noch keine Termine')).not.toBeInTheDocument();

    await page.user.click(button('Filter zurücksetzen'));
    for (const title of [...titles, 'Gestern']) {
      expect(screen.getByText(title)).toBeInTheDocument();
    }
    expect(button('Neuer Termin')).toHaveFocus();
  });

  it('nur vergangene Termine: gefiltert, Zurücksetzen zeigt sie', async () => {
    mocks.listEvents.mockResolvedValue([mockEvent]);
    const page = mount();
    expect(await screen.findByText('Keine Termine für diese Filter')).toBeInTheDocument();
    expect(screen.queryByText('Noch keine Termine')).not.toBeInTheDocument();

    await page.user.click(button('Filter zurücksetzen'));
    expect(screen.getByText('Bandprobe')).toBeInTheDocument();
  });

  it('alle Termine ausgeblendet: leer, nach „Rückgängig“ wieder die Liste', async () => {
    mount();
    await screen.findByText('Sommerfest');

    await act(async () => {
      expect(await scheduleEventDelete(FEST)).toBe(true);
    });
    expect(screen.getByText('Noch keine Termine')).toBeInTheDocument();

    act(() => {
      expect(undoEventDelete(FEST.id)).toBe(true);
    });
    expect(screen.getByText('Sommerfest')).toBeInTheDocument();
  });

  it('Neuladen nach leerem Stand scheitert: Ladefehler', async () => {
    mocks.listEvents.mockResolvedValue([]);
    const page = mount();
    await screen.findByText('Noch keine Termine');

    mocks.listEvents.mockRejectedValue('kaputt');
    await page.reload();
    expect(screen.getByRole('alert')).toHaveTextContent('Termine konnten nicht geladen werden.');
    expect(screen.queryByText('Noch keine Termine')).not.toBeInTheDocument();
  });

  it('Neuladen nach gefülltem Stand scheitert: die Liste bleibt', async () => {
    const page = mount();
    await screen.findByText('Sommerfest');

    mocks.listEvents.mockRejectedValue('kaputt');
    await page.reload();
    expect(screen.getByText('Sommerfest')).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('Neuladen scheitert, während alles ausgeblendet ist: Ladefehler, „Rückgängig“ zeigt die Liste', async () => {
    const page = mount();
    await screen.findByText('Sommerfest');
    await act(async () => {
      expect(await scheduleEventDelete(FEST)).toBe(true);
    });

    mocks.listEvents.mockRejectedValue('kaputt');
    await page.reload();
    expect(screen.getByRole('alert')).toBeInTheDocument();

    act(() => {
      expect(undoEventDelete(FEST.id)).toBe(true);
    });
    expect(screen.getByText('Sommerfest')).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });
});

describe('Eine Meldung je Fehler', () => {
  const ids = () => vi.mocked(showApiError).mock.calls.map((call) => call[2]?.id);
  const failFollowUps = (text: string) => {
    for (const mock of [
      mocks.listBlockers,
      mocks.listMembers,
      mocks.getEventMembersBatch,
      mocks.getConflictsForEvents,
      mocks.getSendStatusesBatch,
    ]) {
      mock.mockRejectedValue(text);
    }
  };

  /** Je Toast-id bleibt in sonner der zuletzt gemeldete Kontext stehen. */
  const visible = () =>
    new Map(vi.mocked(showApiError).mock.calls.map((call) => [call[2]?.id, call[1]]));

  function deferredRejection(mock: ReturnType<typeof vi.fn>) {
    let reject!: (reason: string) => void;
    mock.mockReturnValue(new Promise((_, rej) => (reject = rej)));
    return (reason: string) =>
      act(() => {
        reject(reason);
        return new Promise<void>((done) => setTimeout(done, 0));
      });
  }

  it.each([
    ['Hauptabfrage zuerst', 'kaputt'],
    ['Teilabfragen zuerst', 'kaputt'],
    ['Hauptabfrage zuerst', 'anders'],
    ['Teilabfragen zuerst', 'anders'],
  ])('%s, Teiltext „%s“: die Hauptmeldung bleibt stehen', async (order, partText) => {
    const mainFirst = order === 'Hauptabfrage zuerst';
    const main = deferredRejection(mocks.listEvents);
    const blockers = deferredRejection(mocks.listBlockers);
    const members = deferredRejection(mocks.listMembers);
    mount();

    if (mainFirst) await main('kaputt');
    await blockers(partText);
    await members(partText);
    if (!mainFirst) await main('kaputt');

    expect(visible().get(loadErrorId('kaputt'))).toBe('Termine konnten nicht geladen werden');
    // Ein anderer Text wird nicht verschluckt.
    expect(visible().size).toBe(partText === 'kaputt' ? 1 : 2);
  });

  it('alle fünf Folgeabfragen mit demselben Text: eine id', async () => {
    failFollowUps('kaputt');
    mount();
    await waitFor(() => expect(showApiError).toHaveBeenCalledTimes(5));
    expect(new Set(ids())).toEqual(new Set([loadErrorId('kaputt')]));
  });

  it('zwei verschiedene Texte: zwei ids', async () => {
    mocks.listBlockers.mockRejectedValue('Sperren weg');
    mocks.listMembers.mockRejectedValue('Mitglieder weg');
    mount();
    await waitFor(() => expect(showApiError).toHaveBeenCalledTimes(2));
    expect(new Set(ids())).toEqual(
      new Set([loadErrorId('Sperren weg'), loadErrorId('Mitglieder weg')]),
    );
  });
});

describe('Statuswechsel', () => {
  const missing = 'Der Termin wurde nicht gefunden. Die Liste wurde neu geladen.';

  async function loadedPage() {
    const { result } = renderHook(() => useEventsPage(), { wrapper: MemoryRouter });
    await waitFor(() => expect(result.current.events).toHaveLength(1));
    mocks.listEvents.mockClear();
    return result;
  }

  it.each(['CANCELLED', 'CONFIRMED'] as const)(
    'fehlender Termin, „%s“: Meldung, kein Dialog, Liste lädt neu',
    async (status) => {
      const result = await loadedPage();

      await act(() => result.current.handleStatusChange(999, status));

      expect(toast.error).toHaveBeenCalledWith(missing);
      expect(result.current.cancelDialogEvent).toBeNull();
      expect(mocks.updateEventStatus).not.toHaveBeenCalled();
      expect(mocks.listEvents).toHaveBeenCalledTimes(1);
    },
  );

  it('fehlender Termin, Neuladen scheitert: nichts von „neu geladen“', async () => {
    const result = await loadedPage();
    mocks.listEvents.mockRejectedValue('kaputt');

    await act(() => result.current.handleStatusChange(999, 'CONFIRMED'));

    expect(toast.error).toHaveBeenCalledTimes(1);
    expect(toast.error).toHaveBeenCalledWith('Der Termin wurde nicht gefunden.');
  });

  it('fehlender Termin: die Meldung kommt erst nach dem Laden', async () => {
    const result = await loadedPage();
    let resolve!: (list: BandEvent[]) => void;
    mocks.listEvents.mockReturnValue(new Promise<BandEvent[]>((res) => (resolve = res)));

    let done!: Promise<void>;
    act(() => {
      done = result.current.handleStatusChange(999, 'CONFIRMED');
    });
    expect(toast.error).not.toHaveBeenCalled();

    await act(async () => {
      resolve([FEST]);
      await done;
    });
    expect(toast.error).toHaveBeenCalledWith(missing);
  });

  it('vorhandener Termin: „Abgesagt“ öffnet nur den Dialog', async () => {
    const result = await loadedPage();

    await act(() => result.current.handleStatusChange(FEST.id, 'CANCELLED'));

    expect(result.current.cancelDialogEvent).toEqual(FEST);
    expect(mocks.updateEventStatus).not.toHaveBeenCalled();
    expect(mocks.listEvents).not.toHaveBeenCalled();
    expect(toast.error).not.toHaveBeenCalled();
  });

  it('vorhandener Termin: anderer Status wird gesetzt und neu geladen', async () => {
    const result = await loadedPage();

    await act(() => result.current.handleStatusChange(FEST.id, 'CONFIRMED'));

    expect(mocks.updateEventStatus).toHaveBeenCalledWith(FEST.id, 'CONFIRMED');
    expect(mocks.listEvents).toHaveBeenCalledTimes(1);
    expect(toast.error).not.toHaveBeenCalled();
  });
});

describe('Filter sagen ihren Zustand', () => {
  it.each([
    ['Status-Filter', 'Option'],
    ['Status-Filter', 'Vertrag'],
    ['Status-Filter', 'Bestätigt'],
    ['Status-Filter', 'Abgesagt'],
    ['Typ-Filter', 'Gig'],
    ['Typ-Filter', 'Probe'],
    ['Typ-Filter', 'Meeting'],
    ['Typ-Filter', 'Sonstiges'],
  ])('%s „%s“: aria-pressed folgt dem Zustand', async (groupName, label) => {
    const page = mount();
    await screen.findByText('Sommerfest');
    const group = screen.getByRole('group', { name: groupName });
    const chip = within(group).getByRole('button', { name: label });

    expect(chip).toHaveAttribute('aria-pressed', 'true');
    await page.user.click(chip);
    expect(chip).toHaveAttribute('aria-pressed', 'false');
  });

  it('„Vergangene anzeigen“: aria-pressed folgt dem Zustand', async () => {
    const page = mount();
    await screen.findByText('Sommerfest');
    const toggle = button('Vergangene anzeigen');

    expect(toggle).toHaveAttribute('aria-pressed', 'false');
    await page.user.click(toggle);
    expect(toggle).toHaveAttribute('aria-pressed', 'true');
  });
});

describe('Termin fehlt in der Datenbank, steht aber noch in der Liste', () => {
  const GONE = 'Der Termin wurde nicht gefunden. Die Liste wurde neu geladen.';
  const DB_ERROR = 'Database error: no rows returned by a query';
  const dialogTitle = () => screen.queryByText('Termin absagen?');

  /**
   * Wählt den Status am Badge der Terminzeile (die Filterchips tragen dieselben Namen).
   * `elsewhere` ändert die Datenbank, nachdem die Liste geladen ist.
   */
  async function chooseStatus(next: string, elsewhere?: () => void) {
    const page = mount();
    await screen.findByText('Sommerfest');
    elsewhere?.();
    const badge = screen
      .getAllByRole('button', { name: 'Option' })
      .find((b) => b.querySelector('svg'));
    await page.user.click(badge!);
    await page.user.click(await screen.findByRole('menuitem', { name: next }));
    return page;
  }
  const deleted = () => mocks.listEvents.mockResolvedValue([]);

  it('Statuswechsel: D-24-Meldung statt Datenbankfehler, Zeile verschwindet', async () => {
    mocks.updateEventStatus.mockRejectedValue(DB_ERROR);
    await chooseStatus('Bestätigt', deleted);

    await waitFor(() => expect(toast.error).toHaveBeenCalledWith(GONE));
    expect(screen.queryByText('Sommerfest')).not.toBeInTheDocument();
    expect(showApiError).not.toHaveBeenCalled();
  });

  it('Statuswechsel scheitert, Termin noch da: der echte Fehler', async () => {
    mocks.updateEventStatus.mockRejectedValue(DB_ERROR);
    await chooseStatus('Bestätigt');

    await waitFor(() =>
      expect(showApiError).toHaveBeenCalledWith(DB_ERROR, 'Status konnte nicht geändert werden'),
    );
    expect(mocks.listEvents).toHaveBeenCalledTimes(2);
    expect(toast.error).not.toHaveBeenCalled();
  });

  it('Statuswechsel und Neuladen scheitern: der echte Fehler, keine D-24-Meldung', async () => {
    mocks.updateEventStatus.mockRejectedValue(DB_ERROR);
    await chooseStatus('Bestätigt', () => mocks.listEvents.mockRejectedValue('offline'));

    await waitFor(() =>
      expect(showApiError).toHaveBeenCalledWith(DB_ERROR, 'Status konnte nicht geändert werden'),
    );
    expect(toast.error).not.toHaveBeenCalled();
    expect(screen.getByText('Sommerfest')).toBeInTheDocument();
  });

  it.each([
    ['Absagen, E-Mail jetzt nicht', mocks.updateEventStatus],
    ['Absagen und E-Mail senden', mocks.sendEventCancel],
  ])('„%s“: D-24-Meldung, der Dialog schließt', async (name, call) => {
    call.mockRejectedValue(DB_ERROR);
    const page = await chooseStatus('Abgesagt');
    deleted();
    await page.user.click(await screen.findByRole('button', { name }));

    await waitFor(() => expect(dialogTitle()).not.toBeInTheDocument());
    expect(toast.error).toHaveBeenCalledTimes(1);
    expect(toast.error).toHaveBeenCalledWith(GONE);
    expect(showApiError).not.toHaveBeenCalled();
  });

  it('Absage scheitert, Termin noch da: der Dialog bleibt mit dem echten Fehler', async () => {
    mocks.updateEventStatus.mockRejectedValue(DB_ERROR);
    const page = await chooseStatus('Abgesagt');
    await page.user.click(
      await screen.findByRole('button', { name: 'Absagen, E-Mail jetzt nicht' }),
    );

    await waitFor(() =>
      expect(showApiError).toHaveBeenCalledWith(DB_ERROR, 'Termin konnte nicht abgesagt werden'),
    );
    expect(dialogTitle()).toBeInTheDocument();
    expect(toast.error).not.toHaveBeenCalled();
  });
});
