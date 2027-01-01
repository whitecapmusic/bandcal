/**
 * D-09 an der ganzen Seite mit echtem Toaster: Löschen aus Liste und Popup, dann „Rückgängig“.
 * Ersetzt ist nur die IPC-Grenze, damit die Zeilen unverändert durch `api.ts` laufen müssen.
 */
import { describe, it, expect, vi, beforeAll, beforeEach, afterEach } from 'vitest';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { mockIPC } from '@tauri-apps/api/mocks';
import { MemoryRouter } from 'react-router';
import { Toaster, toast } from 'sonner';
import Sperrtermine from '@/routes/Sperrtermine';

vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing: false, triggerFullSync: vi.fn(() => Promise.resolve()) }),
}));

interface Row {
  id: number;
  member_id: number;
  start_at: string;
  end_at: string;
  title: string;
  note: string | null;
  all_day: number;
  feed_uid: string | null;
  source: string;
  created_at: string;
  recurrence_group_id: string | null;
  manager_notes: string | null;
  feed_id: number | null;
  last_seen_sync: string | null;
}

function row(id: number, memberId: number, day: string, title: string, group?: string): Row {
  return {
    id,
    member_id: memberId,
    start_at: `${day}T00:00:00.000Z`,
    end_at: `${day}T23:59:59.000Z`,
    title,
    note: `Notiz ${id}`,
    all_day: 1,
    feed_uid: null,
    source: 'manual',
    created_at: '2026-01-02T03:04:05.000Z',
    recurrence_group_id: group ?? null,
    manager_notes: `Intern ${id}`,
    feed_id: null,
    last_seen_sync: null,
  };
}

const ZAHNARZT = row(1, 1, '2026-06-20', 'Zahnarzt');
const URLAUB = row(2, 2, '2026-06-22', 'Urlaub');
const SERIE = [
  row(11, 1, '2026-06-17', 'Unterricht', 'r1'),
  row(12, 1, '2026-06-24', 'Unterricht', 'r1'),
  row(13, 1, '2026-07-01', 'Unterricht', 'r1'),
];

/** Serie beider Mitglieder, Bens Zeile in der Mitte. */
const SERIE_BEIDE = [
  row(11, 1, '2026-06-17', 'Unterricht', 'r1'),
  row(12, 2, '2026-06-24', 'Unterricht', 'r1'),
  row(13, 1, '2026-07-01', 'Unterricht', 'r1'),
];

const SERIES_ALL_MEMBERS = 'Für alle Mitglieder löschen';

const MEMBER_GONE =
  'Das Mitglied gibt es nicht mehr. Der Sperrtermin lässt sich nicht wiederherstellen.';

const backend = {
  rows: [] as Row[],
  members: [] as { id: number; name: string }[],
  /** Mitglieder, die zusammen mit dem Löschen aus `list_members` verschwinden. */
  removedOnDelete: [] as number[],
  seriesScope: { thisMemberCount: 3, totalCount: 3, memberCount: 1 },
  /** Ersetzt die Rückgabe von restore_blockers. */
  restoreResult: null as { restored: number; skippedMemberIds: number[] } | null,
  /** Argumente jedes restore_blockers-Aufrufs. */
  restores: [] as unknown[],
  lists: 0,
  restoreError: null as string | null,
  deleteError: null as string | null,
  /** Ersetzt die Rückgabe von delete_blocker, die Zeilen verschwinden trotzdem. */
  deleteResult: undefined as unknown,
};

function installBackend() {
  mockIPC((cmd, payload) => {
    const args = (payload ?? {}) as Record<string, unknown>;
    switch (cmd) {
      case 'list_members':
        return backend.members.map(({ id, name }) => ({
          id,
          name,
          email: `${name.toLowerCase()}@test.local`,
          role: 'Musiker',
          instrument: null,
          tags: '[]',
          active: 1,
          created_at: '2026-01-01T00:00:00.000Z',
          updated_at: '2026-01-01T00:00:00.000Z',
        }));
      case 'list_events':
        return [];
      case 'list_blockers':
        backend.lists += 1;
        return backend.rows
          .filter((r) => args.memberId === undefined || r.member_id === args.memberId)
          .map((r) => ({ ...r, deletable: 1 }));
      case 'get_blocker_series_scope':
        return backend.seriesScope;
      case 'delete_blocker': {
        // Tauri lehnt mit einem String ab, nicht mit einem Error.
        // eslint-disable-next-line @typescript-eslint/only-throw-error
        if (backend.deleteError) throw backend.deleteError;
        const target = backend.rows.find((r) => r.id === args.id)!;
        const gone = backend.rows.filter((r) =>
          args.deleteSeries
            ? r.recurrence_group_id === target.recurrence_group_id
            : r.id === target.id,
        );
        backend.rows = backend.rows.filter((r) => !gone.includes(r));
        backend.members = backend.members.filter((m) => !backend.removedOnDelete.includes(m.id));
        return backend.deleteResult === undefined ? gone : backend.deleteResult;
      }
      case 'restore_blockers': {
        backend.restores.push(args);
        // eslint-disable-next-line @typescript-eslint/only-throw-error
        if (backend.restoreError) throw backend.restoreError;
        const rows = args.rows as Row[];
        const result = backend.restoreResult ?? { restored: rows.length, skippedMemberIds: [] };
        backend.rows = [
          ...backend.rows,
          ...rows.filter((r) => !result.skippedMemberIds.includes(r.member_id)),
        ];
        return result;
      }
      default:
        return null;
    }
  });
}

