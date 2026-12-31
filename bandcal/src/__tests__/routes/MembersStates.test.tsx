import { describe, it, expect, vi, beforeEach } from 'vitest';
import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import Members from '@/routes/Members';
import { showApiError } from '@/lib/errors';
import { mockMember, mockMemberManager } from '@/__tests__/fixtures/fixtures';
import type { Member } from '@/lib/api';

// UX-10, UX-11, UX-16: Die Mitgliederseite unterscheidet „lädt“, „leer“, „gefiltert“
// und „Fehler“ (D-19, D-21, D-22) und fasst gleiche Ladefehler zusammen (D-23).

const sync = vi.hoisted(() => ({ on: false }));
const mockListMembers = vi.fn();
const mockListFeeds = vi.fn();
const mockCreateMember = vi.fn();

vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing: sync.on }),
}));
vi.mock('sonner', () => ({ toast: { error: vi.fn(), success: vi.fn(), custom: vi.fn() } }));
vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      listMembers: () => mockListMembers() as Promise<unknown>,
      listMemberFeeds: (id: number) => mockListFeeds(id) as Promise<unknown>,
      createMember: () => mockCreateMember() as Promise<unknown>,
    },
  };
});

const THREE: Member[] = [
  mockMember,
  mockMemberManager,
  { ...mockMember, id: 3, name: 'Cem', email: 'cem@testband.de' },
];

const LOAD_ERROR = 'Mitglieder konnten nicht geladen werden.';

const button = (name: string) => screen.getByRole('button', { name });
const skeleton = () => screen.queryByRole('status', { name: 'Mitglieder werden geladen' });
const search = () => screen.getByPlaceholderText('Suchen...');

function mount() {
  const user = userEvent.setup();
  const { rerender } = render(<Members />);
  return {
    user,
    /** Ein Sync beginnt und endet, danach lädt die Seite neu. */
    async syncOnce() {
      sync.on = true;
      rerender(<Members />);
      sync.on = false;
      rerender(<Members />);
      const since = Date.now();
      await waitFor(() => expect(Date.now() - since).toBeGreaterThan(150));
    },
  };
}

beforeEach(() => {
  vi.clearAllMocks();
  sync.on = false;
  mockListMembers.mockResolvedValue([mockMember]);
  mockListFeeds.mockResolvedValue([]);
  mockCreateMember.mockResolvedValue(mockMember);
});

describe('Members: Ladezustand (D-19)', () => {
  it('Skelett nur beim ersten Laden, nie Leertext oder Tabelle daneben', async () => {
    let first!: (list: Member[]) => void;
    mockListMembers.mockReturnValueOnce(new Promise((r) => (first = r)));
    const page = mount();

    expect(skeleton()).toBeInTheDocument();
    expect(screen.queryByRole('table')).not.toBeInTheDocument();
    expect(screen.queryByText('Noch keine Mitglieder')).not.toBeInTheDocument();

    await act(async () => {
      first([mockMember]);
      await Promise.resolve();
    });
    expect(skeleton()).not.toBeInTheDocument();
    expect(screen.getByRole('table')).toBeInTheDocument();

    mockListMembers.mockReturnValueOnce(new Promise(() => undefined));
    await page.syncOnce();
    expect(mockListMembers).toHaveBeenCalledTimes(2);
    expect(skeleton()).not.toBeInTheDocument();
    expect(screen.getByText('Max Mustermann')).toBeInTheDocument();
  });
});

