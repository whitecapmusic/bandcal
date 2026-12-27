import { describe, it, expect, vi, beforeEach } from 'vitest';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import Events from '@/routes/Events';
import Members from '@/routes/Members';
import Dashboard from '@/routes/Dashboard';
import { ImportTab } from '@/components/icloud/ImportTab';
import { mockEvent, mockMember, mockSettings } from '@/__tests__/fixtures/fixtures';
import type { BandEvent, Member } from '@/lib/api';

// Scheitert das erste Laden, ist „leer“ nicht bekannt: Fehlerhinweis mit „Erneut
// versuchen“ statt Leertext. Spätere Fehler lassen den geladenen Stand stehen.

const sync = vi.hoisted(() => ({ on: false }));
const mockListEvents = vi.fn();
const mockListMembers = vi.fn();
const mockListFeeds = vi.fn();
const mockListIcloud = vi.fn();

vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing: sync.on, caldavSyncError: null }),
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: () => Promise.resolve(() => undefined) }));
vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), info: vi.fn() },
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
      listEvents: () => mockListEvents() as Promise<unknown>,
      listMembers: () => mockListMembers() as Promise<unknown>,
      listMemberFeeds: () => mockListFeeds() as Promise<unknown>,
      listBlockers: () => Promise.resolve([]),
      getEventMembersBatch: () => Promise.resolve({}),
      getConflictsForEvents: () => Promise.resolve([]),
      getSendStatusesBatch: () => Promise.resolve({}),
      getDashboardStats: () =>
        Promise.resolve({ total: 1, options: 1, negotiating: 0, confirmed: 0, cancelled: 0 }),
      getSettings: () => Promise.resolve({ ...mockSettings, caldav_connected: 1 }),
      listIcloudEvents: () => mockListIcloud() as Promise<unknown>,
      checkIcloudChanges: () => Promise.resolve([]),
    },
  };
});

const FEST: BandEvent = {
  ...mockEvent,
  title: 'Sommerfest',
  start_at: '2099-06-01T18:00:00.000Z',
  end_at: '2099-06-01T22:00:00.000Z',
};

const retry = () => screen.getByRole('button', { name: 'Erneut versuchen' });
const button = (name: string) => screen.getByRole('button', { name });

function mount(node: () => React.ReactElement) {
  const user = userEvent.setup();
  const tree = () => <MemoryRouter>{node()}</MemoryRouter>;
  const { rerender } = render(tree());
  return {
    user,
    startSync() {
      sync.on = true;
      rerender(tree());
    },
    async endSync() {
      sync.on = false;
      rerender(tree());
      const since = Date.now();
      await waitFor(() => expect(Date.now() - since).toBeGreaterThan(150));
    },
  };
}

beforeEach(() => {
  vi.clearAllMocks();
  sync.on = false;
  mockListEvents.mockResolvedValue([FEST]);
  mockListMembers.mockResolvedValue([mockMember]);
  mockListFeeds.mockResolvedValue([]);
  mockListIcloud.mockResolvedValue([]);
});

describe('Terminliste', () => {
  it('erstes Laden scheitert: Hinweis statt Leertext, „Erneut versuchen“ lädt', async () => {
    mockListEvents.mockRejectedValue('kaputt');
    const page = mount(() => <Events />);
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Termine konnten nicht geladen werden.',
    );
    expect(screen.queryByText('Keine Termine gefunden')).not.toBeInTheDocument();

    await page.user.click(retry());
    expect(retry()).toHaveFocus();

    mockListEvents.mockResolvedValue([FEST]);
    await page.user.click(retry());
    expect(await screen.findByText('Sommerfest')).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    await waitFor(() => expect(button('Neuer Termin')).toHaveFocus());
  });

  it('auch der Kalender zeigt den Hinweis, ein Sync räumt ihn weg', async () => {
    mockListEvents.mockRejectedValue('kaputt');
    const page = mount(() => <Events defaultView="calendar" />);
    expect(await screen.findByRole('alert')).toBeInTheDocument();

    mockListEvents.mockResolvedValue([FEST]);
    page.startSync();
    await page.endSync();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('ein späterer Fehler lässt die Termine stehen', async () => {
    const page = mount(() => <Events />);
    await screen.findByText('Sommerfest');
    mockListEvents.mockRejectedValue('kaputt');
    page.startSync();
    await page.endSync();
    expect(screen.getByText('Sommerfest')).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });
});

describe('Mitgliedertabelle', () => {
  it('erstes Laden scheitert: Hinweis statt Leertext, „Erneut versuchen“ lädt', async () => {
    mockListMembers.mockRejectedValue('kaputt');
    const page = mount(() => <Members />);
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Mitglieder konnten nicht geladen werden.',
    );
    expect(screen.queryByText('Keine Mitglieder gefunden')).not.toBeInTheDocument();

    mockListMembers.mockResolvedValue([mockMember]);
    await page.user.click(retry());
    expect(await screen.findByText('Max Mustermann')).toBeInTheDocument();
    await waitFor(() => expect(button('Mitglied hinzufügen')).toHaveFocus());
  });

  it('ein späterer Fehler lässt Mitglieder und Feed-Stand stehen', async () => {
    mockListFeeds.mockResolvedValue([{ id: 1, enabled: 1, last_error: null }]);
    const page = mount(() => <Members />);
    await screen.findByText('Feed aktiv', { exact: false });

    mockListFeeds.mockRejectedValue('kaputt');
    page.startSync();
    await page.endSync();
    expect(screen.getByText('Feed aktiv', { exact: false })).toBeInTheDocument();

    mockListMembers.mockRejectedValue('kaputt');
    page.startSync();
    await page.endSync();
    expect(screen.getByText('Max Mustermann')).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('eine vom Sync überholte erste Antwort wird verworfen', async () => {
    let first!: (list: Member[]) => void;
    mockListMembers.mockReturnValueOnce(new Promise((r) => (first = r)));
    sync.on = true;
    const page = mount(() => <Members />);
    await page.endSync();
    await act(async () => {
      first([{ ...mockMember, name: 'Veraltet' }]);
      await Promise.resolve();
    });
    expect(screen.getByText('Max Mustermann')).toBeInTheDocument();
    expect(screen.queryByText('Veraltet')).not.toBeInTheDocument();
  });
});

describe('iCloud-Import und Dashboard', () => {
  it('Import: erstes Laden scheitert: Hinweis statt „nicht verbunden“', async () => {
    mockListIcloud.mockRejectedValue('kaputt');
    const page = mount(() => <ImportTab {...importProps} />);
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'iCloud-Termine konnten nicht geladen werden.',
    );

    mockListIcloud.mockResolvedValue([]);
    await page.user.click(retry());
    await waitFor(() => expect(screen.queryByRole('alert')).not.toBeInTheDocument());
  });

  it('Dashboard: erstes Laden scheitert: Hinweis statt „Keine bevorstehenden Termine“', async () => {
    mockListEvents.mockRejectedValue('kaputt');
    const page = mount(() => <Dashboard />);
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Termine konnten nicht geladen werden.',
    );
    expect(screen.queryByText('Keine bevorstehenden Termine.')).not.toBeInTheDocument();

    mockListEvents.mockResolvedValue([FEST]);
    await page.user.click(retry());
    expect(await screen.findByText('Sommerfest')).toBeInTheDocument();
    await waitFor(() => expect(button('Neuer Termin')).toHaveFocus());
  });
});

const importProps = {
  onForwardSingle: () => undefined,
  onForwardBatch: () => undefined,
  getFocusFallback: () => null,
};