beforeAll(() => {
  if (typeof globalThis.ResizeObserver === 'undefined') {
    globalThis.ResizeObserver = class {
      observe() {}
      unobserve() {}
      disconnect() {}
    };
  }
  Element.prototype.scrollIntoView = () => {};
});

beforeEach(() => {
  // Nur Date einfrieren, Timer bleiben echt.
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-06-15T12:00:00'));
  backend.rows = [ZAHNARZT, URLAUB];
  backend.members = [
    { id: 1, name: 'Anna' },
    { id: 2, name: 'Ben' },
  ];
  backend.removedOnDelete = [];
  backend.seriesScope = { thisMemberCount: 3, totalCount: 3, memberCount: 1 };
  backend.restoreResult = null;
  backend.restores = [];
  backend.lists = 0;
  backend.restoreError = null;
  backend.deleteError = null;
  backend.deleteResult = undefined;
  installBackend();
  render(<Toaster />);
});

afterEach(() => {
  act(() => {
    toast.dismiss();
  });
  vi.useRealTimers();
});

/** Die Listenspalte rechts, ohne die Balken des Kalenders. */
function list(): HTMLElement {
  return screen.getByRole('combobox', { name: 'Mitglied filtern' }).parentElement!.parentElement!;
}

const inList = (title: string) => within(list()).queryAllByText(title);

async function renderPage() {
  const view = render(
    <MemoryRouter>
      <Sperrtermine />
    </MemoryRouter>,
  );
  await waitFor(() => expect(inList('Urlaub')).toHaveLength(1));
  return view;
}

async function deleteFromList(title: string, choice = 'Löschen') {
  fireEvent.click(within(list()).getAllByRole('button', { name: new RegExp(title) })[0]);
  fireEvent.click(within(list()).getByRole('button', { name: 'Löschen' }));
  const dialog = await screen.findByRole('alertdialog');
  fireEvent.click(within(dialog).getByRole('button', { name: choice }));
}

async function deleteFromPopup(title: string, series?: string) {
  fireEvent.click(screen.getAllByTitle(title)[0]);
  const popup = await screen.findByRole('dialog', { name: `Sperre: ${title}` });
  fireEvent.click(within(popup).getByRole('button', { name: 'Löschen' }));
  if (series) {
    const dialog = await screen.findByRole('alertdialog');
    fireEvent.click(within(dialog).getByRole('button', { name: series }));
  }
}

const undoButton = () => screen.findByRole('button', { name: 'Rückgängig' });

const SERIES_ALL = 'Alle Wiederholungen (nur dieses Mitglied)';

/** Namen im Mitgliederfilter der Liste. */
const filterNames = () =>
  within(screen.getByRole('combobox', { name: 'Mitglied filtern' }))
    .getAllByRole('option')
    .map((option) => option.textContent);