describe('Members: leer und gefiltert (D-21)', () => {
  it('ohne Mitglieder: „Erstes Mitglied anlegen“ öffnet den Dialog', async () => {
    mockListMembers.mockResolvedValue([]);
    const page = mount();

    expect(await screen.findByText('Noch keine Mitglieder')).toBeInTheDocument();
    expect(screen.queryByRole('table')).not.toBeInTheDocument();

    await page.user.click(button('Erstes Mitglied anlegen'));
    expect(screen.getByRole('dialog')).toBeInTheDocument();
  });

  it('nach dem ersten Speichern fällt der Fokus nicht auf body', async () => {
    let reload!: (list: Member[]) => void;
    mockListMembers.mockResolvedValueOnce([]).mockReturnValueOnce(new Promise((r) => (reload = r)));
    const page = mount();

    await page.user.click(await screen.findByRole('button', { name: 'Erstes Mitglied anlegen' }));
    const dialog = within(screen.getByRole('dialog'));
    await page.user.type(dialog.getByPlaceholderText('Vollständiger Name'), 'Max Mustermann');
    await page.user.type(dialog.getByPlaceholderText('name@beispiel.de'), 'max@testband.de');
    await page.user.click(dialog.getByRole('button', { name: 'Speichern' }));

    // Langsames Neuladen: Der Leer-Knopf steht noch, wenn der Dialog schließt. Der Fokus
    // darf trotzdem nicht auf ihm landen, denn er verschwindet mit dem neuen Mitglied.
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    await waitFor(() => expect(button('Mitglied hinzufügen')).toHaveFocus());
    expect(button('Erstes Mitglied anlegen')).toBeInTheDocument();
    await act(async () => {
      reload([mockMember]);
      await Promise.resolve();
    });
    expect(screen.getByText('Max Mustermann')).toBeInTheDocument();
    await waitFor(() => expect(button('Mitglied hinzufügen')).toHaveFocus());
  });

  it('Suche und Rolle ohne Treffer: „Filter zurücksetzen“ zeigt die Zeile wieder', async () => {
    const page = mount();
    await screen.findByText('Max Mustermann');

    await page.user.click(button('Crew'));
    await page.user.type(search(), 'xyz');
    expect(screen.getByText('Keine Mitglieder für diese Filter')).toBeInTheDocument();
    expect(screen.queryByText('Noch keine Mitglieder')).not.toBeInTheDocument();

    await page.user.click(button('Filter zurücksetzen'));
    expect(search()).toHaveValue('');
    expect(search()).toHaveFocus();
    // Die Zeile ist zurück, also ist auch die Rolle wieder „Alle“.
    expect(screen.getByText('Max Mustermann')).toBeInTheDocument();
  });
});

describe('Members: Ladefehler statt Leertext (D-22)', () => {
  it('Neuladen nach leerem Stand zeigt den Fehler, nach gefülltem bleibt die Tabelle', async () => {
    mockListMembers.mockResolvedValue([]);
    const page = mount();
    await screen.findByText('Noch keine Mitglieder');

    mockListMembers.mockRejectedValue('kaputt');
    await page.syncOnce();
    expect(screen.getByRole('alert')).toHaveTextContent(LOAD_ERROR);
    expect(screen.queryByText('Noch keine Mitglieder')).not.toBeInTheDocument();
    expect(showApiError).toHaveBeenLastCalledWith(
      'kaputt',
      'Mitglieder konnten nicht geladen werden',
      { id: 'load:kaputt' },
    );

    mockListMembers.mockResolvedValue([mockMember]);
    await page.user.click(button('Erneut versuchen'));
    expect(await screen.findByText('Max Mustermann')).toBeInTheDocument();

    mockListMembers.mockRejectedValue('kaputt');
    await page.syncOnce();
    expect(screen.getByText('Max Mustermann')).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });
});

describe('Members: eine Meldung je Fehler (D-23)', () => {
  it('gleiche Feed-Fehler tragen dieselbe id und nennen kein Mitglied', async () => {
    mockListMembers.mockResolvedValue(THREE);
    mockListFeeds.mockRejectedValue('kaputt');
    mount();

    await waitFor(() => expect(showApiError).toHaveBeenCalledTimes(3));
    for (const call of vi.mocked(showApiError).mock.calls) {
      expect(call).toEqual(['kaputt', 'Feeds konnten nicht geladen werden', { id: 'load:kaputt' }]);
    }
  });

  it('verschiedene Feed-Fehler tragen verschiedene ids', async () => {
    mockListMembers.mockResolvedValue(THREE);
    mockListFeeds.mockRejectedValue('zwei').mockRejectedValueOnce('eins');
    mount();

    await waitFor(() => expect(showApiError).toHaveBeenCalledTimes(3));
    const ids = vi.mocked(showApiError).mock.calls.map((call) => call[2]?.id);
    expect(new Set(ids)).toEqual(new Set(['load:eins', 'load:zwei']));
  });
});