describe.each([
  [
    'Liste',
    (title: string) => deleteFromList(title),
    () => deleteFromList('Unterricht', SERIES_ALL),
    () => deleteFromList('Unterricht', SERIES_ALL_MEMBERS),
  ],
  [
    'Popup',
    (title: string) => deleteFromPopup(title),
    () => deleteFromPopup('Unterricht', SERIES_ALL),
    () => deleteFromPopup('Unterricht', SERIES_ALL_MEMBERS),
  ],
])('Sperrtermine: Rückgängig aus %s', (_name, removeOne, removeSeries, removeForAll) => {
  it('names the member that is gone and counts only what came back', async () => {
    backend.rows = [...SERIE_BEIDE, URLAUB];
    backend.seriesScope = { thisMemberCount: 2, totalCount: 3, memberCount: 2 };
    backend.removedOnDelete = [2];
    backend.restoreResult = { restored: 2, skippedMemberIds: [2] };
    const warning = vi.spyOn(toast, 'warning');
    await renderPage();

    await removeForAll();
    const undo = await undoButton();
    // Das Mitglied ist schon aus der geladenen Liste verschwunden, bevor „Rückgängig“ kommt.
    await waitFor(() => expect(filterNames()).not.toContain('Ben'));

    fireEvent.click(undo);

    expect(await screen.findByText('2 von 3 Sperrterminen wiederhergestellt')).toBeInTheDocument();
    expect(
      screen.getByText('Übersprungen: Ben. Das Mitglied gibt es nicht mehr.'),
    ).toBeInTheDocument();
    expect(warning).toHaveBeenCalledWith(
      '2 von 3 Sperrterminen wiederhergestellt',
      expect.objectContaining({ duration: Infinity }),
    );
    expect(screen.queryByText('3 Sperrtermine wiederhergestellt')).toBeNull();
    await waitFor(() => expect(inList('Unterricht')).toHaveLength(2));
    expect(backend.restores).toEqual([{ rows: SERIE_BEIDE }]);
    warning.mockRestore();
  });

  it('takes the number from the result, not from the deleted rows', async () => {
    backend.rows = [...SERIE, URLAUB];
    backend.restoreResult = { restored: 2, skippedMemberIds: [] };
    await renderPage();

    await removeSeries();
    fireEvent.click(await undoButton());

    expect(await screen.findByText('2 Sperrtermine wiederhergestellt')).toBeInTheDocument();
    expect(screen.queryByText('3 Sperrtermine wiederhergestellt')).toBeNull();
  });

  it('restores exactly the deleted row and shows it again', async () => {
    await renderPage();

    await removeOne('Zahnarzt');
    expect(await screen.findByText('Sperrtermin gelöscht')).toBeInTheDocument();
    expect(
      screen.getByText('Mit Alt+T erreichst du die Meldung per Tastatur.'),
    ).toBeInTheDocument();
    await waitFor(() => expect(inList('Zahnarzt')).toHaveLength(0));

    fireEvent.click(await undoButton());

    expect(await screen.findByText('Sperrtermin wiederhergestellt')).toBeInTheDocument();
    await waitFor(() => expect(inList('Zahnarzt')).toHaveLength(1));
    expect(backend.restores).toEqual([{ rows: [ZAHNARZT] }]);
  });

  it('restores a whole series with one click', async () => {
    backend.rows = [...SERIE, URLAUB];
    await renderPage();

    await removeSeries();
    expect(await screen.findByText('3 Sperrtermine gelöscht')).toBeInTheDocument();
    await waitFor(() => expect(inList('Unterricht')).toHaveLength(0));

    fireEvent.click(await undoButton());

    expect(await screen.findByText('3 Sperrtermine wiederhergestellt')).toBeInTheDocument();
    await waitFor(() => expect(inList('Unterricht')).toHaveLength(3));
    expect(backend.restores).toEqual([{ rows: SERIE }]);
  });

  it('reloads with the filter that is selected at the time of the undo', async () => {
    await renderPage();

    await removeOne('Zahnarzt');
    const undo = await undoButton();
    fireEvent.change(screen.getByRole('combobox', { name: 'Mitglied filtern' }), {
      target: { value: '2' },
    });
    await waitFor(() => expect(within(list()).getByText('1 Eintrag')).toBeInTheDocument());

    const before = backend.lists;
    fireEvent.click(undo);
    await screen.findByText('Sperrtermin wiederhergestellt');
    await waitFor(() => expect(backend.lists).toBeGreaterThan(before));
    await act(() => new Promise<void>((resolve) => setTimeout(resolve, 20)));

    expect(inList('Zahnarzt')).toHaveLength(0);
    expect(inList('Urlaub')).toHaveLength(1);
  });

  it('shows the row on a page that was mounted again before the undo', async () => {
    const first = await renderPage();
    await removeOne('Zahnarzt');
    const undo = await undoButton();
    first.unmount();
    await renderPage();

    fireEvent.click(undo);

    await waitFor(() => expect(inList('Zahnarzt')).toHaveLength(1));
  });
});

describe('Sperrtermine: Rückgängig, Randfälle', () => {
  it('keeps two deletions apart, each undo restores only its own row', async () => {
    await renderPage();

    await deleteFromList('Zahnarzt');
    await waitFor(() => expect(inList('Zahnarzt')).toHaveLength(0));
    await deleteFromList('Urlaub');
    await waitFor(() =>
      expect(screen.getAllByRole('button', { name: 'Rückgängig' })).toHaveLength(2),
    );

    const [first, second] = screen.getAllByRole('button', { name: 'Rückgängig' });
    fireEvent.click(first);
    fireEvent.click(second);

    await waitFor(() => expect(backend.restores).toHaveLength(2));
    expect(backend.restores).toEqual(
      expect.arrayContaining([{ rows: [ZAHNARZT] }, { rows: [URLAUB] }]),
    );
  });

  it('offers the undo for 10 s and keeps it clickable over dialogs (G9)', async () => {
    const success = vi.spyOn(toast, 'success');
    await renderPage();

    await deleteFromList('Zahnarzt');
    await undoButton();

    expect(success).toHaveBeenCalledWith(
      'Sperrtermin gelöscht',
      expect.objectContaining({ duration: 10_000, className: 'pointer-events-auto' }),
    );
    success.mockRestore();
  });

  it('calls restore_blockers once on a double click', async () => {
    await renderPage();
    await deleteFromList('Zahnarzt');

    const undo = await undoButton();
    fireEvent.click(undo);
    fireEvent.click(undo);

    await screen.findByText('Sperrtermin wiederhergestellt');
    expect(backend.restores).toHaveLength(1);
  });

  it('shows the backend reason directly and reloads when the restore is rejected', async () => {
    backend.restoreError = MEMBER_GONE;
    await renderPage();
    await deleteFromList('Zahnarzt');
    const undo = await undoButton();
    const before = backend.lists;

    fireEvent.click(undo);

    expect(await screen.findByText(MEMBER_GONE)).toBeInTheDocument();
    await waitFor(() => expect(backend.lists).toBeGreaterThan(before));
    expect(screen.queryByText('Sperrtermin wiederhergestellt')).toBeNull();
  });

  it('names every skipped member and uses the plural', async () => {
    backend.members.push({ id: 3, name: 'Cleo' });
    const cleo = row(14, 3, '2026-07-08', 'Unterricht', 'r1');
    backend.rows = [...SERIE_BEIDE.slice(0, 2), cleo, URLAUB];
    backend.seriesScope = { thisMemberCount: 1, totalCount: 3, memberCount: 3 };
    backend.removedOnDelete = [2, 3];
    backend.restoreResult = { restored: 1, skippedMemberIds: [2, 3] };
    await renderPage();

    await deleteFromList('Unterricht', SERIES_ALL_MEMBERS);
    fireEvent.click(await undoButton());

    expect(await screen.findByText('1 von 3 Sperrterminen wiederhergestellt')).toBeInTheDocument();
    expect(
      screen.getByText('Übersprungen: Ben, Cleo. Diese Mitglieder gibt es nicht mehr.'),
    ).toBeInTheDocument();
  });

  it('calls a member it has no name for a deleted member', async () => {
    backend.rows = [...SERIE, URLAUB];
    backend.restoreResult = { restored: 2, skippedMemberIds: [99] };
    await renderPage();

    await deleteFromList('Unterricht', SERIES_ALL);
    fireEvent.click(await undoButton());

    expect(
      await screen.findByText(
        'Übersprungen: ein gelöschtes Mitglied. Das Mitglied gibt es nicht mehr.',
      ),
    ).toBeInTheDocument();
    expect(screen.queryByText(/undefined/)).toBeNull();
  });

  it('claims no success when every member is gone, but still reloads', async () => {
    backend.rows = [...SERIE, URLAUB];
    backend.restoreError = MEMBER_GONE;
    const success = vi.spyOn(toast, 'success');
    const warning = vi.spyOn(toast, 'warning');
    await renderPage();

    await deleteFromList('Unterricht', SERIES_ALL);
    const undo = await undoButton();
    await waitFor(() => expect(inList('Unterricht')).toHaveLength(0));
    const before = backend.lists;

    fireEvent.click(undo);

    expect(await screen.findByText(MEMBER_GONE)).toBeInTheDocument();
    await waitFor(() => expect(backend.lists).toBeGreaterThan(before));
    // Nur die Meldung zum Löschen, keine zum Wiederherstellen.
    expect(success.mock.calls.map(([message]) => message)).toEqual(['3 Sperrtermine gelöscht']);
    expect(warning).not.toHaveBeenCalled();
    success.mockRestore();
    warning.mockRestore();
  });

  it.each([[[]], [null]])('confirms without undo when delete returns %j', async (result) => {
    backend.deleteResult = result;
    await renderPage();

    await deleteFromList('Zahnarzt');

    expect(await screen.findByText('Sperrtermin gelöscht')).toBeInTheDocument();
    await waitFor(() => expect(inList('Zahnarzt')).toHaveLength(0));
    expect(screen.queryByRole('button', { name: 'Rückgängig' })).toBeNull();
  });

  it.each([
    ['Liste', () => deleteFromList('Zahnarzt')],
    ['Popup', () => deleteFromPopup('Zahnarzt')],
  ])('shows an error and no success when delete fails (%s)', async (_name, remove) => {
    backend.deleteError = 'Gesperrt';
    await renderPage();

    await remove();

    expect(await screen.findByText('Blocker konnte nicht gelöscht werden: Gesperrt')).toBeTruthy();
    expect(screen.queryByText('Sperrtermin gelöscht')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Rückgängig' })).toBeNull();
  });
});
